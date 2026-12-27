//! The compact choice of how to sign in, shared by the host form, quick connect and the
//! connection card. Each form keeps the methods it always offered (R9, ADR-10).

use super::*;
use crate::app::view::shell::{PickerItem, PickerKind};

/// The host form asks for a key's passphrase with a box beside the key, so it has no
/// method of its own there.
const HOST_METHODS: [MethodChoice; 5] = [
    MethodChoice::Auto,
    MethodChoice::Password,
    MethodChoice::KeyFile,
    MethodChoice::Agent,
    MethodChoice::ManagedKey,
];

/// A host that is not saved cannot name a key of the vault (ADR-7).
const QUICK_METHODS: [MethodChoice; 5] = [
    MethodChoice::Auto,
    MethodChoice::Password,
    MethodChoice::KeyFile,
    MethodChoice::EncryptedKeyFile,
    MethodChoice::Agent,
];

/// The form a choice of method belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum MethodForm {
    Host,
    Quick,
    Remote,
}

impl MethodForm {
    fn kind(self) -> PickerKind {
        match self {
            Self::Host => PickerKind::HostMethod,
            Self::Quick => PickerKind::QuickMethod,
            Self::Remote => PickerKind::RemoteMethod,
        }
    }

    fn methods(self) -> &'static [MethodChoice] {
        match self {
            Self::Host => &HOST_METHODS,
            Self::Quick => &QUICK_METHODS,
            Self::Remote => &MethodChoice::ALL,
        }
    }

    /// Where the list starts: the method in force.
    fn position(self, chosen: MethodChoice) -> usize {
        let chosen = if self == Self::Host && chosen.needs_key_path() {
            MethodChoice::KeyFile
        } else {
            chosen
        };
        self.methods()
            .iter()
            .position(|method| *method == chosen)
            .unwrap_or_default()
    }

    fn trigger(self) -> &'static str {
        match self {
            Self::Host => "hosts.auth",
            Self::Quick => "quick.methods",
            Self::Remote => "remote.methods",
        }
    }

    fn item(self, method: MethodChoice) -> String {
        match self {
            Self::Host => format!("hosts.auth.{}", method.debug_selector()),
            Self::Quick => method.debug_selector().replacen("remote", "quick", 1),
            Self::Remote => method.debug_selector().to_owned(),
        }
    }
}

impl ShelluneView {
    /// The method chosen in `form`, or `None` when the form is not open.
    fn chosen_method(&self, form: MethodForm) -> Option<MethodChoice> {
        match form {
            MethodForm::Host => self
                .hosts
                .draft()
                .map(|draft| MethodChoice::from_kind(draft.auth())),
            MethodForm::Quick => self.quick_open.then_some(self.quick_method),
            MethodForm::Remote => self.remote.as_ref().map(RemotePanel::method),
        }
    }

    /// Opens the list of methods on the one in force, or closes it.
    pub(in crate::app::view) fn toggle_method_menu(
        &mut self,
        form: MethodForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chosen) = self.chosen_method(form) {
            let count = form.methods().len();
            self.toggle_select(form.kind(), count, form.position(chosen), window, cx);
        }
    }

    /// Whether the open list of `form` spends this key before the form sees it. Tab
    /// closes the list on its trigger, and no shortcut submits the form under it.
    pub(in crate::app::view) fn method_menu_key(
        &mut self,
        form: MethodForm,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.picker_is_open(form.kind()) {
            return false;
        }
        if event.keystroke.key == "tab" {
            self.close_picker(window, cx);
            cx.stop_propagation();
        } else if event.keystroke.modifiers.modified() {
            cx.stop_propagation();
        }
        true
    }

    fn pick_method(
        &mut self,
        form: MethodForm,
        method: MethodChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chosen_method(form).is_none_or(|now| now == method) {
            return;
        }
        let (password, key) = match form {
            MethodForm::Host => {
                self.choose_host_method(method, cx);
                return;
            }
            MethodForm::Quick => {
                self.quick_method = method;
                self.clear_quick_issue(cx);
                (&self.quick_password, &self.quick_key)
            }
            MethodForm::Remote => {
                if let Some(panel) = self.remote.as_mut() {
                    panel.select_method(method);
                }
                (&self.remote_fields.password, &self.remote_fields.key_path)
            }
        };
        // What the method asks for is typed next.
        let next = if method.takes_password() {
            Some(password)
        } else if method.needs_key_path() {
            Some(key)
        } else {
            None
        };
        if let Some(next) = next {
            window.focus(next.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// The choice under its name, as one cell of a form row.
    pub(in crate::app::view) fn method_cell(
        &self,
        form: MethodForm,
        chosen: MethodChoice,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
            .child(components::form_label(
                self.strings().host_auth_title,
                metrics,
            ))
            .child(self.method_select(form, chosen, cx))
    }

    /// The choice itself: a drop-down as high as the fields around it.
    pub(in crate::app::view) fn method_select(
        &self,
        form: MethodForm,
        chosen: MethodChoice,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let draft = self.hosts.draft().filter(|_| form == MethodForm::Host);
        let at = form.position(chosen);
        let items: Vec<PickerItem> = form
            .methods()
            .iter()
            .enumerate()
            .map(|(index, &method)| {
                let hint = draft.map_or_else(
                    || method.hint(strings),
                    |draft| self.host_auth_hint(draft, method),
                );
                PickerItem::new(form.item(method), method.label(strings))
                    .chosen(index == at)
                    .tooltip(hint)
            })
            .collect();
        let id = form.trigger();
        let trigger = components::select_trigger(
            form.methods()[at].label(strings),
            None,
            self.picker_is_open(form.kind()),
            true,
            components::TriggerShape {
                parts: Some(id),
                ..Default::default()
            },
            metrics,
        )
        .w_full()
        .h(metrics.control_height())
        .justify_between()
        .id(id)
        .debug_selector(move || id.to_owned());
        let trigger = if form == MethodForm::Host {
            trigger
                .track_focus(&self.host_editor_controls.methods)
                .on_mouse_down(gpui::MouseButton::Left, self.hold_host_control("methods"))
                .focus(|style| style.border_color(theme::swatch(palette::FOCUS_RING)))
        } else {
            components::tab_button(trigger)
        };
        let trigger = trigger.on_click(cx.listener(
            move |this, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                // The host form's own key handler answers Enter and Space.
                if form == MethodForm::Host {
                    if event.is_keyboard() {
                        return;
                    }
                    window.focus(&this.host_editor_controls.methods);
                }
                this.toggle_method_menu(form, window, cx);
            },
        ));
        div()
            .relative()
            .flex()
            .w_full()
            .min_w_0()
            .child(trigger)
            .children(self.picker_popover(
                form.kind(),
                items,
                move |this, index, window, cx| {
                    if let Some(&method) = form.methods().get(index) {
                        this.pick_method(form, method, window, cx);
                    }
                },
                cx,
            ))
    }
}
