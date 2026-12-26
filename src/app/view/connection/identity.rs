//! Present the complete values the user needs to verify. The fingerprint,
//! public key and visual fingerprint always refer to the same host and hop.

use super::*;

pub(in super::super) fn endpoint(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

impl ShelluneView {
    pub(in super::super) fn trust_value(
        &self,
        label: &str,
        selector: &'static str,
        value: String,
    ) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let copy_label = copy::fill(wb.remote_copy, &[("label", label)]);
        let text = SharedString::from(value);
        let copy_value = text.clone();
        let action = components::tab_button(
            components::icon_only_button(Icon::Copy, metrics)
                .id(SharedString::from(format!("{selector}.copy")))
                .debug_selector(move || format!("{selector}.copy"))
                .tooltip(components::tooltip(copy_label))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_value.to_string()));
                    window.dispatch_action(Box::new(crate::app::actions::ShowCopied), cx);
                }),
        );
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(label.to_owned())),
                    )
                    .child(
                        components::copy_on_click(
                            div()
                                .w_full()
                                .min_w_0()
                                .font_family(terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .whitespace_normal()
                                .debug_selector(move || selector.to_owned()),
                            text.to_string(),
                        )
                        .child(text),
                    ),
            )
            .child(action)
    }

    pub(in super::super) fn trust_art(
        &self,
        label: &'static str,
        selector: &'static str,
        art: String,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(label)
            .child(
                div()
                    .p(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::CANVAS))
                    .font_family(terminal::monospace_family())
                    .line_height(gpui::relative(1.1))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .whitespace_nowrap()
                    .debug_selector(move || selector.to_owned())
                    .child(SharedString::from(art)),
            )
    }

    pub(super) fn remote_trust_prompt(&self, prompt: &shellune_ssh::HostKeyPrompt) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let strings = self.strings();
        let security = self.security_strings();
        let trust = self.effective_trust();
        let existing: Vec<_> = trust
            .entries_for(&prompt.host, prompt.port)
            .into_iter()
            .map(|entry| entry.algorithm())
            .collect();
        let additional = !existing.is_empty();
        let (title, body) = if additional {
            (
                security.trust_additional_title,
                copy::fill(
                    security.trust_additional_body,
                    &[("existing", &existing.join(", "))],
                ),
            )
        } else {
            (strings.trust_title, strings.trust_body.to_owned())
        };
        let server = endpoint(&prompt.host, prompt.port);
        let algorithm = prompt.algorithm();
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(move || {
                if additional {
                    "remote.trust.additional"
                } else {
                    "remote.trust"
                }
                .to_owned()
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .debug_selector(|| "remote.trust.title".to_owned())
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .debug_selector(|| "remote.trust.body".to_owned())
                            .child(SharedString::from(body)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(metrics.space(spacing::BASE))
                    .w_full()
                    .p(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::CHROME))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.space(spacing::SNUG))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(metrics.space(spacing::TIGHT))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .whitespace_normal()
                                            .debug_selector(|| "remote.trust.server".to_owned())
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(SharedString::from(server)),
                                    )
                                    .child(
                                        components::chip(
                                            SharedString::from(algorithm.to_owned()),
                                            Tone::Neutral,
                                            metrics,
                                        )
                                        .debug_selector(|| "remote.trust.algorithm".to_owned()),
                                    ),
                            )
                            .child(self.trust_value(
                                strings.trust_fingerprint,
                                "remote.trust.fingerprint",
                                prompt.fingerprint().to_owned(),
                            ))
                            .child(self.trust_value(
                                security.trust_public_key_label,
                                "remote.trust.public_key",
                                format!("{algorithm} {}", prompt.presented.public_key),
                            )),
                    )
                    .when_some(prompt.presented.randomart(), |row, art| {
                        row.child(self.trust_art(
                            wb.remote_key_visual,
                            "remote.trust.randomart",
                            art,
                        ))
                    }),
            )
    }

    pub(super) fn remote_failure(&self, failure: &RemoteFailure) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let reason = crate::app::workspace::sanitize_diagnostic(failure.reason());
        let next = copy::next_step_text(failure.next_step(), self.workspace.locale()).to_owned();
        if let Some(change) = failure.identity_change() {
            return self.changed_identity(change, reason);
        }
        let phase = failure.phase();
        components::banner(Tone::Danger, metrics)
            .gap(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::SNUG))
            .debug_selector(|| "remote.failure".to_owned())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Tone::Danger.text())
                    .when_some(phase, |title, phase| {
                        title.debug_selector(move || phase.debug_selector().to_owned())
                    })
                    .child(phase.map_or(strings.remote_failure_title, |phase| {
                        phase.title(self.workspace.locale())
                    })),
            )
            .when(!next.is_empty() && next != reason, |el| {
                el.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "remote.failure.next".to_owned())
                        .child(SharedString::from(next)),
                )
            })
            .child(
                components::copy_on_click(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .font_family(terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "remote.failure.reason".to_owned()),
                    reason.clone(),
                )
                .child(SharedString::from(reason)),
            )
    }

    fn changed_identity(&self, change: &remote::IdentityChange, reason: String) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let security = self.security_strings();
        let panel = self.remote.as_ref();
        let reviewing = panel.is_some_and(RemotePanel::reviewing_identity_change);
        let server = endpoint(&change.address, change.port);
        let algorithm = &change.algorithm;
        let title = if reviewing {
            copy::fill(
                wb.remote_replace_question,
                &[("server", &server), ("algorithm", algorithm)],
            )
        } else {
            wb.remote_host_changed.to_owned()
        };
        let help = if reviewing {
            wb.remote_replace_explain
        } else {
            wb.remote_verify_first
        };
        let trust = self.effective_trust();
        let stored = trust
            .entry_for(&change.address, change.port, algorithm)
            .filter(|entry| entry.fingerprint() == change.stored && !entry.public_key().is_empty())
            .map(|entry| format!("{algorithm} {}", entry.public_key()));
        let ux = copy::ux();
        let mut comparison = div()
            .flex()
            .w_full()
            .justify_center()
            .gap(metrics.space(spacing::LOOSE));
        for (label, selector, fingerprint) in [
            (
                security.trust_stored_randomart,
                "remote.identity.stored.randomart",
                &change.stored,
            ),
            (
                security.trust_presented_randomart,
                "remote.identity.presented.randomart",
                &change.presented,
            ),
        ] {
            if let Some(art) = shellune_ssh::ssh_randomart_from_fingerprint(algorithm, fingerprint)
            {
                comparison = comparison.child(self.trust_art(label, selector, art));
            }
        }
        let stored_label = format!(
            "{} · {}",
            security.trust_stored_randomart, security.trust_public_key_label
        );
        let presented_label = format!(
            "{} · {}",
            security.trust_presented_randomart, security.trust_public_key_label
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "remote.failure".to_owned())
            .child(
                components::banner(Tone::Danger, metrics)
                    .gap(metrics.space(spacing::HALF))
                    .py(metrics.space(spacing::SNUG))
                    .when(reviewing, |el| {
                        el.debug_selector(|| "remote.identity.review".to_owned())
                    })
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Tone::Danger.text())
                            .whitespace_normal()
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .whitespace_normal()
                            .debug_selector(|| "remote.failure.next".to_owned())
                            .child(help),
                    )
                    .when_some(panel.and_then(RemotePanel::form_error), |el, error| {
                        el.child(
                            div()
                                .text_color(Tone::Danger.text())
                                .debug_selector(|| "remote.identity.error".to_owned())
                                .child(SharedString::from(error.to_owned())),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::TIGHT))
                    .p(metrics.space(spacing::SNUG))
                    .rounded(metrics.radius_medium())
                    .bg(theme::swatch(palette::CHROME))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_normal()
                            .child(SharedString::from(format!("{server} · {algorithm}"))),
                    )
                    .child(self.trust_value(
                        ux.identity_stored,
                        "remote.identity.stored",
                        change.stored.clone(),
                    ))
                    .child(self.trust_value(
                        ux.identity_presented,
                        "remote.identity.presented",
                        change.presented.clone(),
                    ))
                    .child(comparison),
            )
            .when(!reviewing, |el| {
                el.when_some(stored, |col, value| {
                    col.child(self.trust_value(
                        &stored_label,
                        "remote.identity.stored.public_key",
                        value,
                    ))
                })
                .when(!change.public_key.is_empty(), |col| {
                    col.child(self.trust_value(
                        &presented_label,
                        "remote.identity.presented.public_key",
                        format!("{algorithm} {}", change.public_key),
                    ))
                })
                .child(
                    div().flex().child(components::tab_button(
                        components::icon_label_button(
                            Icon::Copy,
                            wb.remote_details,
                            Variant::Ghost,
                            metrics,
                        )
                        .id("remote.failure.reason")
                        .debug_selector(|| "remote.failure.reason".to_owned())
                        .tooltip(components::tooltip(reason.clone()))
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(reason.clone()));
                            window.dispatch_action(Box::new(crate::app::actions::ShowCopied), cx);
                        }),
                    )),
                )
            })
    }
}
