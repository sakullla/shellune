//! Markdown editing controls. Only an open menu needs its library of templates or commands.

use super::*;

/// Nine buttons, two separators and a flexible spacer. Each separator also
/// has half a space of margin on each side.
const TOOLBAR_BUTTONS: f32 = 9.0;
const TOOLBAR_SPACES: f32 = 15.0;

impl ShelluneView {
    fn notes_apply_format(
        &mut self,
        format: MarkdownFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.notes_panel.editor.as_ref() {
            let body = editor.body.clone();
            body.update(cx, |area, cx| area.apply_markdown_format(format, cx));
            window.focus(body.read(cx).focus_handle());
            cx.notify();
        }
    }

    pub(super) fn notes_editor_toolbar(&self, editor: &NoteEditor, cx: &mut Context<Self>) -> Div {
        let strings = copy::notes_for(self.workspace.locale());
        let metrics = self.metrics();
        let padding = metrics.space(spacing::HAIRLINE);
        let gap = metrics.space(spacing::HALF);
        let borders = px(components::HAIRLINE_WIDTH * 2.);
        let available = self.notes_side_panel_drawn().then(|| {
            self.right_dock_tool_width(crate::app::workbench::DockTool::Notes)
                - metrics.scale(spacing::SNUG * 2.)
                - borders
                - padding * 2.
        });
        let decorations = gap * TOOLBAR_SPACES + borders;
        let size = available.map_or(metrics.compact_control_height(), |room| {
            ((room - decorations) / TOOLBAR_BUTTONS)
                .min(metrics.compact_control_height())
                .max(px(theme::HIT_TARGET))
        });
        let minimum = px(theme::HIT_TARGET) * TOOLBAR_BUTTONS;
        let compact = available.is_some_and(|room| room < minimum + decorations);
        let heading_in_menu = available.is_some_and(|room| room < minimum);
        let ink = theme::swatch(palette::TEXT_SECONDARY);
        let control = |id: &'static str, hint: &'static str| {
            self.panel_stop(div().id(id))
                .debug_selector(move || id.to_owned())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(size)
                .rounded(metrics.radius_small())
                .cursor_pointer()
                .text_size(metrics.caption_size())
                .text_color(ink)
                .hover(|s| {
                    s.bg(theme::swatch(palette::SURFACE_HOVER))
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                })
                .tooltip(components::tooltip(hint))
        };
        let button = |id, hint, format: MarkdownFormat, cx: &mut Context<Self>| {
            control(id, hint).on_click(cx.listener(move |this, _, window, cx| {
                this.notes_apply_format(format, window, cx);
            }))
        };
        let menu = |kind: PickerKind,
                    id: &'static str,
                    icon,
                    count: usize,
                    hint: &'static str,
                    cx: &mut Context<Self>| {
            let state = if count == 0 {
                ControlState::Disabled
            } else {
                ControlState::Resting
            };
            div().relative().flex().flex_none().child(
                components::icon_only_button_with_state(icon, state, metrics)
                    .size(size)
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .tooltip(components::tooltip(hint))
                    .when(self.picker_is_open(kind), |btn| {
                        btn.bg(theme::swatch(palette::ACCENT_TINT))
                    })
                    .when(count > 0, |btn| {
                        self.panel_menu_stop(
                            btn,
                            move |this, window, cx| {
                                this.toggle_picker(kind, count, window, cx);
                            },
                            cx,
                        )
                    }),
            )
        };
        let divider = || {
            div()
                .flex_none()
                .w(px(components::HAIRLINE_WIDTH))
                .h(metrics.icon_size())
                .mx(metrics.space(spacing::HALF))
                .bg(theme::swatch(palette::BORDER_STRONG))
        };

        let more_fmt_entries = [
            (
                "notes.editor.fmt.h1",
                strings.fmt_h1,
                "# ",
                strings.fmt_h1_hint,
                strings.fmt_group_text,
                MarkdownFormat::H1,
            ),
            (
                "notes.editor.fmt.h3",
                strings.fmt_h3,
                "### ",
                strings.fmt_h3_hint,
                strings.fmt_group_text,
                MarkdownFormat::H3,
            ),
            (
                "notes.editor.fmt.italic",
                strings.toolbar_italic,
                "*text*",
                strings.toolbar_italic_hint,
                strings.fmt_group_text,
                MarkdownFormat::Italic,
            ),
            (
                "notes.editor.fmt.strike",
                strings.fmt_strike,
                "~~text~~",
                strings.fmt_strike_hint,
                strings.fmt_group_text,
                MarkdownFormat::Strikethrough,
            ),
            (
                "notes.editor.fmt.bullet",
                strings.fmt_bullet,
                "- ",
                strings.fmt_bullet_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::BulletList,
            ),
            (
                "notes.editor.fmt.numbered",
                strings.fmt_numbered,
                "1. ",
                strings.fmt_numbered_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::NumberedList,
            ),
            (
                "notes.editor.fmt.quote",
                strings.toolbar_quote,
                "> ",
                strings.toolbar_quote_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Quote,
            ),
            (
                "notes.editor.fmt.callout",
                strings.fmt_callout,
                "[!NOTE]",
                strings.fmt_callout_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Callout,
            ),
            (
                "notes.editor.fmt.table",
                strings.fmt_table,
                "| | |",
                strings.fmt_table_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Table,
            ),
            (
                "notes.editor.fmt.link",
                strings.toolbar_link,
                "[](url)",
                strings.toolbar_link_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::Link,
            ),
            (
                "notes.editor.fmt.var",
                strings.fmt_var,
                "{{var}}",
                strings.fmt_var_hint,
                strings.fmt_group_blocks,
                MarkdownFormat::TemplateVar,
            ),
        ];

        let mut more = menu(
            PickerKind::NotesFormatMore,
            "notes.editor.fmt.more",
            Icon::More,
            more_fmt_entries.len() + usize::from(heading_in_menu),
            strings.fmt_more_hint,
            cx,
        );
        if self.picker_is_open(PickerKind::NotesFormatMore) {
            let (mut items, mut actions): (Vec<_>, Vec<_>) = more_fmt_entries
                .into_iter()
                .map(|(id, label, detail, hint, group, format)| {
                    (
                        PickerItem::new(id, label)
                            .detail(detail)
                            .group(group)
                            .tooltip(hint),
                        format,
                    )
                })
                .unzip();
            if heading_in_menu {
                items.insert(
                    1,
                    PickerItem::new("notes.editor.fmt.h2", strings.fmt_h2)
                        .detail("## ")
                        .group(strings.fmt_group_text)
                        .tooltip(strings.fmt_h2_hint),
                );
                actions.insert(1, MarkdownFormat::H2);
            }
            more = more.children(self.picker_popover(
                PickerKind::NotesFormatMore,
                items,
                move |this, index, window, cx| {
                    if let Some(&format) = actions.get(index) {
                        this.notes_apply_format(format, window, cx);
                    }
                },
                cx,
            ));
        }

        // The last two rows save the draft as a template and manage existing templates.
        let count = BUILTIN_NOTE_TEMPLATES.len() + self.notes.templates().len() + 2;
        let mut templates = menu(
            PickerKind::NotesTemplates,
            "notes.editor.templates.trigger",
            Icon::File,
            count,
            strings.starter_templates,
            cx,
        );
        if self.picker_is_open(PickerKind::NotesTemplates) {
            let mut tpl_items = Vec::new();
            let mut tpl_actions: Vec<EditorTemplateAction> = Vec::new();
            for (idx, builtin) in BUILTIN_NOTE_TEMPLATES.iter().enumerate() {
                let label = builtin_template_label(builtin.id, strings);
                tpl_items.push(
                    PickerItem::new(format!("notes.editor.tpl_menu.builtin.{idx}"), label)
                        .group(strings.templates_builtin_group)
                        .icon(Icon::File),
                );
                tpl_actions.push(EditorTemplateAction::Apply {
                    title: label.to_owned(),
                    tags: vec![builtin.tag.to_owned()],
                    body: builtin.body.to_owned(),
                });
            }
            for (idx, custom) in self.notes.templates().iter().enumerate() {
                tpl_items.push(
                    PickerItem::new(
                        format!("notes.editor.tpl_menu.custom.{idx}"),
                        custom.name.clone(),
                    )
                    .group(strings.templates_custom_group)
                    .icon(Icon::Star),
                );
                tpl_actions.push(EditorTemplateAction::Apply {
                    title: custom.title_template.clone(),
                    tags: custom.tags.clone(),
                    body: custom.body.clone(),
                });
            }
            tpl_items.push(
                PickerItem::new("notes.editor.tpl_menu.save_as", strings.template_save_as)
                    .icon(Icon::Plus)
                    .enabled(self.notes.can_write()),
            );
            tpl_actions.push(EditorTemplateAction::SaveDraftAsTemplate);
            tpl_items.push(
                PickerItem::new("notes.editor.tpl_menu.manage", strings.template_manage)
                    .icon(Icon::Settings),
            );
            tpl_actions.push(EditorTemplateAction::Manage);

            templates = templates.children(self.picker_popover(
                PickerKind::NotesTemplates,
                tpl_items,
                move |this, index, window, cx| match tpl_actions.get(index) {
                    Some(EditorTemplateAction::Apply { title, tags, body }) => {
                        this.notes_apply_template_into_editor(title, tags, body, Some(window), cx);
                    }
                    Some(EditorTemplateAction::SaveDraftAsTemplate) => {
                        this.open_note_template_manager(None, true, cx);
                    }
                    Some(EditorTemplateAction::Manage) => {
                        this.open_note_template_manager(None, false, cx);
                    }
                    None => {}
                },
                cx,
            ));
        }

        let saved_snippets = self.snippets.snippets();
        let hint = if saved_snippets.is_empty() {
            strings.insert_snippet_empty
        } else {
            strings.insert_snippet_hint
        };
        let mut snippets = menu(
            PickerKind::NotesInsertSnippet,
            "notes.editor.insert_snippet",
            Icon::Terminal,
            saved_snippets.len(),
            hint,
            cx,
        );
        if self.picker_is_open(PickerKind::NotesInsertSnippet) {
            let snippet_items: Vec<PickerItem> = saved_snippets
                .iter()
                .enumerate()
                .map(|(idx, snippet)| {
                    let first_line = snippet
                        .body()
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("")
                        .to_owned();
                    PickerItem::new(
                        format!("notes.editor.snippet.{idx}"),
                        snippet.name().to_owned(),
                    )
                    .detail(first_line)
                    .icon(Icon::Terminal)
                })
                .collect();

            let bodies: Vec<_> = saved_snippets.iter().map(|s| s.body().to_owned()).collect();
            snippets = snippets.children(self.picker_popover(
                PickerKind::NotesInsertSnippet,
                snippet_items,
                move |this, index, window, cx| {
                    if let Some(body) = bodies.get(index) {
                        this.notes_insert_snippet_into_editor(body, Some(window), cx);
                    }
                },
                cx,
            ));
        }

        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .when(!compact, |bar| bar.gap(gap))
            .p(padding)
            .bg(theme::swatch(palette::SURFACE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "notes.editor.toolbar".to_owned())
            .when(!heading_in_menu, |bar| {
                bar.child(
                    button(
                        "notes.editor.fmt.h2",
                        strings.fmt_h2_hint,
                        MarkdownFormat::H2,
                        cx,
                    )
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("H2"),
                )
            })
            .child(
                button(
                    "notes.editor.fmt.bold",
                    strings.fmt_bold_hint,
                    MarkdownFormat::Bold,
                    cx,
                )
                .text_size(metrics.label_size())
                .font_weight(FontWeight::BOLD)
                .child("B"),
            )
            .when(!compact, |bar| bar.child(divider()))
            .child(
                button(
                    "notes.editor.fmt.code",
                    strings.fmt_code_hint,
                    MarkdownFormat::InlineCode,
                    cx,
                )
                .font_family(monospace_family())
                .child("`x`"),
            )
            .child(
                button(
                    "notes.editor.fmt.code_block",
                    strings.fmt_code_block_hint,
                    MarkdownFormat::CodeBlock,
                    cx,
                )
                .font_family(monospace_family())
                .child("</>"),
            )
            .child(
                button(
                    "notes.editor.fmt.checklist",
                    strings.fmt_checklist_hint,
                    MarkdownFormat::Checklist,
                    cx,
                )
                .child(icons::icon(Icon::Check, metrics.small_icon_size(), ink)),
            )
            .child(more)
            .child(div().flex_1().min_w_0())
            .child(templates)
            .child(snippets)
            .when(!compact, |bar| bar.child(divider()))
            .child(
                control("notes.editor.fmt.mono", strings.fmt_mono_hint)
                    .font_family(monospace_family())
                    .when(editor.monospace, |b| {
                        b.bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(editor) = this.notes_panel.editor.as_mut() {
                            editor.monospace = !editor.monospace;
                            let next = editor.monospace;
                            editor
                                .body
                                .update(cx, |area, cx| area.set_monospace(next, cx));
                            cx.notify();
                        }
                    }))
                    .child("Aa"),
            )
    }
}
