//! Fixed navigation and actions shared by all five host forms.

use super::*;

const HOST_DIALOG_WIDTH: f32 = 640.;
const PROTOCOL_WIDTH: f32 = 320.;
/// Room for a port and a user name beside each other at their own floors.
const ACCOUNT_CELL_MIN_WIDTH: f32 = 252.;
const DIAGNOSTICS_MAX_HEIGHT: f32 = 160.;

impl ShelluneView {
    pub(super) fn host_basic_fields(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(self.metrics().roomy(spacing::SNUG, spacing::BASE))
    }

    /// The line between two groups of one page: a dialog is a card already, so its groups
    /// are not. The dark dialog swallows the fainter line cards use.
    pub(super) fn host_rule(&self) -> Div {
        components::card_divider().bg(theme::swatch(components::dialog_line()))
    }

    pub(super) fn host_section(&self, label: &'static str) -> Div {
        self.host_basic_fields()
            .child(components::form_section(label, self.metrics()))
    }

    /// The port and the user name as the right half of a form's first row, so the columns
    /// of that row line up with the halves of the rows under it.
    pub(in crate::app::view) fn account_cell(&self, port: Div, user: Div) -> Div {
        let metrics = self.metrics();
        components::form_cell(1.0, ACCOUNT_CELL_MIN_WIDTH, metrics)
            .child(components::form_row(metrics).child(port).child(user))
    }

    /// What a row of a host form has at least, inside the dialog's margins.
    pub(super) fn host_form_width(&self) -> gpui::Pixels {
        let metrics = self.metrics();
        metrics.scale(HOST_DIALOG_WIDTH).min(self.viewport_width)
            - metrics.space(spacing::LOOSE) * 4.0
    }

    /// Short choices share the heading line, leaving room for the full risk note.
    pub(super) fn host_switch_section(&self, label: &'static str, row: Div) -> Div {
        let metrics = self.metrics();
        self.host_basic_fields()
            .gap(metrics.space(spacing::NARROW))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(components::form_section(label, metrics))
                    .child(row),
            )
    }

    /// The folded part of a host form: one line that says how much of it is set, then
    /// the pages of optional settings (R9, ADR-10).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn host_advanced<T: Copy + Eq + 'static>(
        &self,
        prefix: &'static str,
        pages: Vec<(T, &'static str, &'static str, usize)>,
        active: T,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
        page: Div,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let controls = &self.host_editor_controls;
        let open = controls.advanced_open.get();
        let set: usize = pages.iter().map(|(_, _, _, count)| count).sum();
        let inside = if open {
            String::new()
        } else {
            pages
                .iter()
                .map(|(_, _, label, _)| *label)
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let head = components::disclosure(open, wb.form_advanced, inside, metrics)
            .relative()
            .px(metrics.space(spacing::HAIRLINE))
            .border_color(theme::clear())
            .when(set > 0, |head| {
                head.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(move || format!("{prefix}.editor.advanced.count"))
                        .child(SharedString::from(copy::fill(
                            wb.form_advanced_set,
                            &[("count", &set.to_string())],
                        ))),
                )
            })
            .id(SharedString::from(format!("{prefix}.editor.advanced")))
            .debug_selector(move || format!("{prefix}.editor.advanced"))
            .track_focus(&controls.advanced)
            .on_mouse_down(gpui::MouseButton::Left, self.hold_host_control("advanced"))
            .when(controls.advanced.is_focused(window), |head| {
                head.border_color(theme::swatch(palette::ACCENT))
            })
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                // The dialog's own key handler answers Enter and Space.
                if !event.is_keyboard() {
                    window.focus(&this.host_editor_controls.advanced);
                    this.toggle_host_advanced(cx);
                }
            }))
            .child(self.host_control_anchor("advanced", &controls.advanced));
        self.host_basic_fields()
            .relative()
            .pt(metrics.space(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(components::dialog_line()))
            .child(self.host_reveal(&controls.reveal_advanced))
            .child(head)
            .when(open, |part| {
                part.child(self.editor_tab_bar(prefix, pages, active, on_select, window, cx))
                    .child(page)
            })
    }

    fn editor_tab_bar<T: Copy + Eq + 'static>(
        &self,
        prefix: &'static str,
        tabs: Vec<(T, &'static str, &'static str, usize)>,
        active: T,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let focus = &self.host_editor_controls.tabs;
        let keyed = focus.is_focused(window);
        // The tabs share the line evenly and wrap in a narrow dialog.
        let mut bar = components::segmented_lines(metrics)
            .relative()
            .track_focus(focus)
            .on_mouse_down(gpui::MouseButton::Left, self.hold_host_control("tabs"))
            .debug_selector(move || format!("{prefix}.editor.tabs"))
            .child(self.host_control_anchor("tabs", focus));

        for (tab, selector, label, count) in tabs {
            let selected = tab == active;
            bar = bar.child(
                components::page_tab(label, selected, metrics)
                    .flex_grow()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .when(selected && keyed, |item| {
                        item.border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.host_editor_controls.tabs);
                        on_select(this, tab, cx);
                    }))
                    .when(count > 0, |item| {
                        item.child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::ACCENT))
                                .debug_selector(move || format!("{selector}.count"))
                                .child(SharedString::from(count.to_string())),
                        )
                    }),
            );
        }
        bar
    }

    fn protocol_chooser(
        &self,
        current: ProtocolKind,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let keyboard = &self.host_editor_controls;
        let focused = keyboard.protocols.is_focused(window);
        if !focused {
            keyboard.protocol_cursor.set(None);
        }
        let mut choices = components::segmented_lines(metrics)
            .w(metrics.scale(PROTOCOL_WIDTH))
            .track_focus(&keyboard.protocols)
            .debug_selector(|| "connection.protocol".to_owned());
        for (idx, protocol) in ProtocolKind::ALL.into_iter().enumerate() {
            let selected = current == protocol;
            let pointed = keyboard
                .protocol_cursor
                .get()
                .map_or(selected, |at| at == idx);
            choices = choices.child(
                components::segment(protocol.label(), selected, metrics)
                    .px(metrics.space(spacing::HAIRLINE))
                    .flex_1()
                    .justify_center()
                    .when(focused && pointed, |item| {
                        item.border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(SharedString::from(format!(
                        "connection.protocol.{}",
                        protocol.wire_name()
                    )))
                    .debug_selector(move || format!("connection.protocol.{}", protocol.wire_name()))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.choose_host_protocol(protocol, cx)),
                    ),
            );
        }
        choices
    }

    pub(super) fn host_form_dialog(
        &self,
        window: &Window,
        protocol: ProtocolKind,
        editing: bool,
        body: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let ssh = protocol == ProtocolKind::Ssh;
        let strings = self.strings();
        let title = match (ssh, editing) {
            (true, true) => strings.host_editor_edit,
            (true, false) => strings.host_editor_new,
            (false, true) => strings.connection_editor_edit,
            (false, false) => strings.connection_editor_new,
        };
        let title = if editing {
            format!("{title} · {}", protocol.label())
        } else {
            title.to_owned()
        };
        let (header, subtitle) = self.modal_header_with_trailing(
            title,
            None,
            (!editing).then(|| {
                self.protocol_chooser(protocol, window, cx)
                    .into_any_element()
            }),
            if ssh {
                "hosts.editor.close"
            } else {
                "connection.editor.close"
            },
            cx,
            move |this, cx| {
                if !this.host_confirm_discard {
                    this.host_editor_action(ssh, 1, cx);
                }
            },
        );
        let footer = self.host_form_footer(ssh, window, cx);
        self.modal_with(
            window,
            HOST_EDITOR_ID,
            HOST_DIALOG_WIDTH,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: Some(self.host_body_scroll.clone()),
                ..Default::default()
            },
        )
        .capture_key_down(cx.listener(Self::host_editor_key))
    }

    fn host_form_footer(&self, ssh: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let prefix = if ssh { "hosts" } else { "connection" };
        let keyboard = &self.host_editor_controls;
        let footer = components::modal_footer(metrics)
            .debug_selector(move || format!("{prefix}.editor.footer"))
            .track_focus(&keyboard.actions);
        if self.host_confirm_discard {
            return footer.child(self.host_discard_prompt(ssh, cx));
        }
        keyboard.discard.set(false);
        let keyed = keyboard.actions.is_focused(window);
        if !keyed {
            keyboard.action_cursor.set(None);
        }
        let pointed = keyboard
            .action_cursor
            .get()
            .unwrap_or(controls::SAVE_ACTION);
        let ring = |button: Stateful<Div>, index: usize| {
            button.when(keyed && index == pointed, |item| {
                item.border_color(theme::swatch(palette::ACCENT))
            })
        };
        let shortcut = if cfg!(target_os = "macos") {
            "⌘↵"
        } else {
            "Ctrl+Enter"
        };
        let cancel = self
            .dialog_button(
                SharedString::from(format!("{prefix}.cancel")),
                strings.host_cancel,
                Variant::Soft,
                cx,
                move |this, cx| this.host_editor_action(ssh, 1, cx),
            )
            .h(metrics.control_height());
        let save = self
            .dialog_button(
                SharedString::from(format!("{prefix}.save")),
                strings.host_save,
                Variant::Soft,
                cx,
                move |this, cx| this.host_editor_action(ssh, controls::SAVE_ACTION, cx),
            )
            .tooltip(components::tooltip(if ssh {
                format!("{} (Enter)", strings.host_save)
            } else {
                format!(
                    "{} (Enter) · {}",
                    strings.host_save, strings.connection_not_started_note
                )
            }));
        let connect = self
            .icon_text_button(
                SharedString::from(format!("{prefix}.save_connect")),
                Icon::Plug,
                strings.host_save_connect,
                Variant::Primary,
                cx,
                move |this, cx| this.host_editor_action(ssh, 3, cx),
            )
            .h(metrics.control_height())
            .tooltip(components::tooltip(format!(
                "{} ({shortcut})",
                strings.host_save_connect
            )));
        footer
            .children(self.host_feedback(ssh, prefix, cx))
            .child(ring(self.host_test_footer_button(prefix, ssh, cx), 0).ml(
                -components::button_inset(components::ButtonSize::Regular, metrics),
            ))
            .child(div().flex_1().min_w_0())
            .child(ring(cancel, 1))
            .child(ring(save, controls::SAVE_ACTION))
            .child(ring(components::dialog_action(connect, metrics), 3))
    }

    /// A long diagnostic or unreadable file path can scroll without pushing the
    /// recovery actions or the form out of a short window.
    fn host_feedback(
        &self,
        ssh: bool,
        prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let metrics = self.metrics();
        let guard = self.data_guard_banner(
            if ssh {
                "hosts.guard.form"
            } else {
                "connection.guard.form"
            },
            cx,
        );
        let refusal = self
            .hosts
            .message()
            .filter(|message| message.failed())
            .map(|message| {
                components::banner(Tone::Danger, metrics)
                    .debug_selector(move || format!("{prefix}.message"))
                    .w_full()
                    .min_w_0()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .whitespace_normal()
                    .child(SharedString::from(message.text().to_owned()))
            });
        let test = self.host_test_result_card(prefix, cx);
        let scroll = &self.host_editor_controls.diagnostics;
        if guard.is_none() && refusal.is_none() && test.is_none() {
            scroll.set_offset(gpui::Point::default());
            return None;
        }
        Some(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .id("host.editor.feedback")
                        .debug_selector(|| "host.editor.feedback".to_owned())
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .w_full()
                        .min_w_0()
                        .max_h(
                            metrics
                                .scale(DIAGNOSTICS_MAX_HEIGHT)
                                .min(self.viewport_height / 4.),
                        )
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .children(guard)
                        .children(refusal)
                        .children(test),
                )
                .child(crate::app::scrollbar::bar(
                    "host.editor.feedback.scrollbar",
                    scroll.clone(),
                )),
        )
    }

    fn host_discard_prompt(&self, ssh: bool, cx: &mut Context<Self>) -> Div {
        let ux = copy::ux();
        let metrics = self.metrics();
        let prefix = if ssh { "hosts" } else { "connection" };
        let discard = self.host_editor_controls.discard.get();
        components::banner(Tone::Warning, metrics)
            .w_full()
            .flex_row()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(move || format!("{prefix}.discard.confirm"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(ux.host_discard_prompt),
            )
            .child(
                components::dialog_button(ux.host_discard_keep, Variant::Soft, metrics)
                    .id(SharedString::from(format!("{prefix}.discard.keep")))
                    .debug_selector(move || format!("{prefix}.discard.keep"))
                    .when(!discard, |b| b.border_color(theme::swatch(palette::ACCENT)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.host_confirm_discard = false;
                        cx.notify();
                    })),
            )
            .child(
                components::dialog_button(ux.host_discard_confirm, Variant::Destructive, metrics)
                    .id(SharedString::from(format!("{prefix}.discard.ok")))
                    .debug_selector(move || format!("{prefix}.discard.ok"))
                    .when(discard, |b| b.border_color(theme::swatch(palette::DANGER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if ssh {
                            this.close_host_editor(cx);
                        } else {
                            this.close_connection_editor(cx);
                        }
                    })),
            )
    }
}
