//! Actions which stay put while reading or finding text in a long note.

use super::*;

/// Narrower docks use the Back arrow with the same tooltip.
const BACK_LABEL_MIN_WIDTH: f32 = 362.0;

#[derive(Clone, Copy)]
enum ReaderAction {
    Pin,
    CopyMarkdown,
    Duplicate,
    Export,
    ResetTasks,
    Delete,
}

impl ShelluneView {
    pub(super) fn notes_reader_header(
        &self,
        note: &Note,
        fit: NotesFit,
        show_dock: bool,
        outline: bool,
        can_reset: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::notes_for(locale);
        let side = fit == NotesFit::SidePanel;
        let workspace = fit == NotesFit::Workspace;
        let focus = side && self.notes_panel.focus_reading;
        let id = note.id();
        let writable = self.notes.can_write();
        let write_state = if writable {
            ControlState::Resting
        } else {
            ControlState::Disabled
        };
        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .when(workspace, |row| {
                row.px(metrics.scale(NOTES_DOC_INSET))
                    .py(metrics.space(spacing::SNUG))
                    .border_b_1()
                    .border_color(theme::swatch(palette::BORDER))
            })
            .when(!workspace, |row| row.pb(metrics.space(spacing::TIGHT)))
            .debug_selector(|| "notes.detail.header".to_owned());
        if side {
            header = header.when(focus, |row| {
                row.child(
                    div()
                        .debug_selector(|| "notes.side.focus_view".to_owned())
                        .child(self.notes_focus_button(true, cx)),
                )
            });
        }
        if side && !focus {
            let show_words = self.right_dock_tool_width(crate::app::workbench::DockTool::Notes)
                >= metrics.scale(BACK_LABEL_MIN_WIDTH);
            let button = if show_words {
                components::icon_label_button_sized(
                    Icon::ChevronLeft,
                    strings.back_to_list,
                    Variant::Ghost,
                    components::ButtonSize::Compact,
                    metrics,
                )
            } else {
                components::icon_only_button(Icon::ChevronLeft, metrics)
            };
            header = header.child(
                self.panel_stop(button.id("notes.detail.back"))
                    .debug_selector(|| "notes.detail.back".to_owned())
                    .tooltip(components::tooltip(strings.back_to_list))
                    .on_click(cx.listener(|this, _, _, cx| this.notes_close_side_detail(cx))),
            );
        }
        if !side {
            let (scope, tone) = self.scope_badge_label(note.scope());
            header = header.child(
                self.note_scope_mark(note.scope(), scope, tone)
                    .debug_selector(|| "notes.detail.scope".to_owned()),
            );
        }
        header = header.child(div().flex_1().min_w_0());
        let mut tools = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "notes.detail.head_row".to_owned());
        if side && !focus {
            tools = tools.child(self.notes_focus_button(false, cx));
        }
        if outline && (!side || focus) {
            tools = tools.child(self.notes_outline_button(cx));
        }
        tools = tools.child(
            self.panel_stop(
                components::icon_only_button(Icon::Search, metrics).id("notes.detail.find"),
            )
            .debug_selector(|| "notes.detail.find".to_owned())
            .when(self.notes_panel.find_open, |btn| {
                btn.bg(theme::swatch(palette::ACCENT_TINT))
            })
            .tooltip(components::tooltip(strings.find_in_note))
            .on_click(cx.listener(|this, _, _, cx| {
                if this.notes_panel.find_open {
                    this.notes_close_find(cx);
                } else {
                    this.notes_open_find(cx);
                }
            })),
        );
        if !side {
            let pinned = note.pinned();
            let copied = self.is_copied_feedback("notes.detail.copy_md");
            tools = tools
                .child(
                    components::icon_only_button_with_state(
                        if pinned { Icon::StarFilled } else { Icon::Star },
                        write_state,
                        metrics,
                    )
                    .id("notes.detail.pin")
                    .debug_selector(|| "notes.detail.pin".to_owned())
                    .when(pinned && writable, |btn| {
                        btn.bg(theme::swatch(palette::ACCENT_TINT))
                    })
                    .tooltip(components::tooltip(if pinned {
                        strings.unpin
                    } else {
                        strings.pin
                    }))
                    .when(writable, |btn| {
                        self.panel_stop(btn).on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_note_pinned(id, cx)),
                        )
                    }),
                )
                .child(
                    self.panel_stop(
                        components::icon_only_button(
                            if copied { Icon::Check } else { Icon::Copy },
                            metrics,
                        )
                        .id("notes.detail.copy_md"),
                    )
                    .debug_selector(|| "notes.detail.copy_md".to_owned())
                    .tooltip(components::tooltip(if copied {
                        copy::shared_for(locale).copied_short
                    } else {
                        strings.copy_markdown
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_note_markdown(id, cx))),
                );
        }
        if self.ai_enabled && !focus {
            tools = tools.child(
                self.panel_stop(
                    components::icon_only_button(Icon::Sparkle, metrics)
                        .id("notes.detail.attach_ai"),
                )
                .debug_selector(|| "notes.detail.attach_ai".to_owned())
                .tooltip(components::tooltip(strings.attach_to_ai))
                .on_click(cx.listener(move |this, _, _, cx| this.attach_note_to_ai(id, cx))),
            );
        }
        if !focus {
            tools = tools.child(self.notes_reader_more(note, side, can_reset, cx));
        }
        let edit = if workspace {
            components::compact_button_with_state(
                strings.edit,
                Variant::Secondary,
                write_state,
                metrics,
            )
            .ml(metrics.space(spacing::HAIRLINE))
        } else {
            components::icon_only_button_with_state(Icon::Pencil, write_state, metrics)
        };
        tools = tools.child(
            edit.id("notes.detail.edit")
                .debug_selector(|| "notes.detail.edit".to_owned())
                .tooltip(components::tooltip(strings.edit))
                .when(writable, |btn| {
                    self.panel_stop(btn)
                        .on_click(cx.listener(move |this, _, _, cx| this.open_edit_note(id, cx)))
                }),
        );
        if show_dock {
            tools = tools.child(self.notes_fullscreen_dock_button(cx));
        }
        header.child(tools)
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

    fn notes_focus_button(&self, focus: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let strings = copy::notes_for(self.workspace.locale());
        self.panel_stop(
            components::icon_only_button(
                if focus {
                    Icon::FullscreenExit
                } else {
                    Icon::Zoom
                },
                self.metrics(),
            )
            .id("notes.side.focus_reading"),
        )
        .debug_selector(|| "notes.side.focus_reading".to_owned())
        .when(focus, |btn| btn.bg(theme::swatch(palette::ACCENT_TINT)))
        .tooltip(components::tooltip(if focus {
            strings.exit_focus_reading
        } else {
            strings.focus_reading
        }))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.notes_panel.focus_reading = !focus;
            this.notes_panel.list_focus_pending = true;
            cx.notify();
        }))
    }

    pub(super) fn notes_outline_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let strings = copy::notes_for(self.workspace.locale());
        self.panel_stop(
            components::icon_only_button(Icon::TabList, self.metrics())
                .id("notes.detail.outline.toggle"),
        )
        .debug_selector(|| "notes.detail.outline.toggle".to_owned())
        .tooltip(components::tooltip(strings.outline_button))
        .when(self.notes_panel.outline_open, |btn| {
            btn.bg(theme::swatch(palette::ACCENT_TINT))
        })
        .on_click(cx.listener(|this, _, _, cx| {
            this.notes_panel.outline_open = !this.notes_panel.outline_open;
            cx.notify();
        }))
    }

    fn notes_reader_more(
        &self,
        note: &Note,
        side: bool,
        can_reset: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::notes_for(self.workspace.locale());
        let id = note.id();
        let can_write = self.notes.can_write();
        let pinned = note.pinned();
        let mut menu = Vec::new();
        if side {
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
        }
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
        if can_reset {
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
