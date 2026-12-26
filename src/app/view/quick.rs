//! Temporary SSH connections. A successful handoff moves just the chosen
//! credentials into the attempt and clears the form before it can be reused.

use super::shell::{ModalBehaviour, ModalContent};
use super::*;
use crate::app::hosts::{QuickTargetParse, parse_quick_target_detailed, quick_form_endpoint};

pub(super) struct QuickIssue {
    field: Entity<TextField>,
    pub(super) message: String,
}

impl ShelluneView {
    /// Starts an unsaved connection to an address typed into the bar (R1).
    ///
    /// It is the quick-connection form's own path: the form's fields are filled with the
    /// address, the method is "automatic" so the agent and the usual keys are tried
    /// before anything is asked, and no secret typed earlier for another address travels
    /// with it. Nothing is written to the host file. A refusal opens the form with its
    /// reason, so the address can be corrected there.
    pub(super) fn connect_quick_target(
        &mut self,
        target: &crate::app::hosts::QuickTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connect_quick_target_in(target, None, window, cx);
    }

    /// Fill a fresh temporary session. Never reuse credentials from another target.
    fn fill_quick_target(
        &mut self,
        target: &crate::app::hosts::QuickTarget,
        cx: &mut Context<Self>,
    ) {
        self.reset_quick_fields(cx);
        let port = target
            .port
            .unwrap_or_else(|| shellune_core::Port::DEFAULT.get())
            .to_string();
        let fields = [
            (self.quick_address.clone(), target.host.clone()),
            (self.quick_port.clone(), port),
            (self.quick_user.clone(), target.user.clone()),
        ];
        for (field, text) in fields {
            field.update(cx, |field, cx| field.set_text(text, cx));
        }
        self.quick_method = MethodChoice::Auto;
    }

    /// Preview the parsed address without opening a session or writing a host.
    pub(super) fn edit_quick_target(
        &mut self,
        target: &crate::app::hosts::QuickTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.hosts_keys_blocked() {
            return;
        }
        self.fill_quick_target(target, cx);
        self.open_quick_connect(window, cx);
    }

    pub(super) fn connect_quick_target_in(
        &mut self,
        target: &crate::app::hosts::QuickTarget,
        split: Option<SplitAxis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.security_reset_reveal();
        self.fill_quick_target(target, cx);
        self.shell_menu_open = false;
        self.launcher_target = LauncherTarget::NewTab;
        let split = split.filter(|_| self.workspace.layout().active_pane().is_some());
        if self.prepare_quick_connection(cx) {
            self.quick_split_axis = None;
            if let Some(axis) = split {
                self.workspace.arm_split(axis);
            } else {
                self.workspace.disarm();
            }
            self.connect_remote(cx);
            return;
        }
        self.show_quick_form(split, window, cx);
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_quick_connect(
        &mut self,
        method: MethodChoice,
        invalid: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_quick_connect(window, cx);
        self.quick_method = method;
        if method.needs_key_path() || invalid {
            self.quick_address
                .update(cx, |field, cx| field.set_text("build.example.net", cx));
            self.quick_user
                .update(cx, |field, cx| field.set_text("deploy", cx));
        }
        if invalid {
            self.quick_port
                .update(cx, |field, cx| field.set_text("70000", cx));
            let _ = self.prepare_quick_connection(cx);
        }
        cx.notify();
    }

    /// Opens the quick-connection form on the current workspace.
    pub(super) fn open_quick_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_connect_with_split(None, window, cx);
    }

    pub(super) fn open_quick_connect_with_split(
        &mut self,
        split: Option<SplitAxis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.security_reset_reveal();
        self.clear_quick_issue(cx);
        self.show_quick_form(split, window, cx);
    }

    fn show_quick_form(
        &mut self,
        split: Option<SplitAxis>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_open {
            self.remember_focus(window, cx);
        }
        self.quick_open = true;
        self.quick_controls
            .scroll
            .set_offset(gpui::Point::default());
        self.shell_menu_open = false;
        self.launcher_field = None;
        self.launcher_target = LauncherTarget::NewTab;
        let split = split.filter(|_| self.workspace.layout().active_pane().is_some());
        self.quick_split_axis = split;
        if let Some(axis) = split {
            self.workspace.arm_split(axis);
        } else {
            self.workspace.disarm();
        }
        // A home search remains visible underneath until an attempt actually starts.
        if !matches!(
            self.workspace.destination(),
            Destination::Hosts | Destination::LocalShells | Destination::Sessions
        ) {
            self.select(Destination::LocalShells, window, cx);
        }
        let field = self
            .quick_error
            .as_ref()
            .map_or(&self.quick_address, |issue| &issue.field);
        window.focus(field.read(cx).focus_handle());
        cx.notify();
    }

    /// Builds an unsaved host from the quick-connection form and starts it.
    fn start_quick_connect(&mut self, cx: &mut Context<Self>) {
        if self.quick_open && self.prepare_quick_connection(cx) {
            let split = self
                .quick_split_axis
                .take()
                .filter(|_| self.workspace.layout().active_pane().is_some());
            if let Some(axis) = split {
                self.workspace.arm_split(axis);
            } else {
                self.workspace.disarm();
            }
            self.connect_remote(cx);
        }
    }

    /// Fills the connection form from the quick-connection fields.
    ///
    /// Nothing is written to the host file. Missing fields stay on the form with a
    /// reason, and what was typed is kept. The chosen method is the only one whose
    /// secret is collected.
    pub(crate) fn prepare_quick_connection(&mut self, cx: &mut Context<Self>) -> bool {
        self.clear_quick_issue(cx);
        if let Err(reason) = self.split_quick_address(cx) {
            return self.refuse_quick(self.quick_address.clone(), reason, cx);
        }
        let strings = self.strings();
        let address = self.quick_address.read(cx).text().trim().to_owned();
        let port_text = self.quick_port.read(cx).text().trim().to_owned();
        let user = self.quick_user.read(cx).text().trim().to_owned();
        let port = match port_text.parse::<u16>() {
            Ok(port) if port != 0 && port_text.bytes().all(|c| c.is_ascii_digit()) => port,
            _ => {
                return self.refuse_quick(
                    self.quick_port.clone(),
                    quick_port_reason(&port_text, strings),
                    cx,
                );
            }
        };
        let name = if user.is_empty() {
            address.clone()
        } else {
            format!("{user}@{address}")
        };
        let mut host = match HostConfig::new(name, address, port, user) {
            Ok(host) => host,
            Err(error) => {
                let field = match error {
                    HostValidationError::EmptyUser => self.quick_user.clone(),
                    HostValidationError::PortOutOfRange { .. } => self.quick_port.clone(),
                    _ => self.quick_address.clone(),
                };
                return self.refuse_quick(field, quick_host_reason(&error, strings), cx);
            }
        };
        let method = self.quick_method;
        // Check presence without making disposable copies of masked values.
        if method.needs_password() && self.quick_password.read(cx).text().is_empty() {
            return self.refuse_quick(
                self.quick_password.clone(),
                strings.auth_missing_password,
                cx,
            );
        }
        let key_path = self.quick_key.read(cx).text().trim().to_owned();
        if method.needs_key_path() && key_path.is_empty() {
            return self.refuse_quick(self.quick_key.clone(), strings.auth_missing_key, cx);
        }
        if method.needs_passphrase() && self.quick_passphrase.read(cx).text().is_empty() {
            return self.refuse_quick(
                self.quick_passphrase.clone(),
                strings.auth_missing_passphrase,
                cx,
            );
        }
        apply_quick_auth(&mut host, method, &key_path);
        self.park_focused_form();
        self.reconnect = None;
        self.form_session = None;
        let mut panel = RemotePanel::new(&host);
        match method {
            MethodChoice::Password | MethodChoice::Auto => {
                panel.set_password(self.quick_password.read(cx).text())
            }
            MethodChoice::KeyFile => panel.set_key_path(key_path),
            MethodChoice::EncryptedKeyFile => {
                panel.set_key_path(key_path);
                panel.set_passphrase(self.quick_passphrase.read(cx).text());
            }
            MethodChoice::Agent => {}
            // The quick form offers no application key: a host that does not
            // exist yet cannot name a vault record, so the choice is made in
            // the host editor or the security page (ADR-7).
            MethodChoice::ManagedKey => {}
        }
        self.chain = Some(ChainDraft::single(host.clone()));
        self.pending_ephemeral = Some(host);
        self.remote = Some(panel);
        self.showing_connection_form = true;
        self.reset_quick_fields(cx);
        self.sync_remote_fields(cx);
        cx.notify();
        // The connection takes over. A cancelled draft returns focus to the
        // opener, but a submitted one must not refocus a hidden search field.
        self.quick_open = false;
        self.focus_return = None;
        self.restore_focus_pending = true;
        true
    }

    fn clear_quick_issue(&mut self, cx: &mut Context<Self>) {
        if let Some(issue) = self.quick_error.take() {
            issue
                .field
                .update(cx, |field, cx| field.set_invalid(false, cx));
        }
    }

    fn refuse_quick(
        &mut self,
        field: Entity<TextField>,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.clear_quick_issue(cx);
        field.update(cx, |field, cx| field.set_invalid(true, cx));
        if self.quick_open {
            self.field_focus_pending = Some(field.read(cx).focus_handle().clone());
        }
        self.quick_error = Some(QuickIssue {
            field,
            message: message.into(),
        });
        cx.notify();
        false
    }

    fn reset_quick_fields(&mut self, cx: &mut Context<Self>) {
        self.clear_quick_issue(cx);
        for field in [
            &self.quick_password,
            &self.quick_passphrase,
            &self.quick_address,
            &self.quick_key,
            &self.quick_user,
        ] {
            field.update(cx, |field, cx| field.zeroize_and_clear(cx));
        }
        self.quick_port.update(cx, |field, cx| {
            field.set_text(shellune_core::Port::DEFAULT.to_string(), cx)
        });
        self.quick_method = MethodChoice::Password;
    }

    /// Closes the quick-connect dialog without starting a connection, disarming any
    /// pending split target (R9).
    pub(super) fn cancel_quick_connect(&mut self, cx: &mut Context<Self>) {
        self.quick_open = false;
        self.reset_quick_fields(cx);
        self.quick_split_axis = None;
        self.workspace.disarm();
        self.restore_focus_pending = true;
        cx.notify();
    }
}

/// Why a port the quick form cannot dial, naming the field to change.
fn quick_port_reason(entered: &str, strings: &Strings) -> String {
    // Only quote short port-like tokens. A mistaken paste can include a whole
    // address or credentials and should never be repeated below the form.
    if entered.is_empty() {
        strings.quick_port_blank.to_owned()
    } else if entered.len() <= 10 && entered.bytes().all(|c| c.is_ascii_alphanumeric()) {
        copy::fill(strings.quick_port_invalid, &[("value", entered)])
    } else {
        strings.quick_fix_port.to_owned()
    }
}

/// Why [`HostConfig::new`] refused the quick form, in the current language.
///
/// The domain error's English text is not shown: each variant names the field.
fn quick_host_reason(error: &HostValidationError, strings: &Strings) -> String {
    match error {
        HostValidationError::EmptyName => strings.quick_invalid_name.to_owned(),
        HostValidationError::EmptyAddress => strings.quick_invalid_address.to_owned(),
        HostValidationError::AddressContainsWhitespace => {
            strings.quick_invalid_address_space.to_owned()
        }
        HostValidationError::EmptyUser => strings.quick_invalid_user.to_owned(),
        HostValidationError::PortOutOfRange { value } => {
            quick_port_reason(&value.to_string(), strings)
        }
        // The quick form sets neither a proxy, tags nor a script, so these cannot come
        // from it; the domain's own sentence is shown if one ever does.
        HostValidationError::ProxyConflict
        | HostValidationError::Automation(_)
        | HostValidationError::TagTooLong { .. }
        | HostValidationError::InvalidTag
        | HostValidationError::TooManyTags { .. } => error.to_string(),
    }
}

/// Records the method on the unsaved host. A key path is not a secret; a password
/// or passphrase is never written here.
fn apply_quick_auth(host: &mut HostConfig, method: MethodChoice, key_path: &str) {
    host.set_auth(Some(method.kind()));
    if method.needs_key_path() {
        host.set_identity_file(Some(key_path));
    }
}

/// Debug selector of one quick-connection method, distinct from the remote form.
fn quick_method_selector(choice: MethodChoice) -> &'static str {
    match choice {
        MethodChoice::Auto => "quick.method.auto",
        MethodChoice::Password => "quick.method.password",
        MethodChoice::KeyFile => "quick.method.key",
        MethodChoice::EncryptedKeyFile => "quick.method.key-passphrase",
        MethodChoice::Agent => "quick.method.agent",
        // Not selectable from the quick form until the vault wiring lands.
        MethodChoice::ManagedKey => "quick.method.managed-key",
    }
}

impl ShelluneView {
    pub(super) fn bind_quick_fields(&mut self, cx: &mut Context<Self>) {
        for field in [
            self.quick_address.clone(),
            self.quick_port.clone(),
            self.quick_user.clone(),
            self.quick_password.clone(),
            self.quick_key.clone(),
            self.quick_passphrase.clone(),
        ] {
            let submit_view = cx.entity().downgrade();
            field.update(cx, |field, _| {
                field.set_tab_stop(true);
                field.on_submit(move |_, window, app| {
                    let view = submit_view.clone();
                    window.defer(app, move |_, app| {
                        let _ = view.update(app, |view, cx| view.start_quick_connect(cx));
                    });
                    false
                });
            });
            cx.observe(&field, |this, field, cx| {
                if this
                    .quick_error
                    .as_ref()
                    .is_some_and(|issue| issue.field == field)
                    && !field.read(cx).is_invalid()
                {
                    this.quick_error = None;
                    cx.notify();
                }
            })
            .detach();
        }
    }

    pub(super) fn quick_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke;
        if !self.quick_open
            || key.key != "tab"
            || key.modifiers.platform
            || key.modifiers.alt
            || key.modifiers.control
            || self.palette.is_some()
            || self.dialog_over_pickers_open(cx)
            || (!self.quick_controls.scope.contains_focused(window, cx)
                && !self.root_focus.is_focused(window))
        {
            return false;
        }
        if self
            .quick_address
            .read(cx)
            .focus_handle()
            .is_focused(window)
            && let Err(reason) = self.split_quick_address(cx)
        {
            // Let the user reach fields that can resolve a conflicting address.
            self.clear_quick_issue(cx);
            self.quick_address
                .update(cx, |field, cx| field.set_invalid(true, cx));
            self.quick_error = Some(QuickIssue {
                field: self.quick_address.clone(),
                message: reason,
            });
        }
        let controls = &self.quick_controls;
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

    /// Use the same syntax as the home search and launcher. A conflict
    /// keeps both inputs in view instead of connecting with a stale account.
    fn split_quick_address(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let address = self.quick_address.read(cx).text().trim().to_owned();
        if address.is_empty() {
            return Ok(());
        }
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let (host, user, port) = match parse_quick_target_detailed(&address) {
            QuickTargetParse::Rejected(reason) => return Err(reason.message(locale)),
            QuickTargetParse::Valid(target) => (target.host, Some(target.user), target.port),
            QuickTargetParse::NotQuickTarget => {
                if address.chars().any(char::is_whitespace) {
                    return Err(self.strings().quick_invalid_address_space.to_owned());
                }
                let (host, port) =
                    quick_form_endpoint(&address).ok_or_else(|| wb.quick_bad_address.to_owned())?;
                (host, None, port)
            }
        };
        let account = self.quick_user.read(cx).text().trim();
        if !account.is_empty() && user.as_deref().is_some_and(|user| user != account) {
            return Err(wb.quick_conflicting_user.to_owned());
        }
        let entered = self.quick_port.read(cx).text().trim();
        if !entered.is_empty()
            && entered != shellune_core::Port::DEFAULT.to_string()
            && port.is_some_and(|port| entered.parse::<u16>() != Ok(port))
        {
            return Err(wb.quick_conflicting_port.to_owned());
        }

        if host != address {
            self.quick_address.update(cx, |field, cx| {
                field.set_invalid(false, cx);
                field.set_text(host, cx);
            });
        }
        if let Some(user) = user {
            self.quick_user.update(cx, |field, cx| {
                field.set_invalid(false, cx);
                field.set_text(user, cx);
            });
        }
        if let Some(port) = port {
            self.quick_port.update(cx, |field, cx| {
                field.set_invalid(false, cx);
                field.set_text(port.to_string(), cx);
            });
        }
        Ok(())
    }
}

impl ShelluneView {
    pub(super) fn quick_dialog(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let strings = self.strings();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let metrics = self.metrics();
        let destination = match self.quick_split_axis {
            Some(SplitAxis::LeftRight) => wb.quick_split_right,
            Some(SplitAxis::TopBottom) => wb.quick_split_down,
            None => wb.quick_session,
        };
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::Plug),
            strings.quick_connect_title.to_owned(),
            Some(wb.quick_address_hint.to_owned()),
            Some(components::chip(destination, Tone::Neutral, metrics).into_any_element()),
            "quick.close",
            cx,
            Self::cancel_quick_connect,
        );
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .track_focus(&self.quick_controls.body)
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .child(self.quick_panel(cx))
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .debug_selector(|| "quick.actions".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(copy::ux().quick_hint),
            )
            .child(components::tab_button(
                components::button(strings.host_cancel, Variant::Secondary, metrics)
                    .id("quick.cancel")
                    .tab_index(2)
                    .debug_selector(|| "quick.cancel".to_owned())
                    .on_click(cx.listener(|view, _, _, cx| view.cancel_quick_connect(cx))),
            ))
            .child(components::tab_button(
                components::button(strings.remote_connect, Variant::Primary, metrics)
                    .id("quick.connect")
                    .tab_index(2)
                    .debug_selector(|| "quick.connect".to_owned())
                    .on_click(cx.listener(|view, _, _, cx| view.start_quick_connect(cx))),
            ));
        self.modal_with(
            window,
            "quick.dialog",
            644.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: Some(self.quick_controls.scroll.clone()),
                ..Default::default()
            },
        )
        .tab_group()
        .track_focus(&self.quick_controls.scope)
    }

    fn quick_message(&self, field: &Entity<TextField>) -> Option<Div> {
        let issue = self
            .quick_error
            .as_ref()
            .filter(|issue| &issue.field == field)?;
        Some(
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(self.metrics().caption_size())
                .text_color(Tone::Danger.text())
                .debug_selector(|| "quick.error".to_owned())
                .child(SharedString::from(issue.message.clone())),
        )
    }

    fn quick_field(&self, id: &'static str, label: &'static str, field: &Entity<TextField>) -> Div {
        self.remote_field(id.into(), label, field.clone())
            .children(self.quick_message(field))
    }

    fn quick_panel(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let method = self.quick_method;
        let mut methods = components::segmented(metrics)
            .w_full()
            .debug_selector(|| "quick.methods".to_owned());
        for choice in MethodChoice::ALL
            .into_iter()
            .filter(|&m| m != MethodChoice::ManagedKey)
        {
            let selector = quick_method_selector(choice);
            methods = methods.child(components::tab_button(
                components::segment(choice.label(strings), choice == method, metrics)
                    .id(selector)
                    // The common Tab path stays address, port, user, secret.
                    .tab_index(1)
                    .flex_grow()
                    .justify_center()
                    .px(metrics.space(spacing::TIGHT))
                    .debug_selector(move || selector.to_owned())
                    .tooltip(components::tooltip(choice.hint(strings)))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if !view.quick_open || view.quick_method == choice {
                            return;
                        }
                        view.quick_method = choice;
                        view.clear_quick_issue(cx);
                        let next = if choice.takes_password() {
                            Some(&view.quick_password)
                        } else if choice.needs_key_path() {
                            Some(&view.quick_key)
                        } else {
                            None
                        };
                        if let Some(next) = next {
                            window.focus(next.read(cx).focus_handle());
                        }
                        cx.notify();
                    })),
            ));
        }
        let fields = div()
            .flex()
            .items_start()
            .gap(metrics.space(spacing::SNUG))
            .child(div().flex_1().min_w_0().child(self.remote_field(
                "quick.address".into(),
                strings.host_field_address,
                self.quick_address.clone(),
            )))
            .child(
                div()
                    .flex_none()
                    .w(metrics.scale(108.0))
                    .child(self.remote_field(
                        "quick.port".into(),
                        strings.host_field_port,
                        self.quick_port.clone(),
                    )),
            );
        let mut form = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "quick.panel".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::NARROW))
                    .child(fields)
                    .children(self.quick_message(&self.quick_address))
                    .children(self.quick_message(&self.quick_port)),
            )
            .child(self.quick_field("quick.user", strings.host_field_user, &self.quick_user))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::NARROW))
                    .child(components::section_label(strings.host_auth_title, metrics))
                    .child(methods)
                    .child(caption_line(method.hint(strings).to_owned(), metrics)),
            );
        if method.takes_password() {
            let label = if method == MethodChoice::Auto {
                copy::ux().host_password_optional
            } else {
                strings.auth_password
            };
            form = form.child(self.quick_field("quick.password", label, &self.quick_password));
        }
        if method.needs_key_path() {
            form = form.child(self.quick_field("quick.key", strings.auth_key, &self.quick_key));
        }
        if method.needs_passphrase() {
            form = form.child(self.quick_field(
                "quick.passphrase",
                strings.host_secret_passphrase,
                &self.quick_passphrase,
            ));
        }
        form
    }
}
