//! Authentication methods and session-only credentials.

use super::*;

impl ShelluneView {
    pub(super) fn remote_form(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let Some(panel) = self.remote.as_ref() else {
            return div();
        };
        let method = panel.method();
        let busy = panel.status().is_busy();
        let hop_label = panel.hop_label().map(str::to_owned);

        let mut form = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG - 2.0))
            .debug_selector(|| "remote.form".to_owned());

        if let Some(hop_label) = hop_label {
            form = form.child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "remote.hop".to_owned())
                    .child(SharedString::from(hop_label)),
            );
        }

        let mut methods = components::segmented(metrics)
            .flex_col()
            .flex_nowrap()
            .w_full()
            .debug_selector(|| "remote.methods".to_owned());
        for choices in MethodChoice::ALL.chunks(3) {
            let mut row = div().flex().w_full().gap(metrics.space(spacing::HALF));
            for &choice in choices {
                let selector = choice.debug_selector();
                let option = components::segment(choice.label(strings), choice == method, metrics)
                    .flex_1()
                    .min_w_0()
                    .px(metrics.space(spacing::NARROW))
                    .justify_center()
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .tooltip(components::tooltip(choice.hint(strings)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(panel) = this.remote.as_mut() {
                            panel.select_method(choice);
                        }
                        let field = if choice.takes_password() {
                            Some(&this.remote_fields.password)
                        } else if choice.needs_key_path() {
                            Some(&this.remote_fields.key_path)
                        } else {
                            None
                        };
                        if let Some(field) = field {
                            this.field_focus_pending = Some(field.read(cx).focus_handle().clone());
                        }
                        cx.notify();
                    }));
                row = row.child(components::tab_button(option));
            }
            methods = methods.child(row);
        }
        form = form.child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::NARROW))
                .child(components::section_label(strings.host_auth_title, metrics))
                .child(methods)
                .child(caption_line(method.hint(strings).to_owned(), metrics)),
        );
        if method == MethodChoice::ManagedKey {
            let security = crate::app::copy::security_for(self.workspace.locale());
            let line = if self.vault_locked() {
                if panel.host().managed_key_id().is_some() {
                    security.host_vault_locked_bound_key.to_owned()
                } else {
                    security.host_vault_locked_key.to_owned()
                }
            } else {
                let named = panel
                    .host()
                    .managed_key_id()
                    .and_then(|key| self.security.content().and_then(|vault| vault.key(key)))
                    .map(|entry| {
                        format!("{} · {}", entry.meta().name(), entry.meta().fingerprint())
                    });
                match named {
                    Some(named) => copy::fill(security.managed_chosen, &[("name", &named)]),
                    None => security.method_none.to_owned(),
                }
            };
            form = form.child(
                caption_line(line, metrics).debug_selector(|| "remote.managed.key".to_owned()),
            );
        }

        if method.takes_password() {
            form = form.child(self.remote_field(
                SharedString::from("remote.password"),
                if method == MethodChoice::Auto {
                    copy::ux().host_password_optional
                } else {
                    strings.auth_password
                },
                self.remote_fields.password.clone(),
            ));
        }
        if method.needs_key_path() {
            form = form.child(self.remote_field(
                SharedString::from("remote.key"),
                strings.auth_key,
                self.remote_fields.key_path.clone(),
            ));
        }
        if method.needs_passphrase() {
            form = form.child(self.remote_field(
                SharedString::from("remote.passphrase"),
                strings.host_secret_passphrase,
                self.remote_fields.passphrase.clone(),
            ));
        }
        if matches!(
            method,
            remote::MethodChoice::Agent | remote::MethodChoice::Auto
        ) {
            form = form.child(
                caption_line(
                    format!(
                        "{}: {}",
                        strings.auth_agent,
                        remote::default_agent().label()
                    ),
                    metrics,
                )
                .debug_selector(|| "remote.agent.hint".to_owned()),
            );
        }

        if let Some(reason) = panel.form_error() {
            form = form.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "remote.form.error".to_owned())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(reason.to_owned())),
            );
        }

        // The X11 mode is part of this attempt, so it is chosen here as well as in the
        // host dialog: a saved default decides what the form starts with, not what this
        // connection has to use (R11).
        let show_more = self.remote_more || panel.x11() != X11Forwarding::Off;
        if !busy && !show_more {
            let label =
                copy::workbench_ux::workbench_ux_for(self.workspace.locale()).remote_x11_toggle;
            form = form.child(
                div().flex().child(components::tab_button(
                    components::icon_label_button(
                        Icon::ChevronRight,
                        label,
                        Variant::Ghost,
                        metrics,
                    )
                    .h(metrics.compact_control_height())
                    .text_size(metrics.caption_size())
                    .px(metrics.space(spacing::HAIRLINE))
                    .id("remote.more")
                    .debug_selector(|| "remote.more".to_owned())
                    .tooltip(components::tooltip(strings.x11_note))
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.remote_more = !view.remote_more;
                        cx.notify();
                    })),
                )),
            );
        }
        if !busy && show_more {
            let chosen = panel.x11();
            let mut modes =
                components::segmented(metrics).debug_selector(|| "remote.x11.mode".to_owned());
            for (mode, label, selector) in [
                (X11Forwarding::Off, strings.x11_off_label, "remote.x11.off"),
                (
                    X11Forwarding::Restricted,
                    strings.x11_restricted_label,
                    "remote.x11.restricted",
                ),
                (
                    X11Forwarding::Trusted,
                    strings.x11_trusted_label,
                    "remote.x11.trusted",
                ),
            ] {
                modes = modes.child(components::tab_button(
                    components::segment(label, mode == chosen, metrics)
                        .id(selector)
                        .debug_selector(move || selector.to_owned())
                        .on_click(cx.listener(move |view, _event, _window, cx| {
                            if let Some(panel) = view.remote.as_mut() {
                                panel.set_x11(mode);
                            }
                            cx.notify();
                        })),
                ));
            }
            // Keep all authentication attempts visible. Explain the modes in a
            // tooltip and show the warning alongside the affected choice.
            let heading = div()
                .id("remote.x11.label")
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .tooltip(components::tooltip(strings.x11_note))
                .debug_selector(|| "remote.x11.label".to_owned())
                .child(strings.x11_connect_label);
            let mut row = div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::TIGHT));
            if chosen == X11Forwarding::Off {
                row = row.child(components::tab_button(
                    components::icon_only_button(Icon::ChevronUp, metrics)
                        .id("remote.more")
                        .debug_selector(|| "remote.more".to_owned())
                        .tooltip(components::tooltip(copy::ux().tool_close))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.remote_more = false;
                            cx.notify();
                        })),
                ));
            }
            form = form.child(row.child(heading).child(modes));
            if chosen.needs_risk_confirmation() {
                form = form.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .debug_selector(|| "remote.x11.warning".to_owned())
                        .child(strings.x11_trusted_body),
                );
            }
        }

        form
    }

    pub(in crate::app::view) fn remote_field(
        &self,
        selector: SharedString,
        label: &'static str,
        field: Entity<TextField>,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE + 2.0))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(label),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || selector.to_string())
                    .child(field),
            )
    }
}
