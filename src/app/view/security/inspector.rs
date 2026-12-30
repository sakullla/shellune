//! Stable header and actions while record facts and bindings scroll.
use super::*;
use gpui::FocusHandle;

/// The places of the card the keyboard is found by.
pub(super) struct DetailFocus {
    /// The whole card. It names a place in the focus tree and never holds the keyboard.
    pub(super) card: FocusHandle,
    /// The part of the card that scrolls, in the same way.
    scrolled: FocusHandle,
    /// The first button, which closes the card.
    close: FocusHandle,
    /// The way out of the question about one connection.
    keep: FocusHandle,
}

impl DetailFocus {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            card: cx.focus_handle(),
            scrolled: cx.focus_handle(),
            close: cx.focus_handle(),
            keep: cx.focus_handle(),
        }
    }
}

/// Names `element` as `handle` in the focus tree. `track_focus` would also give it the
/// keyboard when it is pressed.
fn named(element: Div, handle: &FocusHandle) -> Div {
    let handle = handle.clone();
    element.on_children_prepainted(move |_, window, cx| window.set_focus_handle(&handle, cx))
}

impl ShelluneView {
    /// Whether the card of the open record is on the page.
    pub(super) fn vault_detail_drawn(&self, cx: &App) -> bool {
        !self.vault_locked()
            && self
                .security
                .detail
                .is_some_and(|record| self.security_visible_records(cx).contains(&record))
    }

    /// Gives the keyboard to the card: to the question it asks, or to its first button.
    pub(super) fn focus_vault_detail(&self, window: &mut Window, cx: &mut Context<Self>) {
        let stops = &self.security.detail_focus;
        window.focus(if self.security.pending_unbind.is_some() {
            &stops.keep
        } else {
            &stops.close
        });
        cx.notify();
    }

    /// Scrolls the card so that the button the keyboard went to is in view.
    pub(super) fn reveal_vault_detail_focus(&self, window: &Window, cx: &App) {
        if !self
            .security
            .detail_focus
            .scrolled
            .contains_focused(window, cx)
        {
            return;
        }
        let Some(button) = window.focused_bounds(cx) else {
            return;
        };
        let scroll = &self.security.detail_scroll;
        let (clip, room) = (scroll.bounds(), self.metrics().space(spacing::TIGHT));
        let by = if button.top() < clip.top() + room {
            clip.top() + room - button.top()
        } else {
            (clip.bottom() - room - button.bottom()).min(px(0.0))
        };
        let offset = scroll.offset();
        scroll.set_offset(gpui::point(offset.x, (offset.y + by).min(px(0.0))));
    }

    pub(super) fn security_detail(
        &self,
        record: SecurityRecord,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let content = self.security.content.as_ref()?;
        let strings = self.security_strings();
        let metrics = self.metrics();
        let busy = self.security.busy() || self.security.dialog.is_some();
        let gap = metrics.space(spacing::SNUG);
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .gap(metrics.roomy(spacing::TIGHT, spacing::BASE))
            .px(metrics.space(spacing::BASE))
            .py(metrics.roomy(spacing::SNUG, spacing::BASE));
        let (name, subtitle, referencing, actions) = match record {
            SecurityRecord::Key(id) => {
                let meta = content.key(id)?.meta();
                let hosts = self.referencing_records(Some(id), None);
                let disabled = hosts.is_empty().then_some(strings.rotate_disabled_unused);
                let profile = keys_api::profile(meta.public_key());
                if let Some(bits) = profile
                    .as_ref()
                    .filter(|p| p.is_legacy())
                    .and_then(|p| p.rsa_bits)
                {
                    body = body.child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "security.detail.legacy".to_owned())
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(copy::fill(
                                strings.key_legacy_note,
                                &[
                                    ("bits", &bits.to_string()),
                                    ("recommended", &keys_api::RSA_RECOMMENDED_BITS.to_string()),
                                ],
                            )),
                    );
                }
                if let Some(comment) = meta.comment().filter(|s| !s.trim().is_empty()) {
                    body = body.child(self.security_fact(
                        strings.label_comment,
                        comment,
                        None,
                        None,
                        cx,
                    ));
                }
                body = body
                    .child(self.security_fact(
                        strings.label_algorithm,
                        meta.algorithm(),
                        None,
                        None,
                        cx,
                    ))
                    .child(self.security_fact(
                        strings.label_fingerprint,
                        meta.fingerprint(),
                        Some("security.detail.fingerprint"),
                        Some(("security.detail.copy.fingerprint", strings.copy_fingerprint)),
                        cx,
                    ))
                    .child(self.security_fact(
                        strings.label_public_key,
                        meta.public_key(),
                        Some("security.detail.public"),
                        Some(("security.detail.copy.public", strings.copy_public_key)),
                        cx,
                    ))
                    .debug_selector(|| "security.detail.key".to_owned());
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let actions = self.security_actions_row(
                    &[
                        (SecurityAction::EditKey(id), strings.edit, None),
                        (SecurityAction::RotateKey(id), strings.rotate, disabled),
                        (SecurityAction::ExportKey(id), strings.export_short, None),
                        (SecurityAction::DeleteKey(id), strings.delete, None),
                        (
                            SecurityAction::DeployKey(id),
                            minimal.deploy_key_action,
                            None,
                        ),
                    ],
                    busy,
                    cx,
                );
                let kind = profile
                    .map(|p| p.label)
                    .unwrap_or_else(|| strings.kind_key.to_owned());
                (meta.name(), kind, hosts, actions)
            }
            SecurityRecord::Credential(id) => {
                let entry = content.credential(id)?;
                let meta = entry.meta();
                if credential_is_weak(entry) {
                    body = body.child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "security.detail.weak".to_owned())
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.credential_weak_note),
                    );
                }
                if let Some(user) = meta.user().filter(|s| !s.trim().is_empty()) {
                    body = body.child(self.security_fact(
                        strings.label_user,
                        user,
                        Some("security.detail.user"),
                        Some(("security.detail.copy.user", strings.copy_username)),
                        cx,
                    ));
                }
                body = body
                    .child(self.password_fact(id, entry.secret(), cx))
                    .debug_selector(|| "security.detail.credential".to_owned());
                let actions = self.security_actions_row(
                    &[
                        (SecurityAction::EditCredential(id), strings.edit, None),
                        (
                            SecurityAction::DuplicateCredential(id),
                            strings.duplicate,
                            None,
                        ),
                        (SecurityAction::DeleteCredential(id), strings.delete, None),
                    ],
                    busy,
                    cx,
                );
                (
                    meta.name(),
                    strings.kind_credential.to_owned(),
                    self.referencing_records(None, Some(id)),
                    actions,
                )
            }
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(gap)
            .min_w_0()
            .px(metrics.space(spacing::BASE))
            .py(gap)
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .id("vault-title")
                    .tooltip(components::tooltip(name.to_owned()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(metrics.body_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(name.to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(subtitle),
                    ),
            )
            .child(
                components::tab_button(self.row_icon_button(
                    "security.detail.close".into(),
                    Icon::Close,
                    strings.close,
                    false,
                    cx,
                    |view, cx| {
                        view.security_close_detail(cx);
                    },
                ))
                .track_focus(&self.security.detail_focus.close)
                .mr(-components::icon_button_inset(metrics)),
            );
        let references = self.security_references(&referencing, record, cx);
        let scroll = self.security.detail_scroll.clone();
        let content = div()
            .relative()
            .flex()
            .flex_col()
            .flex_initial()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(
                named(div(), &self.security.detail_focus.scrolled)
                    .id("security.detail.scroll")
                    .track_scroll(&scroll)
                    .debug_selector(|| "security.detail.scroll".to_owned())
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .min_h_0()
                    .w_full()
                    .flex_initial()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(body)
                    .child(references.flex_none()),
            )
            .child(crate::app::scrollbar::bar(
                "security.detail.scrollbar",
                scroll,
            ));
        Some(
            named(components::card(metrics), &self.security.detail_focus.card)
                .gap(px(0.0))
                .p(px(0.0))
                .w_full()
                // As tall as what it says, up to the room there is; then its middle scrolls.
                .flex_initial()
                .min_h_0()
                .debug_selector(|| "security.detail".to_owned())
                .child(header)
                .child(content)
                .child(actions),
        )
    }

    fn security_fact(
        &self,
        label: &'static str,
        value: &str,
        selector: Option<&'static str>,
        copy_control: Option<(&'static str, &'static str)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let expandable = selector == Some("security.detail.public");
        let mut heading = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(label),
            );
        if expandable {
            let expanded = self.security.public_expanded;
            heading = heading.child(components::tab_button(self.text_button(
                "security.detail.expand".into(),
                if expanded {
                    strings.collapse
                } else {
                    strings.expand
                },
                Variant::Ghost,
                cx,
                |view, cx| {
                    view.security.public_expanded = !view.security.public_expanded;
                    cx.notify();
                },
            )));
        }
        let mut line = div()
            .min_w_0()
            .w_full()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .when(expandable && !self.security.public_expanded, |el| {
                el.truncate()
            })
            .when(!expandable || self.security.public_expanded, |el| {
                el.whitespace_normal()
            });
        if let Some(selector) = selector {
            line = line.debug_selector(move || selector.to_owned());
        }
        if let Some((button, tip)) = copy_control {
            let text = value.to_owned();
            heading = heading.child(
                components::tab_button(self.row_icon_button(
                    button.into(),
                    Icon::Copy,
                    tip,
                    false,
                    cx,
                    move |view, cx| {
                        view.copy_text(text.clone(), cx);
                    },
                ))
                .mr(-components::icon_button_inset(metrics)),
            );
            line = components::copy_on_click(line, value);
        }
        div()
            .flex()
            .flex_none()
            .flex_col()
            .min_w_0()
            .w_full()
            .gap(metrics.roomy(spacing::HAIRLINE, spacing::NARROW))
            .child(heading)
            .child(line.child(value.to_owned()))
    }

    fn password_fact(
        &self,
        id: CredentialId,
        secret: Option<&SecretString>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let shown = self.security.revealed;
        let mut heading = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.label_password),
            );
        if secret.is_some() {
            heading = heading
                .child(
                    components::tab_button(
                        components::compact_button(
                            if shown { strings.hide } else { strings.show },
                            Variant::Ghost,
                            metrics,
                        )
                        .id("security.detail.reveal"),
                    )
                    .debug_selector(|| "security.detail.reveal".to_owned())
                    .tooltip(components::tooltip(copy::fill(
                        strings.reveal_hides_after,
                        &[("seconds", &REVEAL_HIDE_AFTER.as_secs().to_string())],
                    )))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !shown {
                            view.security_reveal(id, cx);
                        } else {
                            view.security.revealed = false;
                            cx.notify();
                        }
                    })),
                )
                .child(components::tab_button(self.row_icon_button(
                    "security.detail.copy.password".into(),
                    Icon::Copy,
                    strings.copy_password,
                    false,
                    cx,
                    move |view, cx| view.security_copy_password(id, cx),
                )));
        }
        let value = match (secret, shown) {
            (Some(text), true) => text.expose().to_owned(),
            (Some(_), false) => "••••••••".to_owned(),
            (None, _) => strings.credential_unavailable.to_owned(),
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .child(heading)
            .child(
                div()
                    .whitespace_normal()
                    .min_w_0()
                    .w_full()
                    .text_size(metrics.label_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "security.detail.password".to_owned())
                    .child(value),
            )
    }

    fn security_references(
        &self,
        hosts: &[ConnectionRecord],
        record: SecurityRecord,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let busy = self.security.busy() || self.security.dialog.is_some();
        let groups = match record {
            SecurityRecord::Key(id) => self.referencing_groups(Some(id), None),
            SecurityRecord::Credential(id) => self.referencing_groups(None, Some(id)),
        };
        let total_references = hosts.len() + groups.len();
        let mut column = div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .gap(metrics.roomy(spacing::HALF, spacing::TIGHT))
            .px(metrics.space(spacing::BASE))
            .py(metrics.roomy(spacing::SNUG, spacing::BASE))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "security.detail.references".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(format!("{}  {}", strings.referenced_by, total_references)),
            );
        if !groups.is_empty() {
            let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
            let headline = copy::fill(
                minimal.vault_used_by_groups,
                &[("count", &groups.len().to_string())],
            );
            let names = groups
                .iter()
                .map(shellune_core::GroupPath::to_canonical)
                .collect::<Vec<_>>()
                .join(", ");
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "security.detail.groups".to_owned())
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(headline),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .child(names),
                    ),
            );
        }
        if hosts.is_empty() {
            if groups.is_empty() {
                return column.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(strings.not_referenced),
                );
            }
            return column;
        }
        for (i, host) in hosts.iter().enumerate() {
            let id = host.id();
            let usage = record.usage(host);
            let pending = usage.sign_in && self.security.pending_unbind == Some((record, id));
            let mut row = div()
                .flex()
                .items_center()
                .flex_none()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .id(SharedString::from(format!("vault-host-{id}")))
                        .tooltip(components::tooltip(format!(
                            "{}\n{} · {}",
                            host.name(),
                            host.protocol().label(),
                            host.target()
                        )))
                        .flex()
                        .flex_col()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(div().truncate().child(host.name().to_owned()))
                        .when(usage.indirect(), |el| {
                            el.child(
                                div()
                                    .debug_selector(move || format!("security.detail.usage.{i}"))
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .whitespace_normal()
                                    .child(usage.label(strings)),
                            )
                        }),
                );
            if pending {
                row = row
                    .child(
                        components::tab_button(self.text_button(
                            "security.unbind.cancel".into(),
                            strings.cancel,
                            Variant::Soft,
                            cx,
                            |view, cx| {
                                view.security.pending_unbind = None;
                                cx.notify();
                            },
                        ))
                        .track_focus(&self.security.detail_focus.keep),
                    )
                    .child(components::tab_button(self.text_button(
                        "security.unbind.confirm".into(),
                        strings.confirm_unbind,
                        Variant::Danger,
                        cx,
                        move |view, cx| {
                            if view.security.pending_unbind.take() == Some((record, id)) {
                                view.security_unbind(record, id, cx);
                                cx.notify();
                            }
                        },
                    )));
            } else {
                row = row
                    .child(
                        components::tab_button(self.text_button(
                            format!("security.detail.edit-host.{i}").into(),
                            strings.edit,
                            Variant::Ghost,
                            cx,
                            move |view, cx| {
                                if !busy {
                                    view.edit_saved_connection(id, cx);
                                }
                            },
                        ))
                        .when(busy, |el| el.opacity(0.45)),
                    )
                    .when(usage.sign_in, |el| {
                        el.child(
                            components::tab_button(self.text_button(
                                format!("security.detail.unbind.{i}").into(),
                                strings.unbind,
                                Variant::Ghost,
                                cx,
                                move |view, cx| {
                                    if !busy {
                                        view.security.revealed = false;
                                        view.security.pending_unbind = Some((record, id));
                                        cx.notify();
                                    }
                                },
                            ))
                            .mr(-components::button_inset(
                                components::ButtonSize::Compact,
                                metrics,
                            ))
                            .when(busy, |el| el.opacity(0.45)),
                        )
                    });
            }
            column = column.child(row);
        }
        column
    }

    /// The action buttons of one detail card.
    fn security_actions_row(
        &self,
        actions: &[(SecurityAction, &'static str, Option<&'static str>)],
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let mut row = div()
            .flex()
            .flex_none()
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(metrics.roomy(spacing::HALF, spacing::HAIRLINE))
            .pl(metrics.space(spacing::BASE)
                - components::button_inset(components::ButtonSize::Compact, metrics))
            .pr(metrics.roomy(spacing::TIGHT, spacing::BASE))
            .py(metrics.roomy(spacing::SNUG, spacing::BASE))
            .debug_selector(|| "security.detail.actions".to_owned());
        for (index, (action, label, disabled_reason)) in actions.iter().copied().enumerate() {
            let selector = format!("security.detail.action.{index}");
            let label = label.trim_end_matches('…');
            let state = if disabled_reason.is_some() || busy {
                ControlState::Disabled
            } else {
                ControlState::Resting
            };
            // Deleting is the one action of the card that cannot be undone, so
            // it reads as such before the confirmation does.
            let variant = if matches!(
                action,
                SecurityAction::DeleteKey(_) | SecurityAction::DeleteCredential(_)
            ) {
                Variant::Danger
            } else {
                Variant::Ghost
            };
            let button = components::compact_button_with_state(label, variant, state, metrics)
                .flex_none()
                .id(SharedString::from(selector.clone()))
                .debug_selector({
                    let selector = selector.clone();
                    move || selector.clone()
                });
            let button = if let Some(reason) = disabled_reason {
                button.tooltip(components::tooltip(reason))
            } else {
                button
            };
            if variant == Variant::Danger {
                row = row.child(div().flex_1().min_w_0());
            }
            row = row.child(if busy || disabled_reason.is_some() {
                button
            } else {
                components::tab_button(button).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        this.security_start(action, cx);
                    },
                ))
            });
        }
        row
    }
}
