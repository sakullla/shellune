//! File workspace with a shared source switch and independent browser columns.
mod list;
mod question;

use super::*;

impl ShelluneView {
    pub(super) fn files_view(
        &self,
        id: SessionId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let wide = self.files_side_by_side();
        let in_drawer = self.files_hosted_in_bottom_drawer();
        let compact = in_drawer
            || (!wide && window.viewport_size().height <= px(FILES_SHORT_VIEWPORT_HEIGHT));
        let shown = self.files.shown(id).unwrap_or(FileSource::Remote);

        let mut panes = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            // A removed selector keeps its last bounds, so the mode has to be a
            // selector that exists only in the frame that drew it.
            .debug_selector(move || {
                if wide {
                    "files.layout.dual".to_owned()
                } else {
                    "files.layout.single".to_owned()
                }
            });
        if wide || shown == FileSource::Local {
            panes = panes.child(self.files_panel(id, FileSource::Local, compact, cx));
        }
        if wide {
            panes = panes.child(components::column_divider());
        }
        if wide || shown == FileSource::Remote {
            panes = panes.child(self.files_panel(id, FileSource::Remote, compact, cx));
        }

        let integrated_tabs = (!in_drawer)
            .then(|| self.right_dock_integrated_tabs(cx))
            .flatten();
        let toolbar = (!in_drawer).then(|| {
            components::toolbar(metrics)
                .when(compact, |el| {
                    el.min_h(metrics.compact_control_height())
                        .py(metrics.space(spacing::HAIRLINE))
                })
                .bg(theme::swatch(palette::CHROME))
                .child(self.files_toolbar_controls(id, cx))
        });
        let remote_edit_bar = self.files_remote_edit_bar(id, cx);

        // In the drawer the queue has its own tab. Keep the first file stationary
        // and put a link to the current job below the two directories.
        let has_transfers = self.files_show_transfer_strip(id);
        let transfers = (has_transfers && !in_drawer).then(|| {
            let cap_share = if self.inspected_transfer(Some(id)).is_some() {
                FILES_TRANSFER_DETAILS_CAP_SHARE
            } else if compact {
                FILES_SHORT_TRANSFER_CAP_SHARE
            } else {
                FILES_TRANSFER_CAP_SHARE
            };
            self.transfer_strip(id, window.viewport_size().height * cap_share, cx)
        });

        div()
            .id("files.panes")
            .debug_selector(|| "files.panes".to_owned())
            .track_focus(&self.files_container_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(palette::CANVAS))
            .children(integrated_tabs.map(|tabs| components::toolbar(metrics).child(tabs)))
            .children(toolbar)
            .children(remote_edit_bar)
            .children(transfers)
            .child(panes)
            .when(has_transfers && in_drawer, |el| {
                el.child(self.drawer_transfer_summary(id, cx))
            })
            .when(self.files_col_drag.is_some(), |el| {
                el.child(self.files_col_drag_canvas(cx))
            })
    }

    /// The drawer already has a toolbar. Share the exact same source and placement
    /// controls between that header and the standalone file browser.
    pub(super) fn files_toolbar_controls(&self, id: SessionId, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let wide = self.files_side_by_side();
        let shown = self.files.shown(id).unwrap_or(FileSource::Remote);
        let segment = |selector: &'static str, label: &'static str, source: FileSource| {
            components::segment(label, !wide && shown == source, metrics)
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .on_click(
                    cx.listener(move |view, _event, _window, cx| view.files_show(id, source, cx)),
                )
        };
        let switch = components::segmented(metrics)
            .child(segment(
                "files.show.local",
                words.local_source,
                FileSource::Local,
            ))
            .child(segment(
                "files.show.remote",
                strings.files_show_remote,
                FileSource::Remote,
            ))
            .child(
                components::segment(words.dual_source, wide, metrics)
                    .id("files.layout.toggle")
                    .debug_selector(|| "files.layout.toggle".to_owned())
                    .tooltip(components::tooltip(if wide {
                        words.single_hint
                    } else {
                        words.dual_hint
                    }))
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_files_dual_pane(cx))),
            );
        let in_bottom_drawer = self.files_hosted_in_bottom_drawer();
        let dock_layout_toggle = (!in_bottom_drawer)
            .then(|| {
                self.right_dock_layout_toggle_button(crate::app::workbench::DockTool::Files, cx)
            })
            .flatten();
        let narrow_back = (!in_bottom_drawer)
            .then(|| self.right_dock_back_to_terminal_button(cx))
            .flatten();
        let (dock_toggle_icon, dock_toggle_tip) = if in_bottom_drawer {
            (Icon::SplitRight, words.dock_to_right)
        } else {
            (Icon::SplitDown, words.dock_to_bottom)
        };
        let dock_placement_toggle = components::icon_only_button(dock_toggle_icon, metrics)
            .size(metrics.hit_target())
            .id("files.dock.toggle")
            .debug_selector(|| "files.dock.toggle".to_owned())
            .tooltip(components::tooltip(dock_toggle_tip))
            .on_click(cx.listener(|view, _, _, cx| view.toggle_files_dock_placement(cx)));
        div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .when(!in_bottom_drawer, |row| row.flex_1().min_w_0())
            .when(in_bottom_drawer, |row| row.flex_none())
            .debug_selector(|| "files.toolbar".to_owned())
            .child(switch)
            .when(!in_bottom_drawer, |row| row.child(div().flex_1()))
            .child(dock_placement_toggle)
            .children(dock_layout_toggle)
            .children(narrow_back)
            .when(self.files_dock_capable(), |toolbar| {
                let (key, label, icon) = if self.files_focused() {
                    ("files.mode.dock", strings.files_mode_dock, Icon::Terminal)
                } else {
                    ("files.mode.focus", strings.files_mode_focus, Icon::Focus)
                };
                toolbar.child(
                    components::icon_only_button(icon, metrics)
                        .size(metrics.hit_target())
                        .id(key)
                        .debug_selector(move || key.to_owned())
                        .tooltip(components::tooltip(label))
                        .on_click(cx.listener(|view, _, _, cx| view.files_toggle_focus(cx))),
                )
            })
    }

    /// Why one source could not be read, and the action that source can still take.
    ///
    /// Refresh and going up stay on this source. A session reconnect is drawn only
    /// when that session can actually start again. A file channel that failed while
    /// the terminal is still connected is retried with Refresh, and neither failure
    /// closes the terminal.
    fn files_failure(
        &self,
        id: SessionId,
        source: FileSource,
        failure: &BrowseFailure,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let reason = browse_failure_text(failure, source, self.workspace.locale());
        let remote = source == FileSource::Remote;
        let unavailable = remote && matches!(failure, BrowseFailure::Unavailable { .. });
        let lost = failure.is_connection_lost() && remote;
        let reconnect = lost && self.workspace.session(id).is_some_and(may_reconnect);
        let current = self
            .files
            .browser_in(id, source)
            .and_then(|browser| browser.path());
        let at_root = current.is_some_and(|path| match source {
            FileSource::Local => {
                crate::app::files::local_protocol_to_os(path).is_some_and(|p| p.parent().is_none())
            }
            FileSource::Remote => path == "/",
        });
        let failure_id = files_element_id(source, "failure");
        let reason_id = files_element_id(source, "failure.reason");
        let note_id = files_element_id(source, "failure.note");
        let title = if unavailable {
            words.unavailable_title
        } else {
            strings.files_failed
        };
        let mut card = components::card(metrics)
            .flex_none()
            .w_full()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(move || failure_id.to_string())
            .child(components::form_heading(
                Tone::Warning,
                Icon::FolderOpen,
                title,
                metrics,
            ))
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || reason_id.to_string())
                    .child(SharedString::from(reason)),
            );
        if unavailable {
            let hint_id = files_element_id(source, "failure.scp.hint");
            card = card
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(move || hint_id.to_string())
                        .child(SharedString::from(strings.files_sftp_scp_hint)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            self.icon_text_button(
                                files_element_id(source, "failure.scp.upload"),
                                Icon::Upload,
                                words.scp_upload,
                                Variant::Secondary,
                                cx,
                                move |view, cx| view.files_ask_upload(id, cx),
                            )
                            .track_focus(&self.files_card_upload_focus)
                            .focus(files_focus_ring),
                        )
                        .child(
                            self.icon_text_button(
                                files_element_id(source, "failure.scp.download"),
                                Icon::Download,
                                words.scp_download,
                                Variant::Secondary,
                                cx,
                                move |view, cx| view.files_ask_download(id, None, cx),
                            )
                            .track_focus(&self.files_card_download_focus)
                            .focus(files_focus_ring),
                        ),
                );
        }
        if !lost {
            card = card.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || note_id.to_string())
                    .child(SharedString::from(strings.files_terminal_note)),
            );
        } else if !reconnect {
            let hint_id = files_element_id(source, "failure.refresh.hint");
            card = card.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || hint_id.to_string())
                    .child(SharedString::from(strings.files_refresh_source)),
            );
        }
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .pt(metrics.space(spacing::TIGHT))
            .child(self.icon_text_button(
                files_element_id(source, "failure.refresh"),
                Icon::Refresh,
                words.retry,
                Variant::Ghost,
                cx,
                move |view, cx| view.files_refresh(id, source, cx),
            ));
        if reconnect {
            actions = actions.child(self.text_button(
                files_element_id(source, "failure.reconnect"),
                strings.session_reconnect,
                Variant::Secondary,
                cx,
                move |view, cx| view.reconnect_session(id, cx),
            ));
        } else if !unavailable && !lost && current.is_some() {
            actions = actions.child(if at_root {
                self.text_button(
                    files_element_id(source, "failure.home"),
                    copy::file_search::for_locale(self.workspace.locale()).home,
                    Variant::Ghost,
                    cx,
                    move |view, cx| {
                        view.close_files_question_for(id, source);
                        view.files.select(id, source, None);
                        if source == FileSource::Remote {
                            view.cancel_pending_previews_for_session(id, cx);
                        }
                        view.files.home_in(id, source);
                        cx.notify();
                    },
                )
            } else {
                self.text_button(
                    files_element_id(source, "failure.up"),
                    strings.files_up,
                    Variant::Ghost,
                    cx,
                    move |view, cx| view.files_up(id, source, cx),
                )
            });
        }
        if remote
            && let BrowseFailure::Unavailable { reason }
            | BrowseFailure::ConnectionLost { reason }
            | BrowseFailure::Refused { reason } = failure
            && !reason.trim().is_empty()
        {
            let diagnostic = reason.clone();
            let tip = SharedString::from(diagnostic.clone());
            actions = actions.child(div().flex_1()).child(
                self.icon_text_button(
                    files_element_id(source, "failure.details"),
                    Icon::Copy,
                    words.details,
                    Variant::Ghost,
                    cx,
                    move |view, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(diagnostic.clone()));
                        view.toast(Tone::Positive, copy::ux().toast_copied, None, cx);
                    },
                )
                .tooltip(components::tooltip(tip)),
            );
        }
        card.child(actions)
    }

    /// The switch that makes the remote column follow the shell's directory (R15).
    ///
    /// It is a small icon beside the column's refresh, on the accent tint while it
    /// follows. What it is doing right now is in its tooltip, after its state: following
    /// is on and waiting for the shell, following was turned off by browsing by hand, or
    /// the directory the shell reported could not be read. Each of them is a state the
    /// user can act on with this same switch, and none of them takes a row of its own
    /// under the path.
    fn files_follow_button(&self, id: SessionId, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let on = self.files.follows(id);
        let note = self.files.follow_note(id);
        let unreadable = matches!(note, Some(FollowNote::Unreadable { .. }));
        let (label, variant) = if unreadable {
            (sftp_ux.follow_pill_unreadable, Variant::Secondary)
        } else if on {
            (sftp_ux.follow_pill_following, Variant::Secondary)
        } else {
            (sftp_ux.follow_pill_manual, Variant::Ghost)
        };
        let tooltip = self.files_follow_tooltip(id);
        components::icon_label_button_sized(
            Icon::Follow,
            label,
            variant,
            components::ButtonSize::Compact,
            metrics,
        )
        .h(metrics.hit_target())
        .when(unreadable, |btn| {
            btn.border_1()
                .border_color(theme::swatch(palette::WARNING))
                .text_color(Tone::Warning.text())
        })
        .when(!unreadable && on, |btn| {
            btn.border_1()
                .border_color(theme::swatch(palette::ACCENT))
                .text_color(theme::swatch(palette::ACCENT))
        })
        .id("files.follow")
        .debug_selector(|| "files.follow".to_owned())
        // The switch is a keyboard stop of the file view, so it draws the ring when
        // it holds the keys (R4, R15).
        .track_focus(&self.files_follow_focus)
        .focus(files_focus_ring)
        .tooltip(components::tooltip(SharedString::from(tooltip)))
        .on_click(cx.listener(move |view, _event, _window, cx| {
            view.files_set_follow(id, !on, cx);
        }))
    }

    /// What the follow switch's tooltip says: its state, then why the column is not
    /// showing the shell's directory when it is not (R15).
    fn files_follow_tooltip(&self, id: SessionId) -> String {
        let strings = self.strings();
        let state = if self.files.follows(id) {
            strings.files_follow_on
        } else {
            strings.files_follow_off
        };
        let reason = match self.files.follow_note(id) {
            Some(FollowNote::NoReport) => Some(strings.files_follow_no_report.to_owned()),
            Some(FollowNote::Manual) => Some(strings.files_follow_manual.to_owned()),
            Some(FollowNote::Unreadable { path }) => {
                Some(format!("{} {path}", strings.files_follow_unreadable))
            }
            Some(FollowNote::Following { .. }) | None => None,
        };
        match reason {
            Some(reason) => format!("{state} \u{b7} {reason}"),
            None => state.to_owned(),
        }
    }

    /// The follow switch's tooltip, for a test (R15).
    #[cfg(test)]
    pub fn files_follow_tooltip_for_test(&self, id: SessionId) -> String {
        self.files_follow_tooltip(id)
    }

    /// Keep both identity rows and both tool rows aligned. The browser panes
    /// can then be scanned across, even when one host name is very long.
    fn files_source_header(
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
        let ready = browser.state().listing().is_some();
        let (title, subtitle) = if remote {
            (browser.host(), browser.target())
        } else {
            (copy::ux().files_this_computer, browser.host())
        };
        let inline = self.files_hosted_in_bottom_drawer();
        let header_id = files_element_id(source, "header");
        let source_id = files_element_id(source, "source");
        let host_id = files_element_id(source, "host");
        let mut identity = div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                components::leading_icon(
                    if remote { Icon::Server } else { Icon::Monitor },
                    if remote { Tone::Accent } else { Tone::Neutral },
                    metrics,
                )
                .size(if inline {
                    metrics.hit_target()
                } else {
                    metrics.control_height()
                })
                .debug_selector(move || source_id.to_string()),
            )
            .child(
                div()
                    .id(host_id.clone())
                    .flex()
                    .when(inline, |row| {
                        row.items_center().gap(metrics.space(spacing::TIGHT))
                    })
                    .when(!inline, |row| row.flex_col())
                    .flex_1()
                    .min_w_0()
                    .tooltip(components::tooltip(SharedString::from(format!(
                        "{title}\n{subtitle}"
                    ))))
                    .child(
                        div()
                            .truncate()
                            .when(inline, |name| name.flex_none().max_w(gpui::relative(0.48)))
                            .text_size(metrics.body_size())
                            .font_weight(metrics.title_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(move || host_id.to_string())
                            .child(SharedString::from(title.to_owned())),
                    )
                    .child(
                        div()
                            .truncate()
                            .when(inline, |endpoint| endpoint.flex_1().min_w_0())
                            .font_family(terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(subtitle.to_owned())),
                    ),
            );
        if remote {
            identity = identity.child(
                self.icon_text_button(
                    SharedString::from("files.upload"),
                    Icon::Upload,
                    strings.transfers_upload,
                    Variant::Secondary,
                    cx,
                    move |view, cx| view.files_ask_upload(id, cx),
                )
                .track_focus(&self.files_toolbar_upload_focus)
                .focus(files_focus_ring),
            );
            if !ready {
                identity = identity.child(
                    self.icon_text_button(
                        SharedString::from("files.download"),
                        Icon::Download,
                        strings.transfers_download,
                        Variant::Secondary,
                        cx,
                        move |view, cx| view.files_ask_download(id, None, cx),
                    )
                    .track_focus(&self.files_toolbar_download_focus)
                    .focus(files_focus_ring),
                );
            }
        } else if ready {
            identity = identity.child(
                self.icon_text_button(
                    files_element_id(source, "reveal"),
                    Icon::FolderOpen,
                    words.reveal_folder,
                    Variant::Secondary,
                    cx,
                    move |view, cx| view.files_reveal_local(id, None, cx),
                )
                .tooltip(components::tooltip(strings.transfers_reveal)),
            );
        }
        let unavailable = remote && self.files_failed_for_want_of_sftp(id);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .pt(metrics.space(if inline {
                spacing::TIGHT
            } else {
                spacing::SNUG
            }))
            .pb(metrics.space(if inline {
                spacing::HALF
            } else {
                spacing::TIGHT
            }))
            .px(metrics.space(spacing::SNUG))
            .gap(metrics.space(if inline {
                spacing::HALF
            } else {
                spacing::TIGHT
            }))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || header_id.to_string())
            .child(identity)
            .when(!unavailable, |header| {
                header.child(self.files_directory_tools(id, source, ready, cx))
            })
    }

    fn files_directory_tools(
        &self,
        id: SessionId,
        source: FileSource,
        ready: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let ux = copy::ux();
        let remote = source == FileSource::Remote;
        let show_hidden = self.files.show_hidden(id, source);
        let tools_id = files_element_id(source, "tools");
        let mut tools = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(move || tools_id.to_string())
            .child(self.row_icon_button(
                files_element_id(source, "up"),
                Icon::ArrowUp,
                strings.files_up,
                false,
                cx,
                move |view, cx| view.files_up(id, source, cx),
            ))
            .child(self.row_icon_button(
                files_element_id(source, "refresh"),
                Icon::Refresh,
                strings.files_refresh,
                false,
                cx,
                move |view, cx| view.files_refresh(id, source, cx),
            ))
            .when(remote, |row| row.child(self.files_follow_button(id, cx)))
            .child(div().flex_1())
            .child(self.row_icon_button(
                files_element_id(source, "goto"),
                Icon::FolderOpen,
                ux.files_go_to_path,
                false,
                cx,
                move |view, cx| view.files_ask_goto(id, source, cx),
            ));
        if ready {
            tools = tools
                .child(self.row_icon_button(
                    files_element_id(source, "hidden"),
                    if show_hidden { Icon::Eye } else { Icon::EyeOff },
                    if show_hidden {
                        ux.files_hide_hidden
                    } else {
                        ux.files_show_hidden
                    },
                    false,
                    cx,
                    move |view, cx| {
                        view.files.toggle_show_hidden(id, source);
                        view.persist_preferences();
                        cx.notify();
                    },
                ))
                .when(remote, |row| {
                    row.child(self.row_icon_button(
                        files_element_id(source, "cd"),
                        Icon::Terminal,
                        words.terminal_here,
                        false,
                        cx,
                        move |view, cx| view.files_cd_in_terminal(id, None, cx),
                    ))
                })
                .child(components::divider_vertical(metrics).mx(metrics.space(spacing::HALF)))
                .child(self.row_icon_button(
                    files_element_id(source, "new_file"),
                    Icon::File,
                    words.new_file,
                    false,
                    cx,
                    move |view, cx| view.files_new_file(id, source, cx),
                ))
                .child(self.row_icon_button(
                    files_element_id(source, "new"),
                    Icon::FolderPlus,
                    strings.files_new,
                    false,
                    cx,
                    move |view, cx| view.files_new(id, source, cx),
                ));
        }
        tools
    }

    fn files_panel(
        &self,
        id: SessionId,
        source: FileSource,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let Some(browser) = self.files.browser_in(id, source) else {
            return div().id(files_element_id(source, "panel"));
        };
        let question = self.files_question(id, source, cx);
        // In the drawer, the form uses its column while the opposite folder stays visible.
        // The panel keeps its own scroll handle so Tab can still reveal validation rows.
        if self.files_hosted_in_bottom_drawer()
            && let Some(form) = question
        {
            let panel_id = files_element_id(source, "panel");
            let scroll = self.files_panel_scroll(source);
            return div()
                .id(panel_id.clone())
                .debug_selector(move || panel_id.to_string())
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .p(metrics.space(spacing::TIGHT))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .track_focus(self.files_panel_focus(source))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if view.files_key(id, source, event, window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .child(form)
                .child(crate::app::scrollbar::bar(
                    files_element_id(source, "panel.scrollbar"),
                    scroll.clone(),
                ));
        }
        let active_search = if source == FileSource::Remote {
            self.files.search(id)
        } else {
            None
        };
        let showing_search_results = active_search
            .is_some_and(|search| search.phase != crate::app::files::search::Phase::Confirm);
        let header = self.files_source_header(id, source, browser, cx);
        let path = browser.path().map(str::to_owned);
        let changing = browser.is_changing();
        let state = browser.state();
        let shown_path = path
            .as_deref()
            .map(|path| display_path(source, path))
            .unwrap_or_else(|| strings.files_unknown_path.to_owned());

        let path_id = files_element_id(source, "path");
        // The path, as breadcrumbs that each go back up to that folder: quiet words on
        // the page rather than a field, the current folder in the primary ink (ADR-7).
        //
        // One line, always. A deep path keeps its root and the folders nearest the
        // current one, and the ancestors between them fold into "…", which opens the
        // path to edit; every segment is bounded and ends in an ellipsis, and carries
        // its full path in a tooltip. A path that wrapped - one long folder name broken
        // over two lines - pushed the listing down and read as two paths (R6, R8).
        let crumbs = path.as_deref().map(path_crumbs).unwrap_or_default();
        let mut crumb_row = div()
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .gap(metrics.space(spacing::HALF))
            .debug_selector({
                let path_id = path_id.clone();
                move || path_id.to_string()
            })
            .child(self.row_icon_button(
                files_element_id(source, "bookmarks"),
                Icon::Star,
                copy::file_search::for_locale(self.workspace.locale()).bookmarks_hint,
                false,
                cx,
                move |view, cx| view.show_file_bookmarks(id, source, cx),
            ));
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
                    crumb_row = crumb_row.child(components::crumb_separator(metrics)).child(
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
                strings.files_local_root.to_owned()
            } else {
                crumb.label.clone()
            };
            let crumb_id = files_element_id(source, &format!("crumb.{index}"));
            if index > 0 {
                crumb_row = crumb_row.child(components::crumb_separator(metrics));
            }
            let crumb_tooltip = if index == last {
                shown_path.clone()
            } else {
                crumb.path.clone()
            };
            crumb_row = crumb_row.child(
                components::crumb(index == last, metrics)
                    .id(crumb_id.clone())
                    .debug_selector(move || crumb_id.to_string())
                    .max_w(metrics.scale(CRUMB_ROOM))
                    // The current folder gives way first when the line is short; the
                    // ancestors keep their bounded room.
                    .when(index == last, |crumb| crumb.flex_shrink())
                    .tooltip(components::tooltip(SharedString::from(crumb_tooltip)))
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
        if path.is_some() {
            let copy_path_text = shown_path.clone();
            crumb_row = crumb_row.child(self.row_icon_button(
                files_element_id(source, "path.copy"),
                Icon::Copy,
                ux.files_copy_path,
                false,
                cx,
                move |view, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_path_text.clone()));
                    view.toast(
                        Tone::Positive,
                        copy::ux().toast_path_copied,
                        Some(copy_path_text.clone()),
                        cx,
                    );
                },
            ));
        }

        let asking = question.is_some();
        let body: gpui::AnyElement =
            if let Some(search) = active_search.filter(|_| showing_search_results) {
                self.remote_search_results_body(id, search, cx)
            } else {
                match state {
                    BrowseState::Loading => {
                        // The rows that are coming stand in their place, so the column does
                        // not jump when the listing lands (ADR-2); the words say what it is.
                        let loading_id = files_element_id(source, "loading");
                        let mut loading = div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .gap(metrics.space(spacing::HALF))
                            .debug_selector({
                                let loading_id = loading_id.clone();
                                move || loading_id.to_string()
                            })
                            .child(
                                div()
                                    .px(metrics.space(spacing::SNUG))
                                    .py(metrics.space(spacing::HALF))
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(strings.files_loading)),
                            );
                        for row in 0..FILES_LOADING_ROWS {
                            loading = loading.child(components::skeleton_row(
                                SharedString::from(format!("{loading_id}.skeleton.{row}")),
                                metrics,
                            ));
                        }
                        loading.into_any_element()
                    }
                    BrowseState::Failed(BrowseFailure::Unavailable { .. })
                        if asking && source == FileSource::Remote =>
                    {
                        div().into_any_element()
                    }
                    BrowseState::Failed(failure) => self
                        .files_failure(id, source, failure, cx)
                        .into_any_element(),
                    BrowseState::Ready(listing) => {
                        let list_id = files_element_id(source, "list");
                        let list_scroll = self.files_list_scroll(source).clone();
                        let list_base = list_scroll.0.borrow().base_handle.clone();
                        let has_parent = path.as_deref().is_some_and(|path| path != "/");
                        let mut list = div()
                            .id(list_id.clone())
                            .flex()
                            .flex_col()
                            .flex_1()
                            // The listing gives way to the path and the filter, down to two
                            // rows; a window shorter than that turns the whole column instead
                            // of squeezing the rows out of sight (R4).
                            .min_h(metrics.list_row_height() * 2.0)
                            .overflow_y_scroll()
                            // Page Up/Down turns the entries themselves while they are taller
                            // than the box that holds them (R4).
                            .track_scroll(&list_base)
                            // The listing lies on the page: its header's hairline and the rows'
                            // own faces are what set it apart, not a card around it (ADR-1).
                            .debug_selector({
                                let list_id = list_id.clone();
                                move || list_id.to_string()
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                self.files_blank_menu_listener(id, source, cx),
                            );
                        if has_parent {
                            list = list.child(self.files_parent_row(id, source, cx));
                        }
                        let rows = self.files.rows(id, source);
                        // A folder of hundreds of entries is drawn a screenful at a time: only
                        // the rows in view are built, so turning the list does not rebuild every
                        // row of both columns on each step of the wheel. The rows are one
                        // height (the compact row frame), which is what lets the list place
                        // them without measuring each one.
                        let listed: gpui::AnyElement = if rows.is_empty() {
                            list.child(self.files_empty_list(id, source, listing.is_empty(), cx))
                                .into_any_element()
                        } else {
                            let count = rows.len() + usize::from(has_parent);
                            gpui::uniform_list(
                                list_id.clone(),
                                count,
                                cx.processor(
                                    move |view, range: std::ops::Range<usize>, _window, cx| {
                                        let rows = view.files.rows(id, source);
                                        range
                                            .filter_map(|position| {
                                                if has_parent && position == 0 {
                                                    return Some(
                                                        view.files_parent_row(id, source, cx)
                                                            .into_any_element(),
                                                    );
                                                }
                                                let index = position - usize::from(has_parent);
                                                rows.get(index).map(|entry| {
                                                    view.files_row(id, source, index, entry, cx)
                                                        .into_any_element()
                                                })
                                            })
                                            .collect()
                                    },
                                ),
                            )
                            .track_scroll(list_scroll.clone())
                            .flex_1()
                            .min_h(metrics.list_row_height() * 2.0)
                            .debug_selector({
                                let list_id = list_id.clone();
                                move || list_id.to_string()
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                self.files_blank_menu_listener(id, source, cx),
                            )
                            .into_any_element()
                        };
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(
                                metrics.control_height()
                                    + metrics.compact_control_height()
                                    + files_entry_height(metrics) * 2.0
                                    + metrics.space(spacing::HAIRLINE) * 2.0,
                            )
                            .overflow_hidden()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(self.files_filter_row(id, source, cx))
                            // The column header stays above the rows it sorts while they turn.
                            .child(self.files_list_header(id, source, cx))
                            .child(listed)
                            .into_any_element()
                    }
                }
            };

        let panel_id = files_element_id(source, "panel");
        let focus = self.files_panel_focus(source).clone();
        let panel_scroll = self.files_panel_scroll(source).clone();
        let drop_target_dir = self
            .files
            .browser(id)
            .and_then(|browser| browser.current_directory())
            .unwrap_or("/")
            .to_owned();
        let panel = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .id(panel_id.clone())
            .when(source == FileSource::Remote, |el| {
                el.group("files.remote.dropzone")
            })
            .debug_selector({
                let panel_id = panel_id.clone();
                move || panel_id.to_string()
            })
            .h_full()
            // A listing scrolls independently. The outer scroll keeps error details
            // and the manual path fields reachable after a failed directory read.
            .overflow_y_scroll()
            .track_scroll(&panel_scroll)
            .track_focus(&focus)
            // The column draws the ring while it holds the keys, so the keyboard's place
            // is visible before Tab has moved it anywhere (R4). The edge is there unlit,
            // so taking the keys does not move the column's content by a pixel.
            .border_1()
            .border_color(gpui::transparent_black())
            .focus(|style| style.border_color(theme::swatch(palette::FOCUS_RING)))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if view.files_key(id, source, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .when(active_search.is_some(), |el| {
                el.capture_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    view.remote_search_key(id, event, window, cx);
                }))
            })
            .can_drop(move |value, _window, _app| {
                value
                    .downcast_ref::<FileDrag>()
                    .is_some_and(|drag| drag.origin.session == id && drag.origin.source != source)
            })
            .drag_over::<FileDrag>(|style, _drag, _window, _cx| {
                style.bg(theme::swatch(palette::ACCENT_TINT))
            })
            .on_drop(cx.listener(move |view, drag: &FileDrag, _window, cx| {
                // The reason a refused drop could not start is already beside the list.
                let _ = view.files_accept_drop(
                    id,
                    source,
                    &drag.origin,
                    drag.names.iter().map(String::as_str),
                    cx,
                );
            }))
            // Files from the system's file manager upload to the folder the server
            // side shows.
            .drag_over::<gpui::ExternalPaths>(move |style, _paths, _window, _cx| {
                if source == FileSource::Remote {
                    style
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .border_2()
                        .border_color(theme::swatch(palette::ACCENT))
                } else {
                    style
                }
            })
            .on_drop(
                cx.listener(move |view, paths: &gpui::ExternalPaths, _window, cx| {
                    if source == FileSource::Remote {
                        view.files_upload_paths(id, paths.paths(), cx);
                    }
                }),
            )
            .child(header);
        // Under the toolbar, the column's content on the page's own padding: the path,
        // what is asked or marked, and the listing. A failed read keeps the height of
        // what cannot shrink, so a card taller than the slice makes the column turn
        // (R4). A listing may shrink: it then fills the rest and scrolls in its own box,
        // and the path, the filter and the column header stay where they are - without
        // it, a long folder turned the whole column and its header scrolled away.
        let listing = matches!(state, BrowseState::Ready(_));
        let mut content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .when(listing || showing_search_results, |content| {
                content.min_h_0()
            })
            .gap(metrics.space(if compact {
                spacing::HAIRLINE
            } else {
                spacing::TIGHT
            }))
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(if compact {
                spacing::HAIRLINE
            } else {
                spacing::TIGHT
            }))
            .pb(metrics.space(if compact {
                spacing::HAIRLINE
            } else {
                spacing::SNUG
            }))
            .when(
                path.is_some()
                    && !(source == FileSource::Remote && self.files_failed_for_want_of_sftp(id)),
                |content| content.child(crumb_row),
            )
            .children(self.file_bookmarks_popover(id, source, cx))
            .children(active_search.map(|search| self.remote_search_inline_bar(id, search, cx)));
        let show_batch = listing
            && !asking
            && !changing
            && !showing_search_results
            && !self.files.marked(id, source).is_empty();
        if let Some(question) = question {
            content = content.child(question);
        } else if changing {
            let pending_id = files_element_id(source, "pending");
            let pending = match source {
                FileSource::Local => strings.files_change_pending_local,
                FileSource::Remote => strings.files_change_pending,
            };
            content = content.child(
                components::inline_banner_frame(Tone::Warning, Icon::Refresh, metrics)
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .debug_selector(move || pending_id.to_string())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(pending)),
                    ),
            );
        }
        content = content.child(body);
        if show_batch {
            content = content.child(self.files_selection_bar(id, source, cx));
        }
        // The listing's bar only while a listing is what the box holds: the handle
        // keeps the last listing's numbers while the next one loads.
        if listing && !showing_search_results {
            content = content.child(crate::app::scrollbar::for_list(
                files_element_id(source, "list.scrollbar"),
                self.files_list_scroll(source),
            ));
        }
        if let Some(report) = self.files_report(id, source) {
            content = content.child(report);
        }
        let drop_overlay = (source == FileSource::Remote).then(|| {
            let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
            let title = copy::fill(sftp_ux.drop_overlay_title, &[("dir", &drop_target_dir)]);
            div()
                .hidden()
                .group_drag_over::<gpui::ExternalPaths>("files.remote.dropzone", |style| {
                    style.flex()
                })
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .bg(theme::faded(theme::swatch(palette::ACCENT_TINT), 0.88))
                .debug_selector(|| "files.remote.drop_overlay".to_owned())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .px(metrics.space(spacing::LOOSE))
                        .py(metrics.space(spacing::BASE))
                        .rounded(metrics.radius_large())
                        .bg(theme::swatch(palette::SURFACE))
                        .border_2()
                        .border_color(theme::swatch(palette::ACCENT))
                        .child(icons::icon(
                            Icon::Upload,
                            metrics.icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                        .child(
                            div()
                                .text_size(metrics.label_size())
                                .font_weight(metrics.medium_weight())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(sftp_ux.drop_overlay_hint),
                        ),
                )
        });
        panel
            .child(content)
            .children(drop_overlay)
            .child(crate::app::scrollbar::bar(
                files_element_id(source, "panel.scrollbar"),
                self.files_panel_scroll(source).clone(),
            ))
    }
}
