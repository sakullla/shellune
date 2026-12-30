//! Actions which stay put while reading or finding text in a long note.

use super::*;

#[derive(Clone, Copy)]
enum ReaderAction {
    /// A line to read: it cannot be picked.
    Fact,
    Find,
    Outline,
    Details,
    FocusReading,
    AttachToAi,
    Pin,
    CopyMarkdown,
    Duplicate,
    Export,
    ResetTasks,
    Delete,
}

impl ShelluneView {
    /// The reader's row away from the side panel, with Edit and the menu at its end. On the
    /// full page it is the page's title row, at the place of `components::page_header`; in
    /// the dialog it says whose note it is. In the side panel the same controls stand in
    /// the panel's head (R6, R7).
    pub(super) fn notes_reader_header(
        &self,
        note: &Note,
        fit: NotesFit,
        show_dock: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let workspace = fit == NotesFit::Workspace;
        let leading = if workspace {
            let title = SharedString::from(note.title().to_owned());
            div().flex_1().min_w_0().child(
                div()
                    .id("notes.detail.title")
                    .debug_selector(|| "header.title".to_owned())
                    .w_full()
                    .min_w_0()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(metrics.heading_size())
                    .font_weight(metrics.title_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .tooltip(components::tooltip(title.clone()))
                    .child(components::line_text(title)),
            )
        } else {
            let (scope, tone) = self.scope_badge_label(note.scope());
            div().flex().flex_1().min_w_0().child(
                self.note_scope_mark(note.scope(), scope, tone)
                    .debug_selector(|| "notes.detail.scope".to_owned()),
            )
        };
        let inner = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .when(workspace, |row| {
                row.max_w(metrics.scale(NOTES_DOC_MAX_WIDTH))
                    .mx_auto()
                    .gap(metrics.space(spacing::SNUG))
            })
            .when(!workspace, |row| row.gap(metrics.space(spacing::HALF)))
            .child(leading)
            .child(self.notes_reader_tools(note, workspace, false, cx))
            .when(show_dock, |row| {
                row.child(self.notes_fullscreen_dock_button(cx))
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .when(workspace, |row| {
                row.px(metrics.space(components::PAGE_MARGIN))
                    .pt(metrics.space(components::PAGE_MARGIN))
                    .pb(components::page_title_gap(metrics))
            })
            .when(!workspace, |row| row.pb(metrics.space(spacing::TIGHT)))
            .debug_selector(|| "notes.detail.header".to_owned())
            .child(inner)
    }

    /// The way back from a note open in the side panel: to the list, or out of focus
    /// reading.
    pub(super) fn notes_reader_back(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let slot = div().flex().flex_1().min_w_0();
        if self.notes_panel.focus_reading {
            return slot.child(
                self.panel_stop(
                    components::icon_only_button(Icon::FullscreenExit, metrics)
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .id("notes.side.focus_reading"),
                )
                .debug_selector(|| "notes.side.focus_reading".to_owned())
                .tooltip(components::tooltip(strings.exit_focus_reading))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.notes_set_focus_reading(false, cx);
                })),
            );
        }
        slot.child(
            self.panel_stop(
                components::icon_label_button_sized(
                    Icon::ChevronLeft,
                    strings.back_to_list,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
                .id("notes.detail.back"),
            )
            .debug_selector(|| "notes.detail.back".to_owned())
            .on_click(cx.listener(|this, _, _, cx| this.notes_close_side_detail(cx))),
        )
    }

    /// Edit and the menu with everything else.
    pub(super) fn notes_reader_tools(
        &self,
        note: &Note,
        words: bool,
        side: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let id = note.id();
        let writable = self.notes.can_write();
        let state = if writable {
            ControlState::Resting
        } else {
            ControlState::Disabled
        };
        let edit = if words {
            components::compact_button_with_state(strings.edit, Variant::Ghost, state, metrics)
        } else {
            components::icon_only_button_with_state(Icon::Pencil, state, metrics)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                edit.id("notes.detail.edit")
                    .debug_selector(|| "notes.detail.edit".to_owned())
                    .tooltip(components::tooltip(strings.edit))
                    .when(writable, |button| {
                        self.panel_stop(button).on_click(
                            cx.listener(move |this, _, _, cx| this.open_edit_note(id, cx)),
                        )
                    }),
            )
            .child(self.notes_reader_more(note, side, cx))
    }

    fn notes_set_focus_reading(&mut self, on: bool, cx: &mut Context<Self>) {
        self.notes_panel.focus_reading = on;
        self.notes_panel.list_focus_pending = true;
        cx.notify();
    }

    pub(super) fn note_scope_mark(&self, scope: &NoteScope, label: String, tone: Tone) -> Div {
        let metrics = self.metrics();
        let warning = tone == Tone::Warning;
        let icon = match scope {
            _ if warning => Icon::AlertTriangle,
            NoteScope::Global => Icon::Globe,
            NoteScope::Host { .. } => Icon::Server,
            NoteScope::Group { .. } => Icon::Folder,
        };
        let ink = theme::swatch(if warning {
            palette::WARNING
        } else {
            palette::TEXT_SECONDARY
        });
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .text_size(metrics.caption_size())
            .text_color(ink)
            .child(icons::icon(icon, metrics.small_icon_size(), ink).flex_none())
            .child(div().min_w_0().truncate().child(SharedString::from(label)))
    }

    fn notes_reader_more(&self, note: &Note, side: bool, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let id = note.id();
        let can_write = self.notes.can_write();
        let pinned = note.pinned();
        let (tasks_done, tasks_total) = count_markdown_tasks(note.body());
        let focus = side && self.notes_panel.focus_reading;
        let locale = self.workspace.locale();
        // What the note is, before what can be done with it (R8).
        let age = copy::relative_time(note.updated_unix(), now_unix(), locale);
        let mut menu = vec![(
            PickerItem::new(
                "notes.detail.updated",
                copy::fill(strings.updated, &[("time", age.as_str())]),
            )
            .enabled(false),
            ReaderAction::Fact,
        )];
        if tasks_total > 0 {
            menu.push((
                PickerItem::new(
                    "notes.detail.tasks",
                    copy::fill(
                        strings.task_progress,
                        &[
                            ("done", &tasks_done.to_string()),
                            ("total", &tasks_total.to_string()),
                        ],
                    ),
                )
                .enabled(false),
                ReaderAction::Fact,
            ));
        }
        menu.push((
            PickerItem::new("notes.detail.find", strings.find_in_note).icon(Icon::Search),
            ReaderAction::Find,
        ));
        if note_outline(note).len() >= 2 {
            menu.push((
                PickerItem::new("notes.detail.outline.toggle", strings.outline_button)
                    .icon(Icon::TabList),
                ReaderAction::Outline,
            ));
        }
        if side && !focus {
            let words = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            let (label, icon) = if self.notes_side_header_expanded {
                (words.runbook_header_collapse, Icon::ChevronUp)
            } else {
                (words.runbook_header_expand, Icon::ChevronDown)
            };
            menu.push((
                PickerItem::new("notes.side.details", label).icon(icon),
                ReaderAction::Details,
            ));
            menu.push((
                PickerItem::new("notes.side.focus_reading", strings.focus_reading).icon(Icon::Zoom),
                ReaderAction::FocusReading,
            ));
        }
        if self.ai_enabled {
            menu.push((
                PickerItem::new("notes.detail.attach_ai", strings.attach_to_ai).icon(Icon::Sparkle),
                ReaderAction::AttachToAi,
            ));
        }
        menu.push((
            PickerItem::new(
                "notes.detail.pin",
                if pinned { strings.unpin } else { strings.pin },
            )
            .icon(if pinned { Icon::StarFilled } else { Icon::Star })
            .enabled(can_write),
            ReaderAction::Pin,
        ));
        menu.push((
            PickerItem::new("notes.detail.copy_md", strings.copy_markdown).icon(Icon::Copy),
            ReaderAction::CopyMarkdown,
        ));
        menu.push((
            PickerItem::new("notes.detail.duplicate", strings.duplicate)
                .icon(Icon::Copy)
                .enabled(can_write),
            ReaderAction::Duplicate,
        ));
        menu.push((
            PickerItem::new("notes.detail.export", strings.export_markdown).icon(Icon::Download),
            ReaderAction::Export,
        ));
        if tasks_done > 0 {
            menu.push((
                PickerItem::new("notes.detail.reset_tasks", strings.reset_checklist)
                    .icon(Icon::Refresh)
                    .enabled(can_write),
                ReaderAction::ResetTasks,
            ));
        }
        menu.push((
            PickerItem::new("notes.detail.delete", strings.delete)
                .icon(Icon::Trash)
                .tooltip(strings.delete_hint)
                .enabled(can_write),
            ReaderAction::Delete,
        ));
        let (items, actions): (Vec<_>, Vec<_>) = menu.into_iter().unzip();
        let count = items.len();
        div()
            .relative()
            .flex()
            .flex_none()
            .child(
                self.panel_menu_stop(
                    components::icon_only_button(Icon::More, metrics).id("notes.detail.more"),
                    move |this, window, cx| {
                        this.notes_panel.outline_open = false;
                        this.toggle_picker(PickerKind::NotesDetailMore(id), count, window, cx);
                    },
                    cx,
                )
                .debug_selector(|| "notes.detail.more".to_owned())
                .tooltip(components::tooltip(strings.more_actions)),
            )
            .children(self.picker_popover(
                PickerKind::NotesDetailMore(id),
                items,
                move |this, index, _window, cx| match actions.get(index) {
                    Some(ReaderAction::Find) => this.notes_open_find(cx),
                    Some(ReaderAction::Outline) => {
                        this.notes_panel.outline_open = true;
                        cx.notify();
                    }
                    Some(ReaderAction::Details) => {
                        this.notes_side_header_expanded = !this.notes_side_header_expanded;
                        cx.notify();
                    }
                    Some(ReaderAction::FocusReading) => this.notes_set_focus_reading(true, cx),
                    Some(ReaderAction::AttachToAi) => this.attach_note_to_ai(id, cx),
                    Some(ReaderAction::Pin) => this.toggle_note_pinned(id, cx),
                    Some(ReaderAction::CopyMarkdown) => this.copy_note_markdown(id, cx),
                    Some(ReaderAction::Duplicate) => this.duplicate_note(id, cx),
                    Some(ReaderAction::Export) => this.export_note_markdown(id, cx),
                    Some(ReaderAction::ResetTasks) => this.reset_note_tasks(id, cx),
                    Some(ReaderAction::Delete) if this.notes.can_write() => {
                        this.notes_panel.pending_mismatch_run = None;
                        this.notes_panel.pending_delete = Some(id);
                        this.notes_panel.outline_open = false;
                        cx.notify();
                    }
                    _ => {}
                },
                cx,
            ))
    }
}
