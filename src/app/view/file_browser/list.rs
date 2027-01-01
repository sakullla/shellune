//! Virtual directory listing, sorting, selection and row actions.
use super::*;

/// The hover group of the column header, which reveals its "select all".
const HEADER_GROUP: &str = "files-list-header";
/// The most commands one row has.
pub(super) const ROW_COMMANDS_MAX: usize = 4;

/// A command drawn on a row. The row's menu offers every one of them as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum RowCommand {
    Download,
    ToLocal,
    ToRemote,
    Rename,
    Delete,
}

impl RowCommand {
    /// The commands of a row, left to right. Only a file has content to copy; a folder
    /// button would promise a transfer the connection cannot do.
    pub(in crate::app::view) fn of(source: FileSource, folder: bool) -> &'static [Self] {
        match (source, folder) {
            (_, true) => &[Self::Rename, Self::Delete],
            (FileSource::Remote, false) => {
                &[Self::Download, Self::ToLocal, Self::Rename, Self::Delete]
            }
            (FileSource::Local, false) => &[Self::ToRemote, Self::Rename, Self::Delete],
        }
    }
}

impl ShelluneView {
    /// The entry the keyboard is on, while the list draws it.
    pub(in crate::app::view) fn files_cursor_entry(
        &self,
        id: SessionId,
        source: FileSource,
    ) -> Option<(String, FileKind)> {
        let name = self.files.selected(id, source)?;
        self.files
            .rows(id, source)
            .iter()
            .find(|entry| entry.name() == name)
            .map(|entry| (name.to_owned(), entry.kind()))
    }

    /// Runs one command of a row, from the pointer or the keyboard.
    pub(in crate::app::view) fn files_run_row_command(
        &mut self,
        id: SessionId,
        source: FileSource,
        name: &str,
        kind: FileKind,
        command: RowCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            RowCommand::Download => self.files_ask_download(id, Some(name), cx),
            RowCommand::ToLocal | RowCommand::ToRemote => {
                // The reason a refused copy could not start is stated beside the list.
                let _ = self.files_transfer_named(id, source, name, cx);
            }
            RowCommand::Rename => self.files_ask_rename(id, source, name, cx),
            RowCommand::Delete => self.files_ask_delete(id, source, name, kind, cx),
        }
    }

    /// How much of a name its row's commands reach. They float over the row's end, where
    /// a press meant for the name never lands, and the size and time they stand on are in
    /// the row's tooltip.
    fn files_name_covered(&self, source: FileSource, commands: gpui::Pixels) -> gpui::Pixels {
        let metrics = self.metrics();
        let widths = &self.files_column_widths;
        let mut metadata = metrics.space(spacing::SNUG);
        for (shown, width) in [
            (true, widths.size),
            (self.files_modified_shown(), widths.modified),
            (self.files_permissions_shown(source), widths.permissions),
            (self.files_owner_shown(source), widths.owner),
            (self.files_group_shown(source), widths.group),
        ] {
            if shown {
                metadata += metrics.scale(width) + metrics.space(spacing::TIGHT);
            }
        }
        (metrics.space(spacing::NARROW) + commands - metadata).max(px(0.0))
    }

    pub(super) fn files_empty_list(
        &self,
        id: SessionId,
        source: FileSource,
        empty: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let filtered = self
            .files
            .filter_of(id, source)
            .is_some_and(|filter| !filter.trim().is_empty());
        let (suffix, icon, title, hint, action) = if empty {
            (
                "empty",
                Icon::FolderOpen,
                strings.files_empty,
                strings.files_empty_hint,
                self.icon_text_button(
                    files_element_id(source, "empty.new"),
                    Icon::FolderPlus,
                    strings.files_new,
                    Variant::Secondary,
                    cx,
                    move |view, cx| view.files_new(id, source, cx),
                ),
            )
        } else if filtered {
            (
                "filter.none",
                Icon::Search,
                strings.files_filter_none,
                words.filtering,
                self.text_button(
                    files_element_id(source, "filter.clear"),
                    strings.files_filter_clear,
                    Variant::Secondary,
                    cx,
                    move |view, cx| {
                        if let Some(field) = view.files_filter_fields.get(&(id, source)).cloned() {
                            field.update(cx, |field, cx| field.set_text("", cx));
                        }
                        view.files.set_filter(id, source, "");
                        view.files_panel_focus_pending = Some(source);
                        cx.notify();
                    },
                ),
            )
        } else {
            (
                "hidden.only",
                Icon::EyeOff,
                words.only_hidden,
                words.hidden_help,
                self.icon_text_button(
                    files_element_id(source, "hidden.show"),
                    Icon::Eye,
                    copy::ux().files_show_hidden,
                    Variant::Secondary,
                    cx,
                    move |view, cx| {
                        if !view.files.show_hidden(id, source) {
                            view.files.toggle_show_hidden(id, source);
                            view.persist_preferences();
                        }
                        cx.notify();
                    },
                ),
            )
        };
        let selector = files_element_id(source, suffix);
        let hint_id = files_element_id(source, "empty.hint");
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::LOOSE))
            .debug_selector(move || selector.to_string())
            .child(
                components::leading_icon(icon, Tone::Accent, metrics)
                    .rounded(metrics.radius_large()),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_center()
                    .text_size(metrics.body_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(title)),
            )
            .child(components::capped_text(
                metrics.scale(CRUMB_ROOM * 2.0),
                div()
                    .whitespace_normal()
                    .text_center()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || hint_id.to_string())
                    .child(SharedString::from(hint)),
            ))
            .child(action.mt(metrics.space(spacing::HALF)))
    }

    /// One entry of the listing on one line: icon, name, size, and its actions.
    ///
    /// A folder opens on click; a file is selected on click and can be dragged to
    /// the other side. Rename, copy to the other side and delete are small icons at
    /// the end of the row, each with its name in a tooltip.
    /// The header of one column's listing: the two keys it can be sorted by (R14).
    ///
    /// The keys are the column's own: pressing this computer's name header leaves the
    /// server's order alone, and the arrow beside the key says which way it runs.
    pub(super) fn files_list_header(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let perms_w = self.files_column_widths.permissions;
        let owner_w = self.files_column_widths.owner;
        let group_w = self.files_column_widths.group;
        let modified_w = self.files_column_widths.modified;
        let size_w = self.files_column_widths.size;
        // The header stands where the rows do: the same inset (the rows' unlit edge
        // and padding) and the exact same column widths and gaps, with column resize
        // handles positioned out-of-flow on the left edge of each resizable column (R4).
        components::table_head(metrics)
            .group(HEADER_GROUP)
            .h(metrics.compact_control_height())
            .mb(px(0.0))
            .child(components::RevealedActions::new(
                files_element_id(source, "mark.all"),
                HEADER_GROUP,
                components::Attention {
                    selected: !self.files.marked(id, source).is_empty(),
                    ..components::Attention::default()
                },
                self.files_mark_all_button(id, source, cx),
            ))
            .child(self.files_sort_cell(id, source, SortKey::Name, cx))
            .when(self.files_permissions_shown(source), |header| {
                header.child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w(metrics.scale(perms_w))
                        .h_full()
                        .debug_selector(|| "files.header.permissions".to_owned())
                        .child(self.files_sort_cell(id, source, SortKey::Permissions, cx))
                        .child(self.files_col_resize_handle(
                            source,
                            files::columns::ResizableFileColumn::Permissions,
                            cx,
                        )),
                )
            })
            .when(self.files_owner_shown(source), |header| {
                header.child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w(metrics.scale(owner_w))
                        .h_full()
                        .debug_selector(|| "files.header.owner".to_owned())
                        .child(self.files_sort_cell(id, source, SortKey::Owner, cx))
                        .child(self.files_col_resize_handle(
                            source,
                            files::columns::ResizableFileColumn::Owner,
                            cx,
                        )),
                )
            })
            .when(self.files_group_shown(source), |header| {
                header.child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w(metrics.scale(group_w))
                        .h_full()
                        .debug_selector(|| "files.header.group".to_owned())
                        .child(self.files_sort_cell(id, source, SortKey::Group, cx))
                        .child(self.files_col_resize_handle(
                            source,
                            files::columns::ResizableFileColumn::Group,
                            cx,
                        )),
                )
            })
            .when(self.files_modified_shown(), |header| {
                header.child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .w(metrics.scale(modified_w))
                        .h_full()
                        .child(self.files_sort_cell(id, source, SortKey::Modified, cx))
                        .child(self.files_col_resize_handle(
                            source,
                            files::columns::ResizableFileColumn::Modified,
                            cx,
                        )),
                )
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .w(metrics.scale(size_w))
                    .h_full()
                    .child(self.files_sort_cell(id, source, SortKey::Size, cx))
                    .child(self.files_col_resize_handle(
                        source,
                        files::columns::ResizableFileColumn::Size,
                        cx,
                    )),
            )
    }

    /// Draggable column-width resize handle positioned out-of-flow on the left edge of a
    /// fixed-width file list column header so header and row cells remain pixel-aligned (R4).
    fn files_col_resize_handle(
        &self,
        source: FileSource,
        column: files::columns::ResizableFileColumn,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let prefix = match source {
            FileSource::Remote => "files",
            FileSource::Local => "files.local",
        };
        let col_name = match column {
            files::columns::ResizableFileColumn::Permissions => "permissions",
            files::columns::ResizableFileColumn::Owner => "owner",
            files::columns::ResizableFileColumn::Group => "group",
            files::columns::ResizableFileColumn::Modified => "modified",
            files::columns::ResizableFileColumn::Size => "size",
        };
        let selector = format!("{prefix}.col_resize.{col_name}");
        let active = self
            .files_col_drag
            .is_some_and(|drag| drag.column == column);
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .absolute()
            .left(px(-spacing::NARROW / 2.0))
            .top_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .w(px(spacing::NARROW))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .tooltip(components::tooltip(sftp_ux.col_resize_tip))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        view.files_col_drag = None;
                        if view.files_column_widths.reset(column) {
                            view.files_column_widths.save_to(view.store.root());
                        }
                        cx.notify();
                    } else {
                        view.files_col_drag = Some(FilesColumnDrag {
                            column,
                            origin_x: f32::from(event.position.x),
                            origin_width: view.files_column_widths.get(column),
                        });
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(px(if active { 2.0 } else { 1.0 }))
                    .h(metrics.space(spacing::SNUG))
                    .rounded(px(components::HAIRLINE_WIDTH))
                    .bg(theme::swatch(if active {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    })),
            )
    }

    /// Tracks pointer motion while the user drags a file-list column width handle (R4).
    pub(super) fn files_col_drag_canvas(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Canvas<gpui::Bounds<gpui::Pixels>> {
        let view = cx.entity().downgrade();
        gpui::canvas(
            |bounds, _window, _app| bounds,
            move |_bounds, _prepaint, window, _app| {
                let view_move = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _window, app| {
                    if phase != gpui::DispatchPhase::Bubble {
                        return;
                    }
                    let _ = view_move.update(app, |this, cx| {
                        this.files_drag_column(event.position.x, cx);
                    });
                });
                let view_up = view.clone();
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _window, app| {
                    if phase != gpui::DispatchPhase::Bubble
                        || event.button != gpui::MouseButton::Left
                    {
                        return;
                    }
                    let _ = view_up.update(app, |this, cx| {
                        if this.files_col_drag.take().is_some() {
                            this.files_column_widths.save_to(this.store.root());
                            cx.notify();
                        }
                    });
                });
            },
        )
    }

    fn files_drag_column(&mut self, pointer_x: gpui::Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.files_col_drag else {
            return;
        };
        let scale = f32::from(self.metrics().scale(SCALE_REFERENCE_PX)) / SCALE_REFERENCE_PX;
        // Dragging the handle on the column's left edge leftward widens that column.
        let delta_logical = (drag.origin_x - f32::from(pointer_x)) / scale.max(0.5);
        let next = drag.origin_width + delta_logical;
        if self.files_column_widths.set(drag.column, next) {
            cx.notify();
        }
    }

    /// Which way one column is sorted, when it is sorted by `key`.
    pub(in crate::app::view) fn files_sort_arrow(
        &self,
        id: SessionId,
        source: FileSource,
        key: SortKey,
    ) -> Option<&'static str> {
        let sort = self
            .files
            .sort_of(id, source)
            .unwrap_or_else(FileSort::name);
        (sort.key() == key).then(|| if sort.descending() { "↓" } else { "↑" })
    }

    /// Sorts one column by `key`, or turns its order round, and keeps the chosen row in view.
    pub(in crate::app::view) fn files_sort(
        &mut self,
        id: SessionId,
        source: FileSource,
        key: SortKey,
        cx: &mut Context<Self>,
    ) {
        if !self.files.sort_by(id, source, key) {
            return;
        }
        let selected = self.files.selected(id, source).and_then(|name| {
            self.files
                .rows(id, source)
                .iter()
                .position(|row| row.name() == name)
        });
        if let Some(index) = selected {
            self.files_select_row(id, source, index, cx);
        } else {
            self.files_list_scroll(source)
                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// One sortable key of a column's header (R14).
    fn files_sort_cell(
        &self,
        id: SessionId,
        source: FileSource,
        key: SortKey,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let sort = self
            .files
            .sort_of(id, source)
            .unwrap_or_else(FileSort::name);
        let label = match key {
            SortKey::Name => ux.files_name,
            SortKey::Permissions => strings.files_permissions,
            SortKey::Owner => words.column_owner,
            SortKey::Group => words.column_group,
            SortKey::Size => ux.files_size,
            SortKey::Modified => ux.files_modified,
        };
        let arrow = match self.files_sort_arrow(id, source, key) {
            Some("↑") => " ↑",
            Some(_) => " ↓",
            None => "",
        };
        let tip = match (key, sort.key() == key && sort.descending()) {
            (SortKey::Name, true) => strings.files_sort_desc.to_owned(),
            (SortKey::Name, false) => strings.files_sort_asc.to_owned(),
            (SortKey::Size, true) => strings.files_sort_size_desc.to_owned(),
            (SortKey::Size, false) => strings.files_sort_size_asc.to_owned(),
            // A press on the modified header starts newest first.
            (SortKey::Modified, true) => strings.files_sort_modified_new.to_owned(),
            (SortKey::Modified, false) if sort.key() == key => {
                strings.files_sort_modified_old.to_owned()
            }
            (SortKey::Modified, false) => strings.files_sort_modified_new.to_owned(),
            _ => format!("{label} · {}", words.sort_hint),
        };
        let prefix = match source {
            FileSource::Remote => "files",
            FileSource::Local => "files.local",
        };
        let key_name = match key {
            SortKey::Name => "name",
            SortKey::Permissions => "permissions",
            SortKey::Owner => "owner",
            SortKey::Group => "group",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
        };
        let cell_id = format!("{prefix}.sort.{key_name}");
        let arrow_id = format!("{prefix}.sort.arrow.{key_name}");
        let hover = theme::swatch(palette::SURFACE_HOVER);
        div()
            .id(SharedString::from(cell_id.clone()))
            .debug_selector(move || cell_id.clone())
            .flex()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .when(key == SortKey::Name, |cell| cell.flex_1().min_w_0())
            // Numbers line up on their last digit, so the size and its header are
            // right-aligned; the time reads from the left like a word.
            .when(key == SortKey::Size, |cell| cell.w_full().justify_end())
            .when(
                matches!(
                    key,
                    SortKey::Modified | SortKey::Permissions | SortKey::Owner | SortKey::Group
                ),
                |cell| cell.w_full(),
            )
            .hover(move |style| style.bg(hover))
            .tooltip(components::tooltip(SharedString::from(tip)))
            .on_click(cx.listener(move |view, _event, _window, cx| {
                view.files_sort(id, source, key, cx);
            }))
            .child(div().truncate().child(SharedString::from(label)))
            .child(
                div()
                    .flex_none()
                    .debug_selector(move || arrow_id.clone())
                    .child(SharedString::from(arrow)),
            )
    }

    /// The filter of one column: its field, how many names it lets through, and the
    /// button that clears it (R14).
    pub(super) fn files_filter_row(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let prefix = match source {
            FileSource::Remote => "files",
            FileSource::Local => "files.local",
        };
        let filter = self.files.filter_of(id, source).unwrap_or("");
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        if let Some(field) = self
            .files_filter_fields
            .get(&(id, source))
            .filter(|_| self.files_filter_shown(id, source))
        {
            row = row.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || format!("{prefix}.filter"))
                    .child(field.clone()),
            );
        }
        // Only a filter, or hidden dotfiles, leave a number worth reading: the folder's
        // total alone is not drawn.
        if let Some((shown, total)) = self
            .files
            .counts(id, source)
            .filter(|(shown, total)| !filter.trim().is_empty() || shown != total)
        {
            let count = copy::fill(
                strings.files_filter_count,
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            );
            row = row.child(
                div()
                    .flex_none()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.filter.count"))
                    .child(SharedString::from(count)),
            );
        }
        // Search is opt-in. Typing in the filter continues to cost no round trip.
        if source == FileSource::Remote {
            let words = copy::file_search::for_locale(self.workspace.locale());
            row = row.child(
                components::icon_only_button(Icon::Search, metrics)
                    .id("files.search")
                    .debug_selector(|| "files.search".to_owned())
                    .tooltip(components::tooltip(words.title))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.prepare_file_search(id, window, cx)
                    })),
            );
        }
        row
    }

    /// A fixed-height footer keeps the first visible row and filter in place
    /// when the first selection is made.
    pub(super) fn files_selection_bar(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let count = self.files.marked(id, source).len().to_string();
        let selected = copy::fill(strings.files_marked_count, &[("count", &count)]);
        let copy_paths = copy::fill(strings.files_copy_selected, &[("count", &count)]);
        let chmod = copy::fill(strings.files_chmod_selected, &[("count", &count)]);
        let delete = copy::fill(strings.files_delete_selected, &[("count", &count)]);
        let selector = files_element_id(source, "selection");
        let count_id = files_element_id(source, "selection.count");
        let transfer = if source == FileSource::Remote {
            self.icon_text_button(
                files_element_id(source, "mark.download"),
                Icon::Download,
                strings.transfers_download,
                Variant::Ghost,
                cx,
                move |view, cx| view.files_download_marked(id, cx),
            )
            .tooltip(components::tooltip(SharedString::from(copy::fill(
                strings.files_download_selected,
                &[("count", &count)],
            ))))
        } else {
            self.icon_text_button(
                files_element_id(source, "mark.upload"),
                Icon::Upload,
                strings.transfers_upload,
                Variant::Ghost,
                cx,
                move |view, cx| view.files_upload_marked(id, cx),
            )
            .tooltip(components::tooltip(SharedString::from(copy::fill(
                strings.files_upload_selected,
                &[("count", &count)],
            ))))
        };
        let chmod_id = files_element_id(source, "mark.chmod");
        let copy_id = files_element_id(source, "mark.copy");
        let delete_id = files_element_id(source, "mark.delete");
        div()
            .flex()
            .flex_none()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .pt(metrics.space(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || selector.to_string())
            .child(
                div()
                    .id(count_id.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(metrics.medium_weight())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(move || count_id.to_string())
                    .tooltip(components::tooltip(strings.files_marked_hint))
                    .child(SharedString::from(selected)),
            )
            .child(transfer)
            .child(
                components::icon_only_button(Icon::Lock, metrics)
                    .id(chmod_id.clone())
                    .debug_selector(move || chmod_id.to_string())
                    .tooltip(components::tooltip(SharedString::from(chmod)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_ask_chmod_marked(id, source, cx)
                    })),
            )
            .child(
                components::icon_only_button(Icon::Copy, metrics)
                    .id(copy_id.clone())
                    .debug_selector(move || copy_id.to_string())
                    .tooltip(components::tooltip(SharedString::from(copy_paths)))
                    .on_click(
                        cx.listener(move |view, _, _, cx| view.files_copy_marked(id, source, cx)),
                    ),
            )
            .child(
                components::danger_icon_button(Icon::Trash, metrics)
                    .id(delete_id.clone())
                    .debug_selector(move || delete_id.to_string())
                    .tooltip(components::tooltip(SharedString::from(delete)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_ask_delete_marked(id, source, cx)
                    })),
            )
            .child(components::divider_vertical(metrics))
            .child(self.row_icon_button(
                files_element_id(source, "mark.clear"),
                Icon::Close,
                strings.files_clear_marks,
                false,
                cx,
                move |view, cx| {
                    view.files.clear_marked(id, source);
                    cx.notify();
                },
            ))
    }

    fn files_mark_all_button(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let count = self.files.rows(id, source).len();
        let marked = self.files.marked(id, source).len();
        let all = count > 0 && marked == count;
        let partial = marked > 0 && !all;
        let label = if all {
            self.strings().files_clear_marks
        } else {
            self.strings().files_mark_all
        };
        let selector = files_element_id(source, "mark.all");
        let slot = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.hit_target());
        if count == 0 {
            return slot;
        }
        let check = components::checkbox_box(all, metrics).when(partial, |el| {
            el.child(
                div()
                    .w(metrics.space(spacing::SNUG))
                    .h(metrics.space(spacing::HAIRLINE))
                    .bg(theme::swatch(palette::ACCENT)),
            )
        });
        slot.child(
            div()
                .id(selector.clone())
                .debug_selector(move || selector.to_string())
                .group(components::CHECK_GROUP)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(components::tooltip(label))
                .child(check)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.files.mark_all(id, source, !all);
                    window.focus(view.files_panel_focus(source));
                    cx.notify();
                })),
        )
    }

    /// The first listing row: walking to the parent folder (R4).
    ///
    /// It is drawn above the entries of any directory that has a parent, selects like
    /// a row and opens the parent on a double click, Enter, Right or Space. It is not an
    /// entry the server reported, so it has no mark box, drag source or row commands.
    pub(super) fn files_parent_row(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let prefix = match source {
            FileSource::Remote => "files",
            FileSource::Local => "files.local",
        };
        let row_selector = format!("{prefix}.parent");
        let name_selector = format!("{prefix}.parent.name");
        let selected = self.files.selected(id, source) == Some(PARENT_NAME);
        let state = if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        components::compact_row_frame(state, false, metrics)
            .h(files_entry_height(metrics))
            .id(SharedString::from(row_selector.clone()))
            .debug_selector(move || row_selector.clone())
            .text_size(metrics.label_size())
            .tooltip(components::tooltip(strings.files_up))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    view.files.select(id, source, Some(PARENT_NAME.to_owned()));
                    view.open_files_menu(id, source, None, event.position, cx);
                }),
            )
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    let focus = view.files_panel_focus(source).clone();
                    window.focus(&focus);
                    view.files.clear_marked(id, source);
                    if event.click_count() >= 2 {
                        view.files_open_entry(id, source, PARENT_NAME, true, cx);
                        return;
                    }
                    view.files.select(id, source, Some(PARENT_NAME.to_owned()));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .h_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(icons::icon(
                        Icon::Folder,
                        metrics.small_icon_size(),
                        theme::swatch(palette::TEXT_SECONDARY),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .debug_selector(move || name_selector.clone())
                            .child(SharedString::from(PARENT_NAME)),
                    ),
            )
    }

    pub(super) fn files_row(
        &self,
        id: SessionId,
        source: FileSource,
        index: usize,
        entry: &shellune_core::DirEntry,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let name = entry.name();
        let size = entry.size();
        let kind = entry.kind();
        let openable = entry.is_directory();
        let select_name = name.to_owned();
        let prefix = match source {
            FileSource::Remote => "files",
            FileSource::Local => "files.local",
        };
        let name_selector = format!("{prefix}.name.{index}");
        let entry_selector = format!("{prefix}.entry.{index}");
        // A folder's size cell stays empty: the folder icon and the weight already say
        // what it is, and "Folder" on every such row was a column of the same word.
        let size_text = match size {
            Some(bytes) if !openable => human_size(bytes),
            _ if openable => String::new(),
            _ => kind_label(kind, strings).to_owned(),
        };
        let modified_text = entry
            .modified()
            .map(|then| {
                copy::relative_time(
                    then,
                    crate::app::remote::now_unix(),
                    self.workspace.locale(),
                )
            })
            .unwrap_or_default();
        let perms_text = entry.permissions_display();
        let perms_tip = match (entry.symbolic_permissions(), entry.octal_permissions()) {
            (Some(sym), Some(oct)) => Some(format!("{sym} ({oct})")),
            _ => None,
        };
        let perms_selector = format!("{prefix}.perms.{index}");
        let owner_text = entry.owner_display().to_owned();
        let group_text = entry.group_display().to_owned();
        let owner_selector = format!("{prefix}.owner.{index}");
        let group_selector = format!("{prefix}.group.{index}");
        let link_target = entry.link_target().map(str::to_owned);
        let link_selector = format!("{prefix}.link.{index}");
        // A dotfile is listed like any other entry, but quieter: in a home directory
        // they are most of the rows and rarely what a reader came for.
        let hidden = name.starts_with('.');
        let selected = self.files.selected(id, source) == Some(name);
        // The mark is what a batch acts on, so it is drawn on the row itself and its box
        // is a target of its own: a click there changes the mark and nothing else (R14).
        let marks = self.files.marked(id, source);
        let marked = marks.contains(name);
        let commands = RowCommand::of(source, openable);
        let actions_width = files_actions_width(metrics, commands.len());
        let covered = self.files_name_covered(source, actions_width);
        let mut entry_row = div()
            .id(SharedString::from(entry_selector.clone()))
            .debug_selector(move || entry_selector.clone())
            .tooltip(components::tooltip(SharedString::from(
                [
                    name,
                    perms_tip.as_deref().unwrap_or(&perms_text),
                    owner_text.as_str(),
                    group_text.as_str(),
                    &modified_text,
                    &size_text,
                ]
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            )))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .h_full()
            .child(icons::icon(
                if openable { Icon::Folder } else { Icon::File },
                metrics.small_icon_size(),
                theme::swatch(if openable {
                    palette::ACCENT
                } else {
                    palette::TEXT_MUTED
                }),
            ))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    // The keyboard's row keeps its commands in view, so its name ends
                    // before them rather than under them.
                    .when(selected, |cell| cell.pr(covered))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::swatch(if hidden {
                                palette::TEXT_SECONDARY
                            } else {
                                palette::TEXT_PRIMARY
                            }))
                            .when(openable, |name| name.font_weight(FontWeight::MEDIUM))
                            .debug_selector(move || name_selector.clone())
                            .child(SharedString::from(name.to_owned())),
                    )
                    .when_some(link_target, |cell, target| {
                        cell.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(move || link_selector.clone())
                                .child(SharedString::from(format!("→ {target}"))),
                        )
                    }),
            )
            .when(self.files_permissions_shown(source), |row| {
                let mut cell = div()
                    .id(SharedString::from(perms_selector.clone()))
                    .flex_none()
                    .w(metrics.scale(self.files_column_widths.permissions))
                    .truncate()
                    .font_family(terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || perms_selector.clone())
                    .child(SharedString::from(perms_text));
                if let Some(tip) = perms_tip {
                    cell = cell.tooltip(components::tooltip(SharedString::from(tip)));
                }
                row.child(cell)
            })
            .when(self.files_owner_shown(source), |row| {
                row.child(
                    div()
                        .id(SharedString::from(owner_selector.clone()))
                        .flex_none()
                        .w(metrics.scale(self.files_column_widths.owner))
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || owner_selector.clone())
                        .child(SharedString::from(owner_text)),
                )
            })
            .when(self.files_group_shown(source), |row| {
                row.child(
                    div()
                        .id(SharedString::from(group_selector.clone()))
                        .flex_none()
                        .w(metrics.scale(self.files_column_widths.group))
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || group_selector.clone())
                        .child(SharedString::from(group_text)),
                )
            })
            .when(self.files_modified_shown(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(metrics.scale(self.files_column_widths.modified))
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(modified_text)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(metrics.scale(self.files_column_widths.size))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(size_text)),
            );
        if let Some(directory) = self
            .files
            .browser_in(id, source)
            .and_then(|browser| browser.current_directory())
            .map(str::to_owned)
        {
            let drag_names = if self.files_row_in_batch(id, source, name) {
                self.files.marked(id, source)
            } else {
                Rc::new([name.to_owned()].into())
            };
            let drag_label_template = ux.files_drag_items;
            entry_row = entry_row.on_drag(
                FileDrag {
                    origin: FileDragOrigin {
                        session: id,
                        source,
                        directory,
                    },
                    names: drag_names,
                },
                move |drag, _offset, _window, cx| {
                    let label = if drag.names.len() == 1 {
                        drag.names[0].clone()
                    } else {
                        copy::fill(
                            drag_label_template,
                            &[("count", &drag.names.len().to_string())],
                        )
                    };
                    cx.new(|_| FileDragLabel {
                        name: SharedString::from(label),
                    })
                },
            );
        }

        let row_selector = format!("{prefix}.row.{index}");
        let mark_id = format!("{prefix}.mark.{index}");
        let mark_label = if marked {
            ux.files_unmark_row
        } else {
            ux.files_mark_row
        };
        let mark_name = name.to_owned();
        // The shared checkbox: the mark is a choice like any other box, and its hit
        // target is the whole square around it (R6, R14).
        let mark_box = div()
            .id(SharedString::from(mark_id.clone()))
            .debug_selector(move || mark_id.clone())
            .group(components::CHECK_GROUP)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.hit_target())
            .cursor_pointer()
            .tooltip(components::tooltip(SharedString::from(mark_label)))
            .child(components::checkbox_box(marked, metrics))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, _event: &gpui::MouseDownEvent, window, cx| {
                    // The box answers for itself: the row's own click would otherwise
                    // select the row and clear the marks in the same press.
                    cx.stop_propagation();
                    window.focus(view.files_panel_focus(source));
                    view.files.toggle_mark(id, source, &mark_name);
                    view.files.select(id, source, Some(mark_name.clone()));
                    cx.notify();
                }),
            );
        // A mark alone does not bring the commands: they stand on the sizes, which are
        // what a batch is chosen by, and the batch has its own bar.
        let attention = components::Attention {
            selected: false,
            cursor: selected,
            menu_open: self.files_menu.as_ref().is_some_and(|menu| {
                menu.session == id
                    && menu.source == source
                    && menu.entry.as_ref().is_some_and(|entry| entry.name == name)
            }),
        };
        // The box follows the same rule, and every box is in view while a batch is built.
        let mark_box = components::RevealedActions::new(
            format!("{prefix}.check.{index}"),
            components::ROW_GROUP,
            components::Attention {
                selected: !marks.is_empty(),
                ..attention
            },
            div().child(mark_box),
        );
        let actions = commands.iter().enumerate().fold(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h_full()
                .w(actions_width)
                .gap(metrics.space(spacing::HALF)),
            |actions, (slot, command)| {
                actions.child(self.files_row_action(
                    id,
                    source,
                    (index, slot),
                    *command,
                    (name, kind),
                    selected,
                    cx,
                ))
            },
        );
        let actions = div()
            .absolute()
            .right(metrics.space(spacing::NARROW))
            .top_0()
            .bottom_0()
            .flex()
            .items_center()
            .rounded(metrics.radius_small())
            .child(components::RevealedActions::new(
                format!("{prefix}.actions.{index}"),
                components::ROW_GROUP,
                attention,
                actions
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch_over(
                        if selected {
                            palette::SURFACE_SELECTED
                        } else if marked {
                            palette::ACCENT_TINT
                        } else {
                            palette::SURFACE_HOVER
                        },
                        palette::CANVAS,
                    )),
            ));
        let menu_entry = files_menu::MenuEntry {
            name: name.to_owned(),
            kind,
            folder: openable,
        };
        // A compact row of the shared list (ADR-7): the keyboard's row has the selected
        // fill and the accent bar, a row a batch covers keeps the accent tint, and the
        // rest light only under the pointer.
        let state = if selected {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        let middle_name = name.to_owned();
        components::compact_row_frame(state, marked && !selected, metrics)
            .h(files_entry_height(metrics))
            .id(SharedString::from(row_selector.clone()))
            .debug_selector(move || row_selector.clone())
            .when(source == FileSource::Remote, |row| {
                row.on_mouse_down(
                    gpui::MouseButton::Middle,
                    cx.listener(move |view, _event: &gpui::MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        view.files_send_entry_path_to_terminal(id, &middle_name, cx);
                    }),
                )
            })
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    view.open_files_menu(id, source, Some(menu_entry.clone()), event.position, cx);
                }),
            )
            .text_size(metrics.label_size())
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    // A plain click selects one row and clears the batch; a double-click on
                    // a folder enters it. Ctrl adds one row to the batch and Shift marks the
                    // range between the keyboard's row and this one (R14, R6).
                    let modifiers = event.modifiers();
                    let name = select_name.clone();
                    let focus = view.files_panel_focus(source).clone();
                    window.focus(&focus);
                    if modifiers.shift {
                        let anchor = view
                            .files
                            .selected(id, source)
                            .map(str::to_owned)
                            .unwrap_or_else(|| name.clone());
                        view.files.mark_range(id, source, &anchor, &name);
                        view.files.select(id, source, Some(name));
                    } else if modifiers.control || modifiers.platform {
                        view.files.toggle_mark(id, source, &name);
                        view.files.select(id, source, Some(name));
                    } else if event.click_count() >= 2 {
                        view.files.clear_marked(id, source);
                        view.files_open_entry(id, source, &name, true, cx);
                        return;
                    } else {
                        view.files.select(id, source, Some(name));
                        view.files.clear_marked(id, source);
                    }
                    cx.notify();
                }),
            )
            .child(mark_box)
            .child(entry_row)
            .child(actions)
    }

    /// One command of a file row. On the keyboard's row it is a stop of the column.
    #[allow(clippy::too_many_arguments)]
    fn files_row_action(
        &self,
        id: SessionId,
        source: FileSource,
        (index, slot): (usize, usize),
        command: RowCommand,
        (name, kind): (&str, FileKind),
        cursor: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let (suffix, icon, label) = match command {
            RowCommand::Download => ("download", Icon::Download, strings.transfers_download),
            RowCommand::ToLocal => ("to_local", Icon::ChevronLeft, strings.files_to_local),
            RowCommand::ToRemote => ("to_remote", Icon::ChevronRight, strings.files_to_remote),
            RowCommand::Rename => ("rename", Icon::Pencil, strings.files_rename),
            RowCommand::Delete => ("delete", Icon::Trash, strings.files_delete),
        };
        let selector = files_element_id(source, &format!("{suffix}.{index}"));
        let name = name.to_owned();
        let button = if command == RowCommand::Delete {
            components::danger_icon_button(icon, metrics)
        } else {
            components::icon_only_button(icon, metrics)
        };
        button
            .size(metrics.hit_target())
            .id(selector.clone())
            .debug_selector(move || selector.to_string())
            .tooltip(components::tooltip(label))
            .when(cursor, |button| {
                button
                    .track_focus(self.files_bar.row_focus(source, slot))
                    .focus(files_focus_ring)
            })
            // A press leaves the keyboard with the list, as it does on any other row.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |view, _event, window, _cx| {
                    window.focus(view.files_panel_focus(source));
                    window.prevent_default();
                }),
            )
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, _window, cx| {
                    // The column answers Enter and Space on its own stops.
                    if !event.is_keyboard() {
                        view.files_run_row_command(id, source, &name, kind, command, cx);
                    }
                }),
            )
    }
}
