//! Markdown editing controls. Only an open menu needs its library of templates or commands.

use super::*;

/// What a row of the format menu does.
#[derive(Clone, Copy)]
enum MenuAction {
    Format(MarkdownFormat),
    /// Opens the templates in the menu's place.
    Templates,
    /// Opens the saved commands in the menu's place.
    Snippets,
    Monospace,
}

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

    fn notes_toggle_monospace(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.notes_panel.editor.as_mut() {
            editor.monospace = !editor.monospace;
            let next = editor.monospace;
            editor
                .body
                .update(cx, |area, cx| area.set_monospace(next, cx));
            cx.notify();
        }
    }

    /// Bold, code block and checklist, and one menu with every other format, the templates
    /// and the saved commands (R8). Without room for the three, `quick` is off and the menu
    /// holds them too (R7).
    pub(super) fn notes_editor_toolbar(
        &self,
        editor: &NoteEditor,
        quick: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let strings = copy::notes_for(self.workspace.locale());
        let metrics = self.metrics();
        let ink = theme::swatch(palette::TEXT_SECONDARY);
        let control = |id: &'static str, hint: &'static str| {
            self.panel_stop(div().id(id))
                .debug_selector(move || id.to_owned())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics.compact_control_height())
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
        let common = [
            (
                "notes.editor.fmt.bold",
                strings.fmt_bold,
                "**text**",
                strings.fmt_bold_hint,
                strings.fmt_group_text,
                MarkdownFormat::Bold,
            ),
            (
                "notes.editor.fmt.code_block",
                strings.fmt_code_block,
                "```",
                strings.fmt_code_block_hint,
                strings.fmt_group_text,
                MarkdownFormat::CodeBlock,
            ),
            (
                "notes.editor.fmt.checklist",
                strings.fmt_checklist,
                "- [ ]",
                strings.fmt_checklist_hint,
                strings.fmt_group_text,
                MarkdownFormat::Checklist,
            ),
        ];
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
                "notes.editor.fmt.h2",
                strings.fmt_h2,
                "## ",
                strings.fmt_h2_hint,
                strings.fmt_group_text,
                MarkdownFormat::H2,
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
                "notes.editor.fmt.code",
                strings.fmt_code,
                "`code`",
                strings.fmt_code_hint,
                strings.fmt_group_text,
                MarkdownFormat::InlineCode,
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

        // The last two rows save the draft as a template and manage existing templates.
        let template_count = BUILTIN_NOTE_TEMPLATES.len() + self.notes.templates().len() + 2;
        let saved_snippets = self.snippets.snippets();
        let snippet_count = saved_snippets.len();
        let mut items = vec![
            PickerItem::new("notes.editor.templates.trigger", strings.starter_templates)
                .icon(Icon::File)
                .group(strings.fmt_group_insert),
            PickerItem::new("notes.editor.insert_snippet", strings.insert_snippet)
                .icon(Icon::Terminal)
                .group(strings.fmt_group_insert)
                .enabled(snippet_count > 0)
                .tooltip(if snippet_count == 0 {
                    strings.insert_snippet_empty
                } else {
                    strings.insert_snippet_hint
                }),
        ];
        let mut actions = vec![MenuAction::Templates, MenuAction::Snippets];
        for (id, label, detail, hint, group, format) in common
            .into_iter()
            .filter(|_| !quick)
            .chain(more_fmt_entries)
        {
            items.push(
                PickerItem::new(id, label)
                    .detail(detail)
                    .group(group)
                    .tooltip(hint),
            );
            actions.push(MenuAction::Format(format));
        }
        items.push(
            PickerItem::new("notes.editor.fmt.mono", strings.fmt_mono)
                .group(strings.fmt_group_view)
                .tooltip(strings.fmt_mono_hint)
                .chosen(editor.monospace),
        );
        actions.push(MenuAction::Monospace);
        let count = items.len();
        let open = [
            PickerKind::NotesFormatMore,
            PickerKind::NotesTemplates,
            PickerKind::NotesInsertSnippet,
        ]
        .into_iter()
        .any(|kind| self.picker_is_open(kind));
        let mut more = div()
            .relative()
            .flex()
            .flex_none()
            .child(
                self.panel_menu_stop(
                    components::icon_only_button(Icon::More, metrics)
                        .when(open, |button| {
                            button.bg(theme::swatch(palette::ACCENT_TINT))
                        })
                        .id("notes.editor.fmt.more"),
                    move |this, window, cx| {
                        this.toggle_picker(PickerKind::NotesFormatMore, count, window, cx);
                    },
                    cx,
                )
                .debug_selector(|| "notes.editor.fmt.more".to_owned())
                .tooltip(components::tooltip(strings.fmt_more_hint)),
            )
            .children(self.picker_popover(
                PickerKind::NotesFormatMore,
                items,
                move |this, index, window, cx| match actions.get(index) {
                    Some(&MenuAction::Format(format)) => {
                        this.notes_apply_format(format, window, cx);
                    }
                    Some(MenuAction::Templates) => {
                        this.toggle_picker(PickerKind::NotesTemplates, template_count, window, cx);
                    }
                    Some(MenuAction::Snippets) => {
                        this.toggle_picker(
                            PickerKind::NotesInsertSnippet,
                            snippet_count,
                            window,
                            cx,
                        );
                    }
                    Some(MenuAction::Monospace) => this.notes_toggle_monospace(cx),
                    None => {}
                },
                cx,
            ));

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

            more = more.children(self.picker_popover(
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
            more = more.children(self.picker_popover(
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
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "notes.editor.toolbar".to_owned())
            .when(quick, |row| {
                row.child(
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
                    .child(icons::icon(
                        Icon::Check,
                        metrics.small_icon_size(),
                        ink,
                    )),
                )
            })
            .child(more)
    }
}
