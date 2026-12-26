//! Fixed navigation and actions shared by all five host forms.

use super::*;

const HOST_DIALOG_WIDTH: f32 = 640.;
const PROTOCOL_WIDTH: f32 = 320.;
const DIAGNOSTICS_MAX_HEIGHT: f32 = 160.;

impl ShelluneView {
    pub(super) fn host_basic_fields(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(self.metrics().space(spacing::SNUG))
    }

    fn host_heading(&self, icon: Icon, label: &'static str) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .items_center()
            .w_full()
            .gap(metrics.space(spacing::TIGHT))
            .child(icons::icon(
                icon,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_SECONDARY),
            ))
            .child(components::form_section(label, metrics))
            .child(components::form_rule().flex_1())
    }

    pub(super) fn host_section(&self, icon: Icon, label: &'static str) -> Div {
        self.host_basic_fields()
            .child(self.host_heading(icon, label))
    }

    /// Short choices share the heading line, leaving room for the full risk note.
    pub(super) fn host_switch_section(&self, icon: Icon, label: &'static str, row: Div) -> Div {
        self.host_basic_fields()
            .gap(self.metrics().space(spacing::NARROW))
            .child(self.host_heading(icon, label).child(row))
    }

    pub(super) fn host_auth_summary(
        &self,
        draft: &HostDraft,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let method = MethodChoice::from_kind(draft.auth());
        let label = method.label(strings);
        div()
            .id("hosts.auth.summary")
            .debug_selector(|| "hosts.auth.summary".to_owned())
            .flex()
            .items_center()
            .min_h(metrics.compact_control_height())
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .cursor_pointer()
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .tooltip(components::tooltip(self.host_auth_hint(draft, method)))
            .hover(|s| s.text_color(theme::swatch(palette::ACCENT)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.choose_host_section(HostEditorTab::AuthSecurity, cx);
                window.focus(&this.host_editor_controls.methods);
            }))
            .child(icons::icon(
                Icon::Key,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(strings.host_auth_title)
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(label),
            )
            .child(icons::icon(
                Icon::ChevronRight,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
    }

    pub(super) fn editor_tab_bar<T: Copy + Eq + 'static>(
        &self,
        bar_selector: &'static str,
        tabs: Vec<(T, &'static str, &'static str, usize)>,
        active: T,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let focus = &self.host_editor_controls.tabs;
        let keyed = focus.is_focused(window);
        let mut bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::LOOSE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .track_focus(focus)
            .debug_selector(move || bar_selector.to_owned());

        for (tab, selector, label, count) in tabs {
            let selected = tab == active;
            bar = bar.child(
                div()
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(metrics.control_height())
                    .gap(metrics.space(spacing::HAIRLINE))
                    .px(metrics.space(spacing::NARROW))
                    .text_size(metrics.label_size())
                    .cursor_pointer()
                    .text_color(theme::swatch(if selected {
                        palette::ACCENT
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .when(selected, |item| {
                        item.font_weight(FontWeight::SEMIBOLD)
                            .when(keyed, |item| item.bg(theme::swatch(palette::ACCENT_TINT)))
                            .child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .right_0()
                                    .h(px(components::HAIRLINE_WIDTH * 2.))
                                    .bg(theme::swatch(palette::ACCENT)),
                            )
                    })
                    .when(!selected, |item| {
                        item.hover(|s| {
                            s.text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .bg(theme::swatch(palette::SURFACE_HOVER))
                        })
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.host_editor_controls.tabs);
                        on_select(this, tab, cx);
                    }))
                    .child(label)
                    .when(count > 0, |item| {
                        item.child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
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
        let mut choices = components::segmented(metrics)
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
        tabs: Div,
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
            Some(if ssh { Icon::Server } else { Icon::Plug }),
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
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .child(header)
            .child(tabs);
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
            .text_button(
                SharedString::from(format!("{prefix}.cancel")),
                strings.host_cancel,
                Variant::Ghost,
                cx,
                move |this, cx| this.host_editor_action(ssh, 1, cx),
            )
            .h(metrics.control_height());
        let save = self
            .text_button(
                SharedString::from(format!("{prefix}.save")),
                strings.host_save,
                Variant::Secondary,
                cx,
                move |this, cx| this.host_editor_action(ssh, controls::SAVE_ACTION, cx),
            )
            .h(metrics.control_height())
            .tooltip(components::tooltip(format!(
                "{} (Enter)",
                strings.host_save
            )));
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
            .child(ring(self.host_test_footer_button(prefix, ssh, cx), 0))
            .child(div().flex_1().min_w_0())
            .child(ring(cancel, 1))
            .child(ring(save, controls::SAVE_ACTION))
            .child(ring(connect, 3))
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
                components::compact_button(ux.host_discard_keep, Variant::Secondary, metrics)
                    .id(SharedString::from(format!("{prefix}.discard.keep")))
                    .debug_selector(move || format!("{prefix}.discard.keep"))
                    .when(!discard, |b| b.border_color(theme::swatch(palette::ACCENT)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.host_confirm_discard = false;
                        cx.notify();
                    })),
            )
            .child(
                components::compact_button(ux.host_discard_confirm, Variant::Danger, metrics)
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
