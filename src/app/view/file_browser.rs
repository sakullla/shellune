//! File workspace with a shared command row and independent browser columns.
pub(super) mod inline_edit;
mod list;
mod question;
pub(super) mod toolbar;

pub(super) use list::RowCommand;

use super::*;

/// How much sooner than an open form what stands above it gives up its height.
const ABOVE_QUESTION_SHRINK: f32 = 1_000_000.0;

impl ShelluneView {
    /// What a column keeps for an open form: its least height and the margins around it.
    fn files_question_room(&self) -> gpui::Pixels {
        let metrics = self.metrics();
        self.files_question_min_height()
            + metrics.space(spacing::TIGHT) * 2.0
            + metrics.space(spacing::SNUG)
    }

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

        let asking = self
            .files_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.session() == id);

        // Two whole rows stay in view in the lowest drawer. What gives way does so whether
        // or not a transfer runs, so that one starting never moves the rows.
        self.files_bar.head_folded.set(
            in_drawer && !asking && {
                let bar = metrics.hit_target() + metrics.space(spacing::HAIRLINE) * 2.0;
                let around = bar * 2.0
                    + metrics.compact_control_height()
                    + metrics.space(spacing::HAIRLINE) * 3.0
                    + px(components::HAIRLINE_WIDTH) * 3.0;
                self.drawer_body_height(window) < around + files_entry_height(metrics) * 2.0
            },
        );

        self.files_note_column(id, window, cx);
        // Build the toolbar before the panes so `self.files_bar.fit` is updated
        // before `files_path_bar` reads `follow_in_bar` (avoids duplicate `files.follow`).
        // In the drawer this row is part of the drawer's own header.
        let toolbar = (!in_drawer).then(|| {
            let tabs = self.right_dock_integrated_tabs(cx);
            let room = self.files_area_width() - metrics.space(spacing::SNUG) * 2.0;
            components::toolbar(metrics)
                .when(compact, |el| {
                    el.min_h(metrics.compact_control_height())
                        .py(metrics.space(spacing::HAIRLINE))
                })
                .bg(theme::swatch(palette::CHROME))
                .child(self.files_toolbar_controls(id, tabs, room, cx))
        });

        let mut panes = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h(if asking {
                if in_drawer {
                    self.files_question_min_height() + metrics.space(spacing::HALF) * 2.0
                } else {
                    // The path stands above the form.
                    self.files_question_room()
                        + metrics.hit_target()
                        + metrics.space(spacing::TIGHT)
                }
            } else {
                px(0.0)
            })
            // The form asks for the height its words take. What stands above gives way for
            // it down to nothing, and only then does the form scroll.
            .when(asking, |panes| {
                let least = self.files_question_min_height();
                let room = if in_drawer {
                    least + metrics.space(spacing::HALF) * 2.0
                } else {
                    // The path stands above the form, and between them the gap of what
                    // gave way there.
                    self.files_question_room()
                        + metrics.hit_target()
                        + metrics.space(spacing::HAIRLINE) * 2.0
                        + metrics.space(spacing::TIGHT)
                        + px(components::HAIRLINE_WIDTH) * 2.0
                };
                panes.flex_basis(room - least + self.files_question_height(id, window))
            })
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
        let remote_edit_bar = self.files_remote_edit_bar(id, asking, cx);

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
        // An open form keeps its room: the bars above it scroll together in what it leaves.
        let bars = [remote_edit_bar, transfers].into_iter().flatten();
        let (above, bars) = if asking {
            let mut above = div()
                .id("files.above_question")
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_y_scroll()
                .children(bars.map(|bar| bar.flex_shrink_0()));
            above.style().flex_shrink = Some(ABOVE_QUESTION_SHRINK);
            (Some(above), None)
        } else {
            (None, Some(bars))
        };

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
            .children(toolbar)
            .children(above)
            .children(bars.into_iter().flatten())
            .child(panes)
            .when(has_transfers && in_drawer, |el| {
                el.child(self.drawer_transfer_summary(id, cx))
            })
            .when(self.files_col_drag.is_some(), |el| {
                el.child(self.files_col_drag_canvas(cx))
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
            .child(components::form_heading(title, metrics))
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
                                Variant::Ghost,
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
                                Variant::Ghost,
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
            .pt(metrics.space(spacing::HAIRLINE))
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
                Variant::Ghost,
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

    /// What the follow switch's tooltip says: its state, then why the column is not
    /// showing the shell's directory when it is not (R15, R8).
    fn files_follow_tooltip(&self, id: SessionId) -> String {
        let strings = self.strings();
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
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
            Some(reason) => format!("{} \u{b7} {state} \u{b7} {reason}", minimal.sftp_follow_cwd),
            None => format!("{} \u{b7} {state}", minimal.sftp_follow_cwd),
        }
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
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let Some(browser) = self.files.browser_in(id, source) else {
            return div().id(files_element_id(source, "panel"));
        };
        let question = self.files_question(id, source, cx);
        // In the drawer, the form uses its column while the opposite folder stays visible.
        if self.files_hosted_in_bottom_drawer()
            && let Some(form) = question
        {
            let panel_id = files_element_id(source, "panel");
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
                .px(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::HALF))
                .overflow_hidden()
                .track_focus(self.files_panel_focus(source))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if view.files_key(id, source, event, window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                    cx.listener(move |view, _event: &gpui::MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        view.files_back(id, source, cx);
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                    cx.listener(move |view, _event: &gpui::MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        view.files_forward(id, source, cx);
                    }),
                )
                .child(form);
        }
        let active_search = if source == FileSource::Remote {
            self.files.search(id)
        } else {
            None
        };
        let showing_search_results = active_search
            .is_some_and(|search| search.phase != crate::app::files::search::Phase::Confirm);
        let header = self.files_path_bar(id, source, browser, cx);
        let changing = browser.is_changing();
        let state = browser.state();
        let filter_shown = self.files_filter_shown(id, source);
        let head_folded = self.files_bar.head_folded.get();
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
                    // Under a form the card has what the form leaves, and turns by itself.
                    BrowseState::Failed(failure) if asking => div()
                        .id(files_element_id(source, "failure.scroll"))
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.files_failure(id, source, failure, cx))
                        .into_any_element(),
                    BrowseState::Failed(failure) => self
                        .files_failure(id, source, failure, cx)
                        .into_any_element(),
                    BrowseState::Ready(listing) => {
                        let list_id = files_element_id(source, "list");
                        let list_scroll = self.files_list_scroll(source).clone();
                        let list_base = list_scroll.0.borrow().base_handle.clone();
                        let list = div()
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
                        let rows = self.files.rows(id, source);
                        // A folder of hundreds of entries is drawn a screenful at a time: only
                        // the rows in view are built, so turning the list does not rebuild every
                        // row of both columns on each step of the wheel. The rows are one
                        // height (the compact row frame), which is what lets the list place
                        // them without measuring each one.
                        let listed: gpui::AnyElement = if rows.is_empty() {
                            let list = if rows.has_parent() {
                                list.child(self.files_parent_row(id, source, cx))
                            } else {
                                list
                            };
                            list.child(self.files_empty_list(id, source, listing.is_empty(), cx))
                                .into_any_element()
                        } else {
                            let count = rows.row_count();
                            gpui::uniform_list(
                                list_id.clone(),
                                count,
                                cx.processor(
                                    move |view, range: std::ops::Range<usize>, _window, cx| {
                                        let rows = view.files.rows(id, source);
                                        range
                                            .filter_map(|index| match rows.row(index)? {
                                                FileRow::Parent => Some(
                                                    view.files_parent_row(id, source, cx)
                                                        .into_any_element(),
                                                ),
                                                FileRow::Entry(entry) => {
                                                    let entry_index =
                                                        index.saturating_sub(rows.parent_count());
                                                    Some(
                                                        view.files_row(
                                                            id,
                                                            source,
                                                            entry_index,
                                                            entry,
                                                            cx,
                                                        )
                                                        .into_any_element(),
                                                    )
                                                }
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
                            // A form over the listing comes first: its answers stay in view
                            // where the two do not fit together.
                            .min_h(if asking {
                                px(0.0)
                            } else {
                                (if head_folded {
                                    px(0.0)
                                } else {
                                    metrics.compact_control_height()
                                }) + if filter_shown {
                                    metrics.control_height()
                                } else {
                                    px(0.0)
                                } + files_entry_height(metrics) * 2.0
                                    + metrics.space(spacing::HAIRLINE) * 2.0
                            })
                            .overflow_hidden()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .when(filter_shown, |column| {
                                column.child(self.files_filter_row(id, source, cx))
                            })
                            // The column header stays above the rows it sorts while they turn.
                            .when(!head_folded, |column| {
                                column.child(self.files_list_header(id, source, cx))
                            })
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
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(move |view, _event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    view.files_back(id, source, cx);
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(move |view, _event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    view.files_forward(id, source, cx);
                }),
            )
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
            .when(asking, |content| content.min_h(self.files_question_room()))
            .gap(metrics.space(if compact {
                spacing::HAIRLINE
            } else {
                spacing::TIGHT
            }))
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(if head_folded {
                0.0
            } else if compact {
                spacing::HAIRLINE
            } else {
                spacing::TIGHT
            }))
            .pb(metrics.space(if head_folded {
                0.0
            } else if compact {
                spacing::HAIRLINE
            } else {
                spacing::SNUG
            }));
        if let Some(path) = self.files.directory_notice(id, source) {
            let notice_id = files_element_id(source, "notice");
            let displayed = display_path(source, path);
            let text = copy::fill(words.directory_fallback, &[("path", &displayed)]);
            content = content.child(
                components::inline_banner_frame(Tone::Warning, Icon::AlertTriangle, metrics)
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .debug_selector(move || notice_id.to_string())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(text)),
                    ),
            );
        }
        let bookmarks = self.file_bookmarks_popover(id, source, cx);
        let search_bar = active_search.map(|search| self.remote_search_inline_bar(id, search, cx));
        if asking && (bookmarks.is_some() || search_bar.is_some()) {
            // Both give way to the form, long before it does.
            let mut above = div()
                .id(files_element_id(source, "above_question"))
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_y_scroll()
                .children(bookmarks)
                .children(search_bar);
            above.style().flex_shrink = Some(ABOVE_QUESTION_SHRINK);
            content = content.child(above);
        } else {
            content = content.children(bookmarks).children(search_bar);
        }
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
        content = content.child(if asking {
            // The listing has what the form leaves.
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(body)
                .into_any_element()
        } else {
            body
        });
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
        // The report of the last change stands aside while a form is open, and is back
        // when the form is cancelled.
        if !asking && let Some(report) = self.files_report(id, source) {
            content = content.child(report);
        }
        let drop_overlay = (source == FileSource::Remote).then(|| {
            let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
            let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
            let title = copy::fill(minimal.sftp_drop_upload_hint, &[("dir", &drop_target_dir)]);
            div()
                .hidden()
                .group_drag_over::<gpui::ExternalPaths>("files.remote.dropzone", |style| {
                    style.flex()
                })
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .bg(theme::faded(theme::swatch(palette::ACCENT_TINT), 0.9))
                .debug_selector(|| "files.remote.drop_overlay".to_owned())
                .child(
                    components::soft_surface(metrics)
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .px(metrics.space(spacing::LOOSE))
                        .py(metrics.space(spacing::BASE))
                        .bg(theme::swatch(palette::SURFACE))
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
