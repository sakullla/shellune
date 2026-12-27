//! Sign-in, trust decisions, challenges and recovery for the active SSH attempt.

use super::*;

mod actions;
mod auth;
mod identity;
mod method;
pub(super) use identity::endpoint as trust_endpoint;
mod review;

pub(super) use method::MethodForm;

pub(crate) use review::IdentityReview;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SubmitTarget {
    chain: (Option<SessionId>, HostId),
    host: HostId,
    method: MethodChoice,
    pub(super) retry: bool,
}

pub(super) struct ConnectionControls {
    pub(super) scope: FocusHandle,
    pub(super) body: FocusHandle,
    pub(super) scroll: gpui::ScrollHandle,
}

impl ConnectionControls {
    pub(super) fn new(cx: &gpui::App) -> Self {
        Self {
            scope: cx.focus_handle(),
            body: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
        }
    }

    pub(super) fn reveal_focus(&self, window: &Window, cx: &gpui::App) {
        if !self.body.contains_focused(window, cx) {
            return;
        }
        let Some(row) = window.focused_bounds(cx) else {
            return;
        };
        let metrics = theme::metrics();
        let clip = self.scroll.bounds();
        let dy = if row.top() < clip.top() + metrics.space(spacing::HAIRLINE) {
            // Include the field label as well as the focus ring.
            clip.top() - row.top() + metrics.space(spacing::LOOSE)
        } else {
            (clip.bottom() - row.bottom() - metrics.space(spacing::NARROW)).min(px(0.0))
        };
        if dy != px(0.0) {
            let offset = self.scroll.offset();
            self.scroll
                .set_offset(gpui::point(offset.x, (offset.y + dy).min(px(0.0))));
        }
    }
}

impl ShelluneView {
    /// The transport can still be "connecting" while the user is expected
    /// to answer a question. Share that distinction across session surfaces.
    pub(super) fn session_waiting_for_input(&self, id: SessionId) -> bool {
        self.panel_for(id).is_some_and(|panel| {
            matches!(panel.status(), RemoteStatus::Idle) || panel.status().is_asking()
        })
    }

    pub(super) fn session_display_state(&self, session: &Session, locale: copy::Locale) -> String {
        if self.session_waiting_for_input(session.id()) {
            locale.strings().remote_waiting.to_owned()
        } else {
            copy::session_state_label(session.state(), locale)
        }
    }

    pub(super) fn connection_can_interact(&self, cx: &gpui::App) -> bool {
        self.showing_connection_form
            && self.remote.is_some()
            && !self.connection_behind_screen()
            && !self.has_non_connection_modal(cx)
            && self.palette.is_none()
            && self.files_menu.is_none()
            && self.host_menu.is_none()
            && self.tab_menu.is_none()
            && self.session_menu.is_none()
            && self.session_more.is_none()
            && !self.shell_menu_open
            && !self.security_popover_open
            && !self.mcp.status_popover_open
            && !self.broadcast_picker_open()
    }

    pub(super) fn connection_submit_target(&self, cx: &gpui::App) -> Option<SubmitTarget> {
        let panel = self.remote.as_ref()?;
        if !self.connection_can_interact(cx) || self.security_verifying_for_chain() {
            return None;
        }
        let retry = match panel.status() {
            RemoteStatus::Idle => false,
            RemoteStatus::Failed(failure)
                if failure.retryable() && (failure.sign_in() || self.remote_edit_auth) =>
            {
                true
            }
            _ => return None,
        };
        Some(SubmitTarget {
            chain: self.current_chain_target()?,
            host: panel.host().id(),
            method: panel.method(),
            retry,
        })
    }

    /// Leave unrelated workbench shortcuts and masked-field editing untouched.
    /// A challenge can have many prompts, so reveal each focused row.
    pub(super) fn connection_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.connection_can_interact(cx) {
            return false;
        }
        let key = &event.keystroke;
        if key.modifiers.alt || key.modifiers.control || key.modifiers.platform {
            return false;
        }
        if !self.remote_controls.scope.contains_focused(window, cx)
            && !self.root_focus.is_focused(window)
            && !window
                .focused(cx)
                .is_some_and(|focus| self.is_page_focus(&focus))
        {
            return false;
        }
        if key.key == "escape" && !key.modifiers.shift && self.cancel_identity_review(cx) {
            return true;
        }
        if key.key != "tab" {
            return false;
        }
        if self.method_menu_key(MethodForm::Remote, event, window, cx) {
            return true;
        }
        let controls = &self.remote_controls;
        if window
            .cycle_focus_within(&controls.scope, key.modifiers.shift)
            .is_none()
        {
            return false;
        }
        controls.reveal_focus(window, cx);
        cx.notify();
        true
    }

    /// Attempts that are not the form on screen, each with its own cancel.
    pub(super) fn other_attempts(&self, cx: &mut Context<Self>) -> Option<Div> {
        let metrics = self.metrics();
        let strings = self.strings();
        let others: Vec<(usize, SessionId)> = self
            .attempts
            .iter()
            .enumerate()
            .filter(|(_, attempt)| self.form_session != Some(attempt.id))
            .filter(|(_, attempt)| attempt.link.is_some() || attempt.panel.is_some())
            .map(|(index, attempt)| (index, attempt.id))
            .collect();
        if others.is_empty() {
            return None;
        }
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "attempt.others".to_owned())
            .child(components::section_label(strings.attempt_others, metrics));
        for (index, id) in others {
            let title = self
                .panel_for(id)
                .map(|panel| panel.host().name().to_owned())
                .or_else(|| {
                    self.workspace
                        .session(id)
                        .map(|session| session.title().to_owned())
                })
                .unwrap_or_default();
            let status = self
                .workspace
                .session(id)
                .map(|session| self.session_display_state(session, self.workspace.locale()))
                .unwrap_or_default();
            column = column.child(
                components::row(metrics)
                    .id(("attempt.row", index))
                    .debug_selector({
                        let selector = format!("attempt.row.{index}");
                        move || selector
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.focus_attempt(id, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(components::stacked(title, status, metrics)),
                    )
                    .child({
                        let selector = format!("attempt.cancel.{index}");
                        components::compact_button(strings.attempt_cancel, Variant::Danger, metrics)
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                // The row opens the attempt; this button only ends it.
                                cx.stop_propagation();
                                this.close_session(id, cx);
                            }))
                    }),
            );
        }
        Some(column)
    }

    /// The connection form, the trust question and the remote terminal.
    ///
    /// Everything on it is drawn from the state the transport reported: a host that
    /// has not answered shows the form, an unknown identity shows the fingerprint and
    /// two answers, and a live session shows the same terminal pane a local shell
    /// uses. Nothing here can show a terminal for an attempt that failed.
    pub(super) fn remote_panel(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let Some(panel) = self.remote.as_ref() else {
            return div();
        };
        let status = panel.status();

        // The dialog around this panel carries the host, its state and the close
        // button; the panel is the conversation with the server.
        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "remote.panel".to_owned());
        let forward_only = self
            .active_forward_dial
            .as_ref()
            .is_some_and(|(host, _)| *host == panel.host().id())
            || self.form_session.is_some_and(|id| {
                self.attempts
                    .iter()
                    .any(|attempt| attempt.id == id && attempt.forward_only)
            });
        if forward_only {
            column = column.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "remote.forward_only".to_owned())
                    .child(strings.forward_connect_only),
            );
        }

        if let Some(prompt) = status.prompt() {
            column = column.child(self.remote_trust_prompt(prompt));
        }
        if let Some((_host_id, label, command)) = status.proxy_question() {
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "remote.proxy".to_owned())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(strings.remote_proxy_title),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .child(wb.remote_proxy_help),
                    )
                    .when(!label.is_empty() && label != panel.host().name(), |el| {
                        el.child(
                            div()
                                .debug_selector(|| "remote.proxy.hop".to_owned())
                                .child(SharedString::from(label.to_owned())),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p(metrics.space(spacing::SNUG))
                            .rounded(metrics.radius_medium())
                            .bg(theme::swatch(palette::CHROME))
                            .font_family(terminal::monospace_family())
                            .text_size(metrics.label_size())
                            .whitespace_normal()
                            .debug_selector(|| "remote.proxy.command".to_owned())
                            .child(SharedString::from(command.to_owned())),
                    ),
            );
        }
        if let Some((_host_id, hop_label, challenge)) = status.auth_challenge() {
            let title = if challenge.name.trim().is_empty() {
                strings.remote_challenge_title.to_owned()
            } else {
                challenge.name.clone()
            };
            let hop_label = hop_label.map(str::to_owned);
            let instructions = challenge.instructions.clone();
            let prompts = challenge.prompts.clone();
            let mut card = div()
                .w_full()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .py(metrics.space(spacing::SNUG))
                .debug_selector(|| "remote.challenge".to_owned())
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, _window, cx| {
                    if event.keystroke.key.as_str() == "escape" {
                        view.cancel_auth_challenge(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .text_size(metrics.body_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "remote.challenge.title".to_owned())
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(strings.remote_challenge_body),
                );
            if let Some(hop_label) = hop_label.filter(|label| label != panel.host().name()) {
                card = card.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .debug_selector(|| "remote.challenge.hop".to_owned())
                        .child(SharedString::from(hop_label)),
                );
            }
            if !instructions.trim().is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "remote.challenge.instructions".to_owned())
                        .child(SharedString::from(instructions)),
                );
            }
            for (index, item) in prompts.iter().enumerate() {
                if let Some(field) = self.auth_challenge_fields.get(index) {
                    let prompt_label = item.prompt.clone();
                    card = card.child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .debug_selector(move || format!("remote.challenge.prompt.{index}"))
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(SharedString::from(prompt_label)),
                            )
                            .child(field.clone()),
                    );
                }
            }
            column = column.child(card);
        }

        if status.x11_question().is_some() {
            column = column.child(
                components::banner(Tone::Warning, metrics)
                    .gap(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::SNUG))
                    .debug_selector(|| "remote.x11".to_owned())
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(strings.x11_trusted_title),
                    )
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .debug_selector(|| "remote.x11.body".to_owned())
                            .child(strings.x11_trusted_body),
                    ),
            );
        }
        if let Some(failure) = status.failure() {
            column = column.child(self.remote_failure(failure));
        }
        if let Some(pane) = self.form_session.and_then(|id| self.pane_for(id))
            && matches!(status, RemoteStatus::Live)
        {
            // A terminal needs rows: inside a scrolling list it would otherwise be
            // squeezed to the height of its own border. The sessions destination
            // gives it the whole panel; here it keeps a usable fixed height.
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .h(px(REMOTE_TERMINAL_HEIGHT))
                    .rounded(metrics.radius_large())
                    .bg(theme::swatch(palette::CANVAS))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .child(pane.clone()),
            );
        }

        // The form is for choosing how to sign in, before an attempt or after one
        // failed. While an attempt runs or waits for an answer, the progress above says
        // what it uses; fields shown then could not change it.
        // A failure that pressing again cannot fix - a changed server identity - offers
        // no form: its card says what to check instead.
        if matches!(status, RemoteStatus::Idle)
            || status.failure().is_some_and(|failure| {
                failure.retryable() && (failure.sign_in() || self.remote_edit_auth)
            })
        {
            column = column.child(self.remote_form(cx));
        }
        column
    }
}
