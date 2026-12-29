//! Edit a tab's name and colour together. Dismissing the form never writes either.

use super::super::TabRename;
use super::*;

impl ShelluneView {
    pub(in crate::app::view) fn open_tab_rename(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = self.workspace.layout();
        let Some(index) = layout.tabs().iter().position(|entry| entry.id() == tab) else {
            return;
        };
        let session = layout.anchor_of(index);
        let entry = &layout.tabs()[index];
        let current = self.workspace.tab_custom_title(tab).unwrap_or_default();
        let accent = entry.accent();
        let placeholder = entry.title().to_owned();
        let field = cx.new(|cx| {
            let mut field = TextField::with_text(placeholder, current, cx);
            field.set_tab_stop(true);
            field.select_all(cx);
            field
        });
        let watch = cx.observe(&field, |_, _, cx| cx.notify());
        // Preserve the switcher's own return target and search caret.
        if self.tab_list.is_none() {
            self.remember_focus(window, cx);
        }
        let focus = cx.focus_handle();
        window.focus(field.read(cx).focus_handle());
        self.accent_hover = None;
        self.tab_rename = Some(TabRename {
            tab,
            session,
            field,
            accent,
            focus,
            return_to: self.tab_list.take(),
            _watch: watch,
        });
        cx.notify();
    }

    pub(in crate::app::view) fn close_tab_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.finish_tab_rename(cx) {
            self.restore_overlay_focus(window, cx);
        }
    }

    pub(super) fn finish_tab_rename(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.tab_rename.take() else {
            return false;
        };
        self.accent_hover = None;
        self.tab_list = dialog
            .return_to
            .filter(|_| self.workspace.layout().has_tabs());
        cx.notify();
        true
    }

    fn submit_tab_rename(&mut self, tab: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.tab_rename.as_ref().filter(|draft| draft.tab == tab) else {
            return;
        };
        let field = dialog.field.read(cx);
        if field.is_composing() {
            return;
        }
        let entered = field.text().trim();
        if entered.chars().count() > MAX_TAB_NAME_CHARS {
            window.focus(field.focus_handle());
            return;
        }
        let title = (!entered.is_empty()).then(|| entered.to_owned());
        let accent = dialog.accent;
        // Both changes belong to the same saved layout.
        let renamed = self.workspace.rename_tab(tab, title);
        let recolored = self.workspace.recolor_tab(tab, accent);
        if renamed || recolored {
            self.checkpoint_layout();
        }
        self.close_tab_rename(window, cx);
    }

    fn tab_rename_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.tab_rename.as_ref() else {
            return;
        };
        if dialog.field.read(cx).is_composing() {
            return;
        }
        let m = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "escape" if !m.modified() => self.close_tab_rename(window, cx),
            "tab" if !m.platform && !m.control && !m.alt => {
                window.cycle_focus_within(&dialog.focus, m.shift);
                cx.notify();
            }
            "enter"
                if (!m.modified() && dialog.field.read(cx).focus_handle().is_focused(window))
                    || (m.secondary() && m.number_of_modifiers() == 1) =>
            {
                self.submit_tab_rename(dialog.tab, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn replace_tab_draft(
        &self,
        tab: TabId,
        shorten: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = self.tab_rename.as_ref().filter(|draft| draft.tab == tab) else {
            return;
        };
        dialog.field.update(cx, |field, cx| {
            let text = if shorten {
                tab_name_in_limits(field.text())
            } else {
                String::new()
            };
            field.replace_all(&text, cx);
            window.focus(field.focus_handle());
        });
    }

    pub(in crate::app::view) fn tab_rename_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self.tab_rename.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let tab = dialog.tab;
        let original = self.workspace.layout().tab(tab)?.title();
        let target = dialog
            .session
            .and_then(|id| self.workspace.session(id))
            .map(|session| match session.kind() {
                SessionKind::Local { .. } => program_label(&session_target(&self.book, session)),
                _ => self.target_of(session),
            });
        let subtitle = match target {
            Some(target) if !target.is_empty() && original != target => {
                format!("{original} · {target}")
            }
            _ => original.to_owned(),
        };
        let count = dialog.field.read(cx).text().trim().chars().count();
        let over = count > MAX_TAB_NAME_CHARS;
        let (header, hint) = self.modal_header(
            strings.tab_rename_title.to_owned(),
            Some(subtitle),
            "tab.rename.close",
            cx,
            move |view, cx| {
                if view
                    .tab_rename
                    .as_ref()
                    .is_some_and(|draft| draft.tab == tab)
                    && view.finish_tab_rename(cx)
                {
                    view.restore_focus_pending = true;
                }
            },
        );
        let mut name = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::NARROW))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(theme::swatch(colors::TEXT_SECONDARY))
                    .text_size(metrics.caption_size())
                    .child(strings.tab_rename_placeholder)
                    .child(
                        div()
                            .debug_selector(|| "tab.rename.count".to_owned())
                            .when(over, |n| n.text_color(Tone::Danger.text()))
                            .child(SharedString::from(format!(
                                "{count} / {MAX_TAB_NAME_CHARS}"
                            ))),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "tab.rename.field".to_owned())
                    .child(dialog.field.clone()),
            );
        if over {
            let fill =
                |s| SharedString::from(copy::fill(s, &[("max", &MAX_TAB_NAME_CHARS.to_string())]));
            name = name.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "tab.rename.limit".to_owned())
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .whitespace_normal()
                            .text_color(Tone::Danger.text())
                            .text_size(metrics.caption_size())
                            .child(fill(strings.tab_rename_limit)),
                    )
                    .child(components::tab_button(
                        components::compact_button(
                            fill(strings.tab_rename_trim),
                            Variant::Secondary,
                            metrics,
                        )
                        .id("tab.rename.trim")
                        .debug_selector(|| "tab.rename.trim".to_owned())
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.replace_tab_draft(tab, true, window, cx)
                            },
                        )),
                    )),
            );
        } else {
            name = name.child(
                div()
                    .debug_selector(|| "tab.rename.hint".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_SECONDARY))
                    .child(if count == 0 {
                        strings.tab_rename_empty
                    } else {
                        strings.tab_rename_hint
                    }),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(metrics.space(spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::SNUG))
            .child(name)
            .child(self.tab_accent_choices(tab, AccentRow::Rename, None, cx));
        let restore = if count > 0 {
            components::tab_button(
                components::dialog_button(strings.tab_rename_auto, Variant::Ghost, metrics)
                    .id("tab.rename.auto")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.replace_tab_draft(tab, false, window, cx)
                    })),
            )
        } else {
            components::dialog_button_with_state(
                strings.tab_rename_auto,
                Variant::Ghost,
                components::ControlState::Disabled,
                metrics,
            )
            .id("tab.rename.auto")
        };
        let save = if !over {
            components::tab_button(
                components::dialog_button(strings.tab_rename_save, Variant::Primary, metrics)
                    .id("tab.rename.save")
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.submit_tab_rename(tab, window, cx)
                    })),
            )
        } else {
            components::dialog_button_with_state(
                strings.tab_rename_save,
                Variant::Primary,
                components::ControlState::Disabled,
                metrics,
            )
            .id("tab.rename.save")
        };
        let footer = components::modal_footer(metrics)
            .child(
                restore
                    .ml(-crate::app::view::shell::dialog_ghost_inset(metrics))
                    .debug_selector(|| "tab.rename.auto".to_owned()),
            )
            .child(div().flex_1())
            .child(components::tab_button(
                components::dialog_button(copy::ux().fwd_cancel, Variant::Soft, metrics)
                    .id("tab.rename.cancel")
                    .debug_selector(|| "tab.rename.cancel".to_owned())
                    .on_click(cx.listener(|view, _, window, cx| view.close_tab_rename(window, cx))),
            ))
            .child(save.debug_selector(|| "tab.rename.save".to_owned()));
        Some(
            self.modal(
                window,
                "tab.rename.dialog",
                520.0,
                ModalContent {
                    header,
                    subtitle: hint,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
            )
            .tab_group()
            .track_focus(&dialog.focus)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.tab_rename_key(event, window, cx)
            })),
        )
    }
}
