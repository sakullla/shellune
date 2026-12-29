use super::*;

impl ShelluneView {
    /// Brings the row of the field the keyboard has just moved to into view.
    fn follow_forward_field(
        &self,
        cx: &App,
    ) -> impl Fn(Vec<gpui::Bounds<gpui::Pixels>>, &mut Window, &mut App) + 'static {
        let handle = |field: &Entity<TextField>| field.read(cx).focus_handle().clone();
        // In a low drawer the heading is the first of the rows.
        let first = usize::from(self.forward_rules.form_short.get());
        let fields = [
            (1, handle(&self.forward_label)),
            (2, handle(&self.forward_listen_host)),
            (2, handle(&self.forward_listen_port)),
            (2, handle(&self.forward_target_host)),
            (2, handle(&self.forward_target_port)),
        ];
        let scroll = self.forward_rules.form_scroll.clone();
        let last = self.forward_rules.form_row.clone();
        move |_, window, _| {
            let row = fields
                .iter()
                .find(|(_, field)| field.is_focused(window))
                .map(|(row, _)| *row + first);
            if last.replace(row) != row
                && let Some(row) = row
            {
                scroll.scroll_to_item(row);
                window.on_next_frame(|window, _| window.refresh());
            }
        }
    }

    pub(super) fn forward_form(&self, editor: &ForwardEditor, cx: &mut Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        if self.forward_host_picker.is_some() {
            return components::inline_form(Tone::Accent, metrics)
                .debug_selector(|| "forwards.form".to_owned())
                .child(components::form_heading(ux.fwd_through, metrics))
                .child(self.forward_host_control(editor, cx));
        }
        let kinds = [
            ForwardKind::Local,
            ForwardKind::Remote,
            ForwardKind::Dynamic,
        ];
        let kind_control = self.segments(
            "forwards.kind",
            kinds
                .iter()
                .map(|kind| (kind_label(*kind, strings).to_owned(), *kind == editor.kind))
                .collect(),
            cx,
            move |view, index, cx| {
                if let Some(editor) = view.forwards.editor_mut() {
                    editor.kind = kinds[index];
                    editor.error = None;
                }
                view.mark_forward_issue(None, cx);
                cx.notify();
            },
        );
        // A searchable list instead of one segment per host: a book of any size fits
        // the form (ADR-7).
        let host_control = self.forward_host_control(editor, cx);
        let hint = match editor.kind {
            ForwardKind::Local => ux.fwd_kind_local_hint,
            ForwardKind::Remote => ux.fwd_kind_remote_hint,
            ForwardKind::Dynamic => ux.fwd_kind_dynamic_hint,
        };
        let (listen_label, target_label) = match editor.kind {
            ForwardKind::Remote => (ux.fwd_listen_remote, ux.fwd_target_local),
            _ => (ux.fwd_listen_local, ux.fwd_target_remote),
        };
        // The rows give way to the answers under them: in a low drawer they scroll with
        // the heading, without the sentence about the type, and the answers stay in view.
        let short = self.forward_rules.form_short.get();
        let (gap, inset) = if short {
            (
                metrics.space(spacing::NARROW),
                metrics.space(spacing::TIGHT),
            )
        } else {
            (
                metrics.roomy(spacing::TIGHT, spacing::BASE),
                metrics.roomy(spacing::SNUG, spacing::BASE),
            )
        };
        let label_gap = if short {
            metrics.space(spacing::HALF)
        } else {
            metrics.roomy(spacing::NARROW, spacing::TIGHT)
        };
        let field_label = |text: &'static str| components::form_label(text, metrics);
        let pair = |label: &'static str,
                    address: gpui::Entity<crate::app::text_field::TextField>,
                    port: gpui::Entity<crate::app::text_field::TextField>,
                    selector: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(label_gap)
                .debug_selector(move || selector.to_owned())
                .child(field_label(label))
                .child(
                    div()
                        .flex()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || format!("{selector}.address"))
                                .child(address),
                        )
                        .child(
                            div()
                                .w(metrics.scale(FORWARD_PORT_WIDTH))
                                .debug_selector(move || format!("{selector}.port"))
                                .flex_none()
                                .child(port),
                        ),
                )
        };

        let heading = components::form_heading(
            if editor.id.is_some() {
                ux.fwd_edit
            } else {
                ux.fwd_new
            },
            metrics,
        )
        .flex_none()
        .when(short, |heading| heading.min_h(px(0.0)));
        let (above, scrolled) = if short {
            (None, Some(heading))
        } else {
            (Some(heading), None)
        };
        let scroll = self.forward_rules.form_scroll.clone();
        let mut rows = div()
            .id("forwards.form.rows")
            .debug_selector(|| "forwards.form.rows".to_owned())
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h_0()
            .gap(gap)
            .px(inset)
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(scrolled)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(label_gap)
                    .child(field_label(ux.fwd_type))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(kind_control)
                            .child({
                                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(
                                    self.workspace.locale(),
                                );
                                components::checkbox(
                                    "forwards.auto_start",
                                    ops.forward_auto_start_label,
                                    editor.auto_start,
                                    metrics,
                                )
                                .debug_selector(|| "forwards.auto_start".to_owned())
                                .tooltip(components::tooltip(ops.forward_auto_start_hint))
                                .on_click(cx.listener(
                                    |view, _event, _window, cx| {
                                        if let Some(editor) = view.forwards.editor_mut() {
                                            editor.auto_start = !editor.auto_start;
                                        }
                                        cx.notify();
                                    },
                                ))
                            }),
                    )
                    .when(!short, |kind| {
                        kind.child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(hint),
                        )
                    }),
            )
            .child(
                components::form_row(metrics)
                    .flex_none()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(metrics.scale(FORWARD_ROW_WORDS_MIN))
                            .gap(label_gap)
                            .child(field_label(ux.fwd_through))
                            .child(host_control),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(metrics.scale(FORWARD_ROW_WORDS_MIN))
                            .gap(label_gap)
                            .debug_selector(|| "forwards.label".to_owned())
                            .child(field_label(ux.fwd_label))
                            .child(self.forward_label.clone()),
                    ),
            );
        let listen_field = pair(
            listen_label,
            self.forward_listen_host.clone(),
            self.forward_listen_port.clone(),
            "forwards.listen",
        )
        .flex_1()
        .min_w(metrics.scale(FORWARD_ROW_WORDS_MIN));
        if editor.kind != ForwardKind::Dynamic {
            let target_field = pair(
                target_label,
                self.forward_target_host.clone(),
                self.forward_target_port.clone(),
                "forwards.target",
            )
            .flex_1()
            .min_w(metrics.scale(FORWARD_ROW_WORDS_MIN));
            rows = rows.child(
                components::form_row(metrics)
                    .flex_none()
                    .child(listen_field)
                    .child(target_field),
            );
        } else {
            rows = rows.child(div().flex().flex_none().child(listen_field));
        }
        let error = editor.error.as_ref().map(|error| {
            components::banner(Tone::Danger, metrics)
                .flex_none()
                .debug_selector(|| "forwards.error".to_owned())
                .when(short, |banner| banner.py(metrics.space(spacing::NARROW)))
                .text_size(metrics.label_size())
                .text_color(Tone::Danger.text())
                .child(SharedString::from(error.clone()))
        });
        // In a low drawer what is wrong stays over the answers, whatever row is in view.
        let (pinned, error) = if short { (error, None) } else { (None, error) };
        if let Some(error) = error {
            rows = rows.child(error);
        } else if pinned.is_none() {
            rows = rows.child(self.forward_preview(editor, cx));
        }
        components::inline_form(Tone::Accent, metrics)
            .flex_shrink()
            .min_h_0()
            .gap(gap)
            .p(inset)
            .debug_selector(|| "forwards.form".to_owned())
            .children(above)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_shrink()
                    .min_h_0()
                    // As wide as the form with its padding, so the scrollbar stands beside
                    // the rows and a field's glow is not cut.
                    .mx(-inset)
                    .on_children_prepainted(self.follow_forward_field(cx))
                    .child(rows)
                    .child(crate::app::scrollbar::bar(
                        "forwards.form.scrollbar",
                        scroll,
                    )),
            )
            .children(pinned)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .flex_wrap()
                    .gap(metrics.roomy(spacing::TIGHT, spacing::SNUG))
                    .child(
                        self.text_button(
                            SharedString::from("forwards.form.close"),
                            ux.fwd_cancel,
                            Variant::Ghost,
                            cx,
                            |view, cx| {
                                view.forwards.close_editor();
                                cx.notify();
                            },
                        )
                        .h(metrics.control_height()),
                    )
                    .child(
                        self.text_button(
                            SharedString::from("forwards.save"),
                            strings.forward_save,
                            Variant::Ghost,
                            cx,
                            |view, cx| view.save_forward(cx),
                        )
                        .h(metrics.control_height()),
                    )
                    .child(
                        self.icon_text_button(
                            SharedString::from("forwards.save_start"),
                            Icon::Play,
                            ux.fwd_save_and_start,
                            Variant::Primary,
                            cx,
                            |view, cx| view.save_and_start_forward(cx),
                        )
                        .h(metrics.control_height()),
                    ),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app::view) enum Issue {
    Host,
    ListenAddress,
    ListenPort,
    TargetAddress,
    TargetPort,
}

impl Issue {
    pub(in crate::app::view) fn message(self, locale: copy::Locale) -> &'static str {
        match (locale == copy::Locale::Chinese, self) {
            (true, Self::Host) => "请选择用于转发的 SSH 主机。",
            (true, Self::ListenAddress) => "监听地址不能包含空格。留空将使用 127.0.0.1。",
            (true, Self::ListenPort) => "请输入 1 到 65535 之间的监听端口。",
            (true, Self::TargetAddress) => "请输入目标主机名或 IP 地址，不能包含空格。",
            (true, Self::TargetPort) => "请输入 1 到 65535 之间的目标端口。",
            (false, Self::Host) => "Choose an SSH host for this tunnel.",
            (false, Self::ListenAddress) => {
                "Remove spaces from the listening address, or leave it blank to use 127.0.0.1."
            }
            (false, Self::ListenPort) => "Enter a listening port from 1 to 65535.",
            (false, Self::TargetAddress) => {
                "Enter a destination hostname or IP address without spaces."
            }
            (false, Self::TargetPort) => "Enter a destination port from 1 to 65535.",
        }
    }
}

pub(in crate::app::view) struct Route {
    host: HostId,
    listen: shellune_core::Endpoint,
    target: Option<shellune_core::Endpoint>,
}

impl ShelluneView {
    pub(in crate::app::view) fn forward_route(
        &self,
        editor: &ForwardEditor,
        cx: &App,
    ) -> Result<Route, Issue> {
        let host = editor
            .host
            .filter(|id| self.book.host(*id).is_some())
            .ok_or(Issue::Host)?;
        let endpoint = |address: &Entity<TextField>, port: &Entity<TextField>, listen| {
            let address = address.read(cx).text().trim();
            crate::app::forwarding::endpoint(address, port.read(cx).text(), listen).map_err(|_| {
                if address.chars().any(char::is_whitespace) || (!listen && address.is_empty()) {
                    if listen {
                        Issue::ListenAddress
                    } else {
                        Issue::TargetAddress
                    }
                } else if listen {
                    Issue::ListenPort
                } else {
                    Issue::TargetPort
                }
            })
        };
        let listen = endpoint(&self.forward_listen_host, &self.forward_listen_port, true)?;
        let target = (editor.kind != ForwardKind::Dynamic)
            .then(|| endpoint(&self.forward_target_host, &self.forward_target_port, false))
            .transpose()?;
        Ok(Route {
            host,
            listen,
            target,
        })
    }

    pub(in crate::app::view) fn mark_forward_issue(
        &self,
        issue: Option<Issue>,
        cx: &mut Context<Self>,
    ) {
        for (control, field) in [
            (Issue::ListenAddress, &self.forward_listen_host),
            (Issue::ListenPort, &self.forward_listen_port),
            (Issue::TargetAddress, &self.forward_target_host),
            (Issue::TargetPort, &self.forward_target_port),
        ] {
            field.update(cx, |field, cx| {
                field.set_invalid(issue == Some(control), cx)
            });
        }
        // The row to put right comes into view. The addresses are the fourth row under the
        // heading of a low drawer; elsewhere that is the message right under them.
        if let Some(issue) = issue {
            let row = match issue {
                Issue::Host => 1 + usize::from(self.forward_rules.form_short.get()),
                _ => 3,
            };
            self.forward_rules.form_scroll.scroll_to_item(row);
        }
    }

    fn forward_preview(&self, editor: &ForwardEditor, cx: &Context<Self>) -> gpui::Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let zh = locale == copy::Locale::Chinese;
        let ux = copy::ux_for(locale);
        let route = self.forward_route(editor, cx);
        let changed = route.as_ref().is_ok_and(|route| {
            editor
                .id
                .and_then(|id| self.forwards.book().rule(id))
                .is_some_and(|old| {
                    (old.listen() != &route.listen
                        || old.target() != route.target.as_ref()
                        || old.host() != route.host
                        || old.kind() != editor.kind)
                        && self
                            .forwards
                            .active_ids_for_host(old.host())
                            .contains(&old.id())
                })
        });
        let exposed = route
            .as_ref()
            .is_ok_and(|r| editor.kind != ForwardKind::Remote && !r.listen.is_loopback());
        let (tone, text) = match route {
            Ok(route) => {
                let host_name = self
                    .book
                    .host(route.host)
                    .map(|h| self.saved_ssh_name(h))
                    .unwrap_or_default();
                let listen = route.listen.to_string();
                let target = route.target.map(|t| t.to_string()).unwrap_or_default();
                let text = copy::fill(
                    match editor.kind {
                        ForwardKind::Local => ux.fwd_preview_local,
                        ForwardKind::Remote => ux.fwd_preview_remote,
                        ForwardKind::Dynamic => ux.fwd_preview_dynamic,
                    },
                    &[
                        ("listen", &listen),
                        ("target", &target),
                        ("host", &host_name),
                    ],
                );
                (
                    if changed || exposed {
                        Tone::Warning
                    } else {
                        Tone::Accent
                    },
                    text,
                )
            }
            Err(issue) => (Tone::Neutral, issue.message(locale).to_owned()),
        };
        let note = |value: &'static str, key: &'static str| {
            div()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(Tone::Warning.text())
                .debug_selector(move || key.to_owned())
                .child(value)
        };
        div().flex().flex_col().flex_none().w_full().min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .p(metrics.space(spacing::TIGHT)).rounded(metrics.radius_medium())
            .bg(tone.chip_background())
            .debug_selector(||"forwards.preview".to_owned())
            .child(div().text_size(metrics.label_size()).whitespace_normal()
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(SharedString::from(text)))
            .when(changed, |el| el.child(note(if zh {
                "保存新路径会停止当前隧道。选择“保存并启动”可按新设置重新连接。"
            } else {
                "Saving this route stops the running tunnel. Save and start reconnects it with the new settings."
            }, "forwards.preview.restarts")))
            .when(exposed, |el| el.child(note(if zh {
                "此地址可能允许其他设备访问监听端口。启动前需要确认。"
            } else {
                "Other devices may reach this listening port. You’ll be asked to confirm before starting."
            }, "forwards.preview.exposure")))
            .children(editor.host.and_then(|id| self.book.host(id))
                .map(|host| self.forward_route_detail(host, "forwards.preview.route")))
    }
}
