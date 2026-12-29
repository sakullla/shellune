//! Only the current question owns the primary action. Keep that action and
//! its alternatives together, outside the scrolling server-supplied content.

use super::*;

impl ShelluneView {
    fn connection_button(
        &self,
        id: &'static str,
        label: &'static str,
        variant: Variant,
        cx: &mut Context<Self>,
        run: fn(&mut Self, &mut Context<Self>),
    ) -> Stateful<Div> {
        let target = self.current_chain_target();
        let state = self.remote.as_ref().map(|panel| panel.status().clone());
        let metrics = self.metrics();
        components::tab_button(
            components::dialog_button(label, variant, metrics)
                .id(id)
                .debug_selector(move || id.to_owned())
                .on_click(cx.listener(move |this, _, _, cx| {
                    // Ignore a mouse release that arrives after the server
                    // changed the prompt or we switched connection tabs.
                    if this.connection_can_interact(cx)
                        && this.current_chain_target() == target
                        && this.remote.as_ref().map(RemotePanel::status) == state.as_ref()
                    {
                        run(this, cx);
                    }
                })),
        )
    }

    pub(in crate::app::view) fn connection_actions(&self, cx: &mut Context<Self>) -> Option<Div> {
        let panel = self.remote.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let status = panel.status();
        let mut row =
            components::modal_footer(metrics).debug_selector(|| "remote.actions".to_owned());
        // The quiet way out at the start of the foot, its words under the body's.
        let leading = || {
            div()
                .flex()
                .flex_1()
                .ml(-super::super::shell::dialog_ghost_inset(metrics))
        };
        let mut button =
            |id, label, variant, run| self.connection_button(id, label, variant, cx, run);
        if self.form_session.is_some() && (status.is_asking() || status.is_busy()) {
            row = row.child(leading().child(button(
                "remote.hide",
                if status.is_asking() {
                    wb.remote_wait_background
                } else {
                    copy::ux().connect_background
                },
                Variant::Ghost,
                Self::hide_connection,
            )));
        }
        let row = match status {
            RemoteStatus::Live => return None,
            RemoteStatus::Connecting => row.child(button(
                "remote.cancel",
                strings.remote_cancel_attempt,
                Variant::Soft,
                Self::close_remote,
            )),
            RemoteStatus::VerifyingHost(_) => row
                .child(button(
                    "remote.trust.reject",
                    strings.trust_reject,
                    Variant::Soft,
                    |view, cx| view.answer_trust(false, cx),
                ))
                .child(button(
                    "remote.trust.accept",
                    strings.trust_accept,
                    Variant::Primary,
                    |view, cx| view.answer_trust(true, cx),
                )),
            RemoteStatus::ConfirmingProxy { .. } => row
                .child(button(
                    "remote.proxy.refuse",
                    strings.remote_proxy_refuse,
                    Variant::Soft,
                    |view, cx| view.answer_proxy(false, cx),
                ))
                .child(button(
                    "remote.proxy.confirm",
                    wb.remote_proxy_allow,
                    Variant::Primary,
                    |view, cx| view.answer_proxy(true, cx),
                )),
            RemoteStatus::ChallengingAuth { .. } => row
                .child(button(
                    "remote.challenge.cancel",
                    strings.remote_challenge_cancel,
                    Variant::Soft,
                    Self::cancel_auth_challenge,
                ))
                .child(button(
                    "remote.challenge.submit",
                    strings.remote_challenge_submit,
                    Variant::Primary,
                    Self::submit_auth_challenge,
                )),
            RemoteStatus::ConfirmingX11 { .. } => row
                .child(button(
                    "remote.x11.answer.cancel",
                    strings.x11_trusted_cancel,
                    Variant::Soft,
                    |view, cx| view.answer_x11(X11Answer::Cancel, cx),
                ))
                .child(button(
                    "remote.x11.answer.trusted",
                    strings.x11_trusted_confirm,
                    Variant::Danger,
                    |view, cx| view.answer_x11(X11Answer::Trusted, cx),
                ))
                .child(button(
                    "remote.x11.answer.restricted",
                    strings.x11_trusted_restricted,
                    Variant::Primary,
                    |view, cx| view.answer_x11(X11Answer::Restricted, cx),
                )),
            RemoteStatus::Failed(failure) if failure.identity_change().is_some() => {
                if self.replacing_current_identity() {
                    row.child(components::dialog_button_with_state(
                        wb.remote_replace_confirm,
                        Variant::Destructive,
                        ControlState::Loading,
                        metrics,
                    ))
                } else if panel.reviewing_identity_change() {
                    row.child(button(
                        "remote.identity.keep",
                        wb.remote_replace_cancel,
                        Variant::Soft,
                        |view, cx| {
                            view.cancel_identity_review(cx);
                        },
                    ))
                    .child(button(
                        "remote.identity.confirm",
                        wb.remote_replace_confirm,
                        Variant::Destructive,
                        Self::confirm_identity_review,
                    ))
                } else {
                    row.child(button(
                        "remote.dismiss",
                        strings.palette_key_close,
                        Variant::Soft,
                        Self::close_remote,
                    ))
                    .child(button(
                        "remote.identity.replace",
                        copy::ux().identity_replace,
                        Variant::Destructive,
                        Self::begin_identity_review,
                    ))
                }
            }
            RemoteStatus::Failed(failure) if !failure.retryable() => row.child(button(
                "remote.dismiss",
                strings.palette_key_close,
                Variant::Soft,
                Self::close_remote,
            )),
            RemoteStatus::Failed(failure) if !failure.sign_in() && !self.remote_edit_auth => row
                .child(leading().child(button(
                    "remote.edit_auth",
                    wb.remote_retry_edit,
                    Variant::Ghost,
                    |view, cx| {
                        view.remote_edit_auth = true;
                        cx.notify();
                    },
                )))
                .child(button(
                    "remote.retry",
                    strings.recovery_retry,
                    Variant::Primary,
                    Self::retry_remote,
                )),
            RemoteStatus::Idle | RemoteStatus::Failed(_) => {
                let (selector, label, run) = if status.failure().is_some() {
                    (
                        "remote.retry",
                        strings.recovery_retry,
                        Self::retry_remote as fn(&mut Self, &mut Context<Self>),
                    )
                } else {
                    (
                        "remote.connect",
                        strings.remote_connect,
                        Self::connect_remote as fn(&mut Self, &mut Context<Self>),
                    )
                };
                if self.security_verifying_for_chain() {
                    row.child(
                        div()
                            .mr_auto()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "remote.verifying".to_owned())
                            .child(self.security_strings().lock_state_verifying),
                    )
                    .child(
                        components::dialog_button_with_state(
                            label,
                            Variant::Primary,
                            ControlState::Loading,
                            metrics,
                        )
                        .id(selector)
                        .debug_selector(move || selector.to_owned()),
                    )
                } else {
                    if self.vault_locked() && self.chain_reads_vault() {
                        row = row.child(leading().child(button(
                            "remote.vault.unlock",
                            self.security_strings().lock_unlock,
                            Variant::Ghost,
                            |view, cx| {
                                if let Some(panel) = view.remote.as_mut() {
                                    panel.clear_form_error();
                                }
                                view.security_begin(Vec::new(), cx);
                            },
                        )));
                    }
                    row.child(button(
                        "remote.cancel",
                        strings.host_cancel,
                        Variant::Soft,
                        Self::close_remote,
                    ))
                    .child(button(selector, label, Variant::Primary, run))
                }
            }
        };
        Some(row)
    }
}
