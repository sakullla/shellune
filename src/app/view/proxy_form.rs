//! The proxy sub-form of the host dialog and of the desktop connection dialog (R5).
//!
//! A proxy is chosen by its type - none, SOCKS5 or HTTP CONNECT - and only then are
//! its address, port, user and vault password asked for. The password itself is never
//! typed here: the form names a shared credential of the vault, which the connection
//! reads at the moment the proxy asks for it. On an SSH host the choice is exclusive
//! with the ProxyCommand: while a command is set the type cannot be chosen, and the
//! dialog says why.

use gpui::prelude::*;
use gpui::{Context, Div, KeyDownEvent, SharedString, Window, div, px};
use shellune_core::{CredentialId, ProxyKind};

use super::ShelluneView;
use crate::app::components;
use crate::app::copy;
use crate::app::hosts::{ProxyDraft, ProxyField};
use crate::app::icons::{self, Icon};
use crate::app::text_field::TabStop;
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// Which dialog a proxy sub-form belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProxyForm {
    /// The SSH host dialog.
    Host,
    /// The RDP or VNC connection dialog.
    Connection,
}

impl ProxyForm {
    /// The prefix of every debug selector of this sub-form.
    fn prefix(self) -> &'static str {
        match self {
            Self::Host => "hosts.proxy",
            Self::Connection => "connection.proxy",
        }
    }
}

/// The selector suffix of one proxy type.
fn kind_id(kind: Option<ProxyKind>) -> &'static str {
    match kind {
        None => "none",
        Some(ProxyKind::Socks5) => "socks5",
        Some(ProxyKind::HttpConnect) => "http_connect",
    }
}

/// The proxy types in the order the choice draws them: none first.
fn kind_choices() -> Vec<Option<ProxyKind>> {
    std::iter::once(None)
        .chain(ProxyKind::ALL.into_iter().map(Some))
        .collect()
}

/// What a key pressed on one of the proxy form's keyboard stops asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StopKey {
    /// Point at the previous choice.
    Previous,
    /// Point at the next choice.
    Next,
    /// Point at the first choice.
    First,
    /// Point at the last choice.
    Last,
    /// Choose what is pointed at.
    Choose,
    /// Leave for the next stop of the dialog, or the previous one with Shift.
    Tab { back: bool },
}

impl StopKey {
    pub(super) fn of(event: &KeyDownEvent) -> Option<Self> {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return None;
        }
        Some(match event.keystroke.key.as_str() {
            "left" | "up" => Self::Previous,
            "right" | "down" => Self::Next,
            "home" => Self::First,
            "end" => Self::Last,
            "enter" | "space" => Self::Choose,
            "tab" => Self::Tab {
                back: modifiers.shift,
            },
            _ => return None,
        })
    }

    /// Where the pointer goes from `at` among `count` choices, for a moving key.
    pub(super) fn moved(self, at: usize, count: usize) -> usize {
        let last = count.saturating_sub(1);
        match self {
            Self::Previous => at.saturating_sub(1),
            Self::Next => (at + 1).min(last),
            Self::First => 0,
            Self::Last => last,
            Self::Choose | Self::Tab { .. } => at.min(last),
        }
    }
}

/// The vault password row that `at` points at among `count` shared credentials: row 0
/// is "none" (`Some(None)`), row `n` is credential `n - 1`. A row past the end - the
/// list shrank while the pointer was on it - points at nothing (`None`).
fn credential_row(at: usize, count: usize) -> Option<Option<usize>> {
    match at {
        0 => Some(None),
        row if row <= count => Some(Some(row - 1)),
        _ => None,
    }
}

impl ShelluneView {
    /// The proxy the open form of `form` holds.
    fn proxy_draft(&self, form: ProxyForm) -> Option<&ProxyDraft> {
        match form {
            ProxyForm::Host => self.hosts.draft().map(|draft| draft.proxy()),
            ProxyForm::Connection => self.hosts.protocol_draft().map(|draft| draft.proxy()),
        }
    }

    /// Changes the proxy of the open form, marking the form edited when it changed.
    fn update_proxy_draft(
        &mut self,
        form: ProxyForm,
        change: impl FnOnce(&mut ProxyDraft) -> bool,
        cx: &mut Context<Self>,
    ) {
        let changed = match form {
            ProxyForm::Host => self
                .hosts
                .draft_mut()
                .is_some_and(|draft| change(draft.proxy_mut())),
            ProxyForm::Connection => self
                .hosts
                .protocol_draft_mut()
                .is_some_and(|draft| change(draft.proxy_mut())),
        };
        if changed {
            self.mark_host_draft_dirty();
            match form {
                ProxyForm::Host => self.clear_resolved_host_validation(cx),
                ProxyForm::Connection => self.clear_resolved_protocol_validation(cx),
            }
        }
        cx.notify();
    }

    /// Chooses the proxy type of the open form, or turns the proxy off.
    ///
    /// The port field follows the type when it still held the previous type's usual
    /// port, so the field shows what will be saved.
    pub(super) fn set_proxy_kind(
        &mut self,
        form: ProxyForm,
        kind: Option<ProxyKind>,
        cx: &mut Context<Self>,
    ) {
        self.update_proxy_draft(form, |proxy| proxy.set_kind(kind), cx);
        self.refill_proxy_field(form, ProxyField::Port, cx);
    }

    /// Chooses the vault credential that signs in to the proxy, or none.
    ///
    /// A credential that names a user fills the proxy user when that field is still
    /// empty, which is what the credential was made for.
    fn pick_proxy_credential(
        &mut self,
        form: ProxyForm,
        id: Option<CredentialId>,
        user: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let fill_user = user.filter(|user| {
            !user.trim().is_empty()
                && self
                    .proxy_draft(form)
                    .is_some_and(|proxy| proxy.text(ProxyField::User).trim().is_empty())
        });
        self.update_proxy_draft(
            form,
            |proxy| {
                let mut changed = proxy.set_credential(id);
                if let Some(user) = fill_user.as_ref() {
                    changed |= proxy.set_text(ProxyField::User, user.clone());
                }
                changed
            },
            cx,
        );
        if fill_user.is_some() {
            self.refill_proxy_field(form, ProxyField::User, cx);
        }
    }

    /// Writes one proxy field of the draft back into its text field.
    fn refill_proxy_field(&mut self, form: ProxyForm, field: ProxyField, cx: &mut Context<Self>) {
        let Some(text) = self
            .proxy_draft(form)
            .map(|proxy| proxy.text(field).to_owned())
        else {
            return;
        };
        let entity = match form {
            ProxyForm::Host => self
                .host_fields
                .as_ref()
                .map(|fields| fields.get(field.host_field()).clone()),
            ProxyForm::Connection => self
                .protocol_fields
                .as_ref()
                .and_then(|fields| fields.get(field.connection_field()))
                .cloned(),
        };
        if let Some(entity) = entity {
            entity.update(cx, |text_field, cx| {
                if text_field.text() != text {
                    text_field.set_text(text, cx);
                }
            });
        }
    }

    /// The live shared credentials of the vault a proxy can sign in with, by name.
    fn proxy_credential_choices(&self) -> Vec<shellune_core::CredentialMeta> {
        let mut shared = self
            .security
            .content()
            .map(|vault| {
                vault
                    .credentials()
                    .filter(|record| record.meta().is_live())
                    .map(|record| record.meta().clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        shared.sort_by(|a, b| a.name().cmp(b.name()));
        shared
    }

    /// The Tab stops of the dialog `form` belongs to.
    fn proxy_form_tab_stops(&self, form: ProxyForm) -> Vec<TabStop> {
        match form {
            ProxyForm::Host => self.host_dialog_tab_stops(),
            ProxyForm::Connection => self.protocol_dialog_tab_stops(),
        }
    }

    /// Moves the keyboard from a proxy control to the dialog's next or previous stop.
    fn leave_proxy_stop(
        &mut self,
        form: ProxyForm,
        credential: bool,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = if credential {
            self.proxy_credential_focus.clone()
        } else {
            self.proxy_kind_focus.clone()
        };
        let stops = self.proxy_form_tab_stops(form);
        if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
            TabStop::step(&stops, index, back, window, cx);
        }
        self.proxy_kind_cursor = None;
        self.proxy_credential_cursor = None;
        cx.notify();
    }

    /// The proxy type the arrow keys point at: the one they moved to, or the chosen one.
    fn proxy_kind_pointed(&self, form: ProxyForm) -> usize {
        self.proxy_kind_cursor.unwrap_or_else(|| {
            let current = self.proxy_draft(form).and_then(ProxyDraft::kind);
            kind_choices()
                .iter()
                .position(|kind| *kind == current)
                .unwrap_or(0)
        })
    }

    /// The vault password row the arrow keys point at: none is row 0.
    fn proxy_credential_pointed(&self, form: ProxyForm) -> usize {
        self.proxy_credential_cursor.unwrap_or_else(|| {
            let chosen = self.proxy_draft(form).and_then(ProxyDraft::credential_id);
            chosen
                .and_then(|id| {
                    self.proxy_credential_choices()
                        .iter()
                        .position(|meta| meta.id() == id)
                })
                .map_or(0, |index| index + 1)
        })
    }

    /// A key on the proxy type choice: arrows point, Enter or Space chooses, Tab leaves.
    fn proxy_kind_key(
        &mut self,
        form: ProxyForm,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let kinds = kind_choices();
        let at = self.proxy_kind_pointed(form);
        match key {
            StopKey::Tab { back } => self.leave_proxy_stop(form, false, back, window, cx),
            StopKey::Choose => {
                self.proxy_kind_cursor = None;
                self.set_proxy_kind(form, kinds[at.min(kinds.len() - 1)], cx);
            }
            moving => {
                self.proxy_kind_cursor = Some(moving.moved(at, kinds.len()));
                cx.notify();
            }
        }
    }

    /// A key on the vault password list: arrows point, Enter or Space chooses, Tab
    /// leaves.
    fn proxy_credential_key(
        &mut self,
        form: ProxyForm,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let shared = self.proxy_credential_choices();
        let at = self.proxy_credential_pointed(form);
        match key {
            StopKey::Tab { back } => self.leave_proxy_stop(form, true, back, window, cx),
            StopKey::Choose => {
                self.proxy_credential_cursor = None;
                // A pointer left past the end of a list that shrank chooses nothing:
                // it must not clear the credential already chosen.
                match credential_row(at, shared.len()) {
                    Some(Some(index)) => {
                        let meta = &shared[index];
                        let user = meta.user().map(str::to_owned);
                        self.pick_proxy_credential(form, Some(meta.id()), user, cx);
                    }
                    Some(None) => self.pick_proxy_credential(form, None, None, cx),
                    None => cx.notify(),
                }
            }
            moving => {
                self.proxy_credential_cursor = Some(moving.moved(at, shared.len() + 1));
                cx.notify();
            }
        }
    }

    /// The proxy sub-form: its type, then - while a type is chosen - the address,
    /// port and user fields in `fields` and the vault password.
    ///
    /// `off` is set while a ProxyCommand holds the host's way out: the type cannot be
    /// chosen and the sub-form says why.
    pub(super) fn proxy_section(
        &self,
        form: ProxyForm,
        off: bool,
        fields: [Div; 3],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::proxy_for(self.workspace.locale());
        let prefix = form.prefix();
        let proxy = self.proxy_draft(form).cloned().unwrap_or_default();
        let current = proxy.kind();

        // The choice is one keyboard stop, as a group of radio buttons is: the arrows
        // point at a type and Enter or Space chooses it (R5). While a ProxyCommand is
        // set nothing can be chosen, so the choice takes no keys then.
        let keyed = !off && self.proxy_kind_focus.is_focused(window);
        let pointed = self.proxy_kind_pointed(form);
        let mut choices =
            components::segmented(metrics).debug_selector(move || format!("{prefix}.kind"));
        if !off {
            choices = choices
                .track_focus(&self.proxy_kind_focus)
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    this.proxy_kind_key(form, event, window, cx);
                }));
        }
        for (index, kind) in kind_choices().into_iter().enumerate() {
            let label = kind.map_or(strings.kind_none, ProxyKind::label);
            let selector = format!("{prefix}.kind.{}", kind_id(kind));
            let segment = components::segment(label, current == kind, metrics)
                .debug_selector({
                    let selector = selector.clone();
                    move || selector
                })
                .when(keyed && index == pointed, |segment| {
                    segment.border_color(theme::swatch(palette::ACCENT))
                })
                .id(SharedString::from(selector));
            choices = choices.child(if off && kind.is_some() {
                segment.opacity(0.5).cursor_default()
            } else {
                segment.on_click(cx.listener(move |this, _event, window, cx| {
                    this.proxy_kind_cursor = None;
                    if !off {
                        window.focus(&this.proxy_kind_focus);
                    }
                    this.set_proxy_kind(form, kind, cx);
                }))
            });
        }
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .w_full()
            .min_w_0()
            .debug_selector(move || format!("{prefix}.section"))
            .child(components::form_label(strings.kind_label, metrics))
            .child(choices);
        if off {
            column = column.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.off_for_command"))
                    .child(strings.off_for_command),
            );
        }
        if !proxy.is_set() {
            return column;
        }
        let [host, port, user] = fields;
        column = column
            .child(components::form_row(metrics).child(host).child(port))
            .child(user)
            .child(self.proxy_credential_picker(form, &proxy, window, cx));
        // Only a remote desktop goes through the local bridge; a Telnet connection
        // dials the proxy itself, the way SSH does (R5, R6).
        if form == ProxyForm::Connection
            && self
                .hosts
                .protocol_draft()
                .is_some_and(|draft| draft.protocol() != shellune_core::ProtocolKind::Telnet)
        {
            column = column.child(components::form_hint(strings.desktop_note, metrics));
        }
        column
    }

    /// The vault password of the proxy: none, or one shared credential of the vault.
    fn proxy_credential_picker(
        &self,
        form: ProxyForm,
        proxy: &ProxyDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::proxy_for(self.workspace.locale());
        let security = copy::security_for(self.workspace.locale());
        let prefix = form.prefix();
        let chosen = proxy.credential_id();
        let mut picker = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .debug_selector(move || format!("{prefix}.credential"))
            .child(components::form_label(strings.credential_label, metrics));
        if self.vault_locked() {
            return picker.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(move || format!("{prefix}.vault.locked"))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.vault_locked),
                    )
                    .child(
                        components::compact_button(
                            if self.security_verifying() {
                                security.lock_state_verifying
                            } else {
                                security.lock_unlock
                            },
                            components::Variant::Primary,
                            metrics,
                        )
                        .id(SharedString::from(format!("{prefix}.vault.unlock")))
                        .debug_selector(move || format!("{prefix}.vault.unlock"))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_begin(Vec::new(), cx);
                            },
                        )),
                    ),
            );
        }
        if chosen.is_some_and(|id| self.security_vault_credential_missing(id)) {
            picker = picker.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(move || format!("{prefix}.credential.missing"))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.credential_missing),
            );
        }
        let shared = self.proxy_credential_choices();
        let hover = theme::swatch(palette::SURFACE_HOVER);
        // The list is one keyboard stop: the arrows point at a row, which is ringed,
        // and Enter or Space chooses it (R5).
        let keyed = self.proxy_credential_focus.is_focused(window);
        let pointed = self.proxy_credential_pointed(form);
        let row =
            |selector: String, index: usize, selected: bool, name: String, user: Option<String>| {
                let ringed = keyed && index == pointed;
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_h(metrics.compact_control_height())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(if ringed {
                        theme::swatch(palette::ACCENT)
                    } else {
                        theme::clear()
                    })
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(theme::swatch(palette::SURFACE_SELECTED))
                    })
                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                    .child(icons::icon(
                        Icon::Lock,
                        metrics.small_icon_size(),
                        theme::swatch(if selected {
                            palette::ACCENT
                        } else {
                            palette::TEXT_MUTED
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(name)),
                            )
                            .when_some(user, |col, user| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(user)),
                                )
                            }),
                    )
                    .when(selected, |row| {
                        row.child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                    })
            };
        let mut list = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .bg(theme::swatch(palette::CANVAS))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || format!("{prefix}.credential.list"))
            .track_focus(&self.proxy_credential_focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.proxy_credential_key(form, event, window, cx);
            }))
            .child(
                row(
                    format!("{prefix}.credential.none"),
                    0,
                    chosen.is_none(),
                    strings.credential_none.to_owned(),
                    None,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.proxy_credential_cursor = None;
                    window.focus(&this.proxy_credential_focus);
                    this.pick_proxy_credential(form, None, None, cx);
                })),
            );
        for (index, meta) in shared.iter().enumerate() {
            let id = meta.id();
            let user = meta.user().map(str::to_owned);
            let fill = user.clone();
            list = list.child(
                row(
                    format!("{prefix}.credential.{index}"),
                    index + 1,
                    chosen == Some(id),
                    meta.name().to_owned(),
                    user,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.proxy_credential_cursor = None;
                    window.focus(&this.proxy_credential_focus);
                    this.pick_proxy_credential(form, Some(id), fill.clone(), cx);
                })),
            );
        }
        picker = picker.child(list);
        if shared.is_empty() {
            picker = picker.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.credential.empty"))
                    .child(strings.vault_empty),
            );
        }
        picker.child(components::form_hint(strings.credential_note, metrics))
    }

    /// Opens the form of a saved SSH host, as its row's edit entry does, for the tests.
    #[cfg(test)]
    pub(crate) fn open_edit_host_for_test(
        &mut self,
        host: &shellune_core::HostConfig,
        cx: &mut Context<Self>,
    ) {
        self.open_edit_host(host, cx);
    }

    /// Types `text` into one field of the open host form, whether or not the field is
    /// drawn right now, for the tests.
    #[cfg(test)]
    pub(crate) fn set_host_draft_text_for_test(
        &mut self,
        field: crate::app::hosts::HostField,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(entity) = self
            .host_fields
            .as_ref()
            .map(|fields| fields.get(field).clone())
        {
            entity.update(cx, |text_field, cx| text_field.set_text(text, cx));
        }
    }

    /// Which keyboard stop of the host or connection form that takes no text holds
    /// the keyboard - the advanced section's head `advanced`, "Add jump host"
    /// `jump-add`, the chosen hops `jump-list`, the proxy type `kind` or the vault
    /// password list `credential` - for the tests.
    #[cfg(test)]
    pub(crate) fn focused_proxy_stop_for_test(&self, window: &Window) -> Option<&'static str> {
        if self.host_advanced_focus.is_focused(window) {
            Some("advanced")
        } else if self.jump_add_focus.is_focused(window) {
            Some("jump-add")
        } else if self.jump_list_focus.is_focused(window) {
            Some("jump-list")
        } else if self.proxy_kind_focus.is_focused(window) {
            Some("kind")
        } else if self.proxy_credential_focus.is_focused(window) {
            Some("credential")
        } else {
            self.focused_automation_stop_for_test(window)
        }
    }

    /// The proxy type the open form of `form` holds, for the tests.
    #[cfg(test)]
    pub(crate) fn proxy_kind_for_test(&self, ssh: bool) -> Option<ProxyKind> {
        let form = if ssh {
            ProxyForm::Host
        } else {
            ProxyForm::Connection
        };
        self.proxy_draft(form).and_then(ProxyDraft::kind)
    }
}

#[cfg(test)]
mod tests {
    use super::credential_row;

    #[test]
    fn row_zero_is_no_credential_and_the_rest_are_the_credentials_in_order() {
        assert_eq!(credential_row(0, 2), Some(None));
        assert_eq!(credential_row(1, 2), Some(Some(0)));
        assert_eq!(credential_row(2, 2), Some(Some(1)));
        assert_eq!(credential_row(0, 0), Some(None));
    }

    #[test]
    fn a_pointer_past_a_shrunken_list_chooses_nothing() {
        assert_eq!(credential_row(3, 2), None);
        assert_eq!(credential_row(1, 0), None);
    }
}
