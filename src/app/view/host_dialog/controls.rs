//! Keyboard navigation within a host dialog. Arrows can inspect protocols and
//! authentication methods without replacing the draft or changing credentials.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app::view) enum HostSwitch {
    Profile,
    Agent,
    X11,
    Keepalive,
    Reconnect,
    Transfer,
    Integration,
    Charset,
    Backspace,
    Delete,
    Enter,
    Mcp,
}

impl HostSwitch {
    fn selector(self) -> &'static str {
        match self {
            Self::Profile => "hosts.editor.security_profile",
            Self::Agent => "hosts.editor.agent_forward",
            Self::X11 => "hosts.editor.x11",
            Self::Keepalive => "hosts.editor.connection",
            Self::Reconnect => "hosts.editor.auto_reconnect",
            Self::Transfer => "hosts.editor.protocol",
            Self::Integration => "hosts.editor.shell_integration",
            Self::Charset => "hosts.field.charset",
            Self::Backspace => "hosts.field.backspace",
            Self::Delete => "hosts.field.delete",
            Self::Enter => "hosts.field.enter",
            Self::Mcp => "hosts.editor.mcp_access",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostFocus {
    Field(gpui::EntityId),
    Switch(HostSwitch),
    Control(&'static str),
}

pub(in crate::app::view) struct HostEditorControls {
    pub(super) protocols: FocusHandle,
    pub(super) tabs: FocusHandle,
    /// The line that folds the Advanced part.
    pub(super) advanced: FocusHandle,
    pub(super) advanced_open: Cell<bool>,
    /// Whether the next frame scrolls the Advanced part to the top of the form.
    pub(in crate::app::view) reveal_advanced: Rc<Cell<bool>>,
    /// The same for the login script and the triggers, each far down its page.
    pub(super) reveal_script: Rc<Cell<bool>>,
    pub(super) reveal_triggers: Rc<Cell<bool>>,
    pub(in crate::app::view) methods: FocusHandle,
    pub(in crate::app::view) passphrase: FocusHandle,
    pub(in crate::app::view) remember: FocusHandle,
    pub(in crate::app::view) actions: FocusHandle,
    pub(super) protocol_cursor: Cell<Option<usize>>,
    pub(super) action_cursor: Cell<Option<usize>>,
    pub(super) discard: Cell<bool>,
    pub(super) diagnostics: ScrollHandle,
    switches: [FocusHandle; 12],
    switch_cursor: Cell<Option<(HostSwitch, usize)>>,
    revealed: Rc<Cell<Option<HostFocus>>>,
}

impl HostEditorControls {
    pub(in crate::app::view) fn new(cx: &mut App) -> Self {
        Self {
            protocols: cx.focus_handle(),
            tabs: cx.focus_handle(),
            advanced: cx.focus_handle(),
            advanced_open: Cell::new(false),
            reveal_advanced: Rc::default(),
            reveal_script: Rc::default(),
            reveal_triggers: Rc::default(),
            methods: cx.focus_handle(),
            passphrase: cx.focus_handle(),
            remember: cx.focus_handle(),
            actions: cx.focus_handle(),
            protocol_cursor: Cell::new(None),
            action_cursor: Cell::new(None),
            discard: Cell::new(false),
            diagnostics: ScrollHandle::new(),
            switches: std::array::from_fn(|_| cx.focus_handle()),
            switch_cursor: Cell::new(None),
            revealed: Rc::new(Cell::new(None)),
        }
    }

    pub(in crate::app::view) fn owns(&self, handle: &FocusHandle) -> bool {
        [
            &self.protocols,
            &self.tabs,
            &self.advanced,
            &self.methods,
            &self.passphrase,
            &self.remember,
            &self.actions,
        ]
        .contains(&handle)
            || self.switches.contains(handle)
    }

    pub(in crate::app::view) fn switch_stop(&self, switch: HostSwitch) -> TabStop {
        TabStop::Control(self.switches[switch as usize].clone())
    }

    /// The stop above the fields: the protocol of a new record.
    pub(in crate::app::view) fn navigation(&self, creating: bool) -> Vec<TabStop> {
        if creating {
            vec![TabStop::Control(self.protocols.clone())]
        } else {
            Vec::new()
        }
    }

    /// The stops after the first screen: the line that folds the Advanced part and,
    /// while it is open, its pages.
    pub(in crate::app::view) fn advanced_stops(&self) -> Vec<TabStop> {
        let mut stops = vec![TabStop::Control(self.advanced.clone())];
        if self.advanced_open.get() {
            stops.push(TabStop::Control(self.tabs.clone()));
        }
        stops
    }

    pub(in crate::app::view) fn advanced_shown(&self) -> bool {
        self.advanced_open.get()
    }

    /// Folds the Advanced part, as a form that was just opened has it.
    pub(in crate::app::view) fn fold_advanced(&self) {
        self.advanced_open.set(false);
        self.reveal_advanced.set(false);
        self.reveal_script.set(false);
        self.reveal_triggers.set(false);
    }
}

impl ShelluneView {
    pub(super) fn choose_host_protocol(&mut self, protocol: ProtocolKind, cx: &mut Context<Self>) {
        if self.host_confirm_discard {
            return;
        }
        let current = self
            .hosts
            .protocol_draft()
            .map_or(ProtocolKind::Ssh, |draft| draft.protocol());
        // Selecting the same segment must not rebuild the form and lose e.g. a custom port.
        if protocol != current {
            // Someone comparing protocols keeps the part they opened.
            let open = self.host_editor_controls.advanced_open.get();
            self.switch_form_protocol(protocol, cx);
            self.host_editor_controls.advanced_open.set(open);
        }
        self.host_editor_controls.protocol_cursor.set(None);
    }

    pub(in crate::app::view) fn choose_host_method(
        &mut self,
        choice: MethodChoice,
        cx: &mut Context<Self>,
    ) {
        let kind = choice.kind();
        if choice == MethodChoice::KeyFile
            && self
                .hosts
                .draft()
                .is_some_and(|d| d.auth().needs_key_path())
        {
            // Clicking Key file again keeps an encrypted key's passphrase option.
            return;
        }
        self.set_host_auth(kind, cx);
        if kind == AuthMethodKind::ManagedKey
            && let Some(draft) = self.hosts.draft_mut()
            && draft.managed_key_id().is_none()
            && let Some(first) = self.security.content().and_then(|vault| {
                vault
                    .keys()
                    .find(|record| record.meta().is_live())
                    .map(|record| record.meta().id())
            })
        {
            draft.set_managed_key(Some(first));
        }
    }

    pub(super) fn choose_host_section(&mut self, tab: HostEditorTab, cx: &mut Context<Self>) {
        if self.host_editor_tab != tab {
            self.host_editor_tab = tab;
            self.reset_editor_section(cx);
        }
    }

    pub(super) fn choose_connection_section(
        &mut self,
        tab: ConnectionEditorTab,
        cx: &mut Context<Self>,
    ) {
        if self.connection_editor_tab != tab {
            self.connection_editor_tab = tab;
            self.reset_editor_section(cx);
        }
    }

    fn reset_editor_section(&mut self, cx: &mut Context<Self>) {
        self.jump_picker = None;
        self.host_editor_controls.reveal_advanced.set(true);
        self.host_editor_controls.switch_cursor.set(None);
        cx.notify();
    }

    pub(super) fn toggle_host_advanced(&mut self, cx: &mut Context<Self>) {
        let open = !self.host_editor_controls.advanced_open.get();
        self.host_editor_controls.advanced_open.set(open);
        self.reset_editor_section(cx);
    }

    /// Unfolds one page of the SSH form's Advanced part.
    pub(in crate::app::view) fn open_host_section(&mut self, tab: HostEditorTab) {
        self.host_editor_tab = tab;
        self.host_editor_controls.advanced_open.set(true);
    }

    /// Keeps the SSH form open with why it was refused: the field at fault is marked,
    /// brought on screen from whatever part it is folded in, and takes the keyboard.
    pub(in crate::app::view) fn show_host_refusal(
        &mut self,
        draft: &HostDraft,
        saved: Option<&HostConfig>,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        let problem = draft.first_problem_with_groups(saved, &self.groups);
        let located = problem.as_ref().map(|(which, _)| *which);
        let reason = problem.map_or(reason, |(_, text)| text);
        self.clear_all_host_field_invalids(cx);
        self.last_invalid_host_field = located;
        self.host_editor_controls.revealed.set(None);
        if let Some(which) = located {
            if let Some(tab) = HostEditorTab::for_problem(which) {
                self.open_host_section(tab);
            }
            self.set_host_field_invalid(which, true, cx);
            let entity = match which {
                Ok(field) => self.host_fields.as_ref().map(|fields| fields.get(field)),
                Err(field) => self
                    .host_connection_fields
                    .as_ref()
                    .map(|fields| fields.get(field)),
            };
            self.field_focus_pending = entity.map(|field| field.read(cx).focus_handle().clone());
        } else if let Some(refused) = draft.automation_problem() {
            self.show_automation_problem(&refused, &reason, cx);
        }
        self.hosts.set_message(reason, true);
        cx.notify();
    }

    /// [`Self::show_host_refusal`] for the form of another protocol.
    pub(in crate::app::view) fn show_protocol_refusal(
        &mut self,
        draft: &crate::app::hosts::ProtocolDraft,
        problem: &crate::app::hosts::ConnectionProblem,
        cx: &mut Context<Self>,
    ) {
        let field = problem.field();
        self.clear_all_protocol_field_invalids(cx);
        self.host_editor_controls.revealed.set(None);
        // Scripts and triggers have no field: the domain answers for them on the name.
        if field == ConnectionFormField::Name
            && let Some(refused) = draft.automation_problem()
        {
            self.last_invalid_protocol_field = None;
            self.show_automation_problem(&refused, problem.reason(), cx);
            self.hosts.set_message(problem.to_string(), true);
            cx.notify();
            return;
        }
        if let Some(tab) = ConnectionEditorTab::for_field(field) {
            self.connection_editor_tab = tab;
            self.host_editor_controls.advanced_open.set(true);
        }
        self.last_invalid_protocol_field = Some(field);
        self.set_protocol_field_invalid(field, true, cx);
        self.field_focus_pending = self
            .protocol_fields
            .as_ref()
            .and_then(|fields| fields.get(field))
            .map(|field| field.read(cx).focus_handle().clone());
        let label = field.label(self.strings());
        self.hosts.set_message(format!("{label}: {problem}"), true);
        cx.notify();
    }

    /// Unfolds the login scripts and triggers of the open form and puts the keyboard on
    /// the one that was refused.
    fn show_automation_problem(
        &mut self,
        problem: &shellune_core::AutomationProblem,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let scope = if self.host_fields.is_some() {
            self.open_host_section(HostEditorTab::Automation);
            super::super::automation::Scope::Host
        } else {
            self.connection_editor_tab = ConnectionEditorTab::Automation;
            self.host_editor_controls.advanced_open.set(true);
            super::super::automation::Scope::Connection
        };
        use shellune_core::AutomationProblem as Problem;
        let controls = &self.host_editor_controls;
        match problem {
            Problem::EmptyExpect { .. }
            | Problem::ExpectTooLong { .. }
            | Problem::TimeoutOutOfRange { .. }
            | Problem::TooManySteps { .. }
            | Problem::SendTooLong { .. } => &controls.reveal_script,
            _ => &controls.reveal_triggers,
        }
        .set(true);
        let focus = self.reveal_automation_problem(scope, problem, reason, cx);
        self.field_focus_pending = Some(focus);
    }

    /// Before a frame is built: moves the keyboard off a control of the open form that
    /// is not drawn any more - its page was folded, or another choice took its field
    /// away - to one that is.
    pub(in crate::app::view) fn settle_host_form_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ssh = self.host_fields.is_some();
        if (!ssh && self.protocol_fields.is_none())
            || self.host_confirm_discard
            || self.palette.is_some()
        {
            return;
        }
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let owned = self.host_editor_controls.owns(&focused)
            || self
                .host_fields
                .as_ref()
                .is_some_and(|fields| fields.owns_focus(&focused, cx))
            || self
                .host_connection_fields
                .as_ref()
                .is_some_and(|fields| fields.owns_focus(&focused, cx))
            || self
                .protocol_fields
                .as_ref()
                .is_some_and(|fields| fields.owns_focus(&focused, cx));
        if !owned {
            return;
        }
        let stops = if ssh {
            self.host_dialog_tab_stops()
        } else {
            self.protocol_dialog_tab_stops()
        };
        if !stops.iter().any(|stop| stop.handle(cx) == focused) {
            let controls = &self.host_editor_controls;
            window.focus(if ssh {
                &controls.methods
            } else {
                &controls.advanced
            });
        }
    }

    pub(super) fn toggle_connection_remember(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.hosts.protocol_draft_mut() {
            draft.set_remember(!draft.remember());
            self.mark_host_draft_dirty();
            cx.notify();
        }
    }

    pub(super) fn toggle_key_passphrase(&mut self, cx: &mut Context<Self>) {
        let encrypted = self
            .hosts
            .draft()
            .is_some_and(|draft| draft.auth().needs_passphrase());
        self.set_host_auth(
            if encrypted {
                AuthMethodKind::KeyFile
            } else {
                AuthMethodKind::EncryptedKeyFile
            },
            cx,
        );
    }

    pub(super) fn host_editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let controls = &self.host_editor_controls;
        if self.host_confirm_discard {
            if event.keystroke.key == "escape" {
                return;
            }
            cx.stop_propagation();
            match StopKey::of(event) {
                Some(StopKey::Choose) if !event.is_held => {
                    if controls.discard.replace(false) {
                        if self.host_fields.is_some() {
                            self.close_host_editor(cx);
                        } else {
                            self.close_connection_editor(cx);
                        }
                    } else {
                        self.host_confirm_discard = false;
                    }
                }
                Some(StopKey::Tab { .. }) => controls.discard.set(!controls.discard.get()),
                Some(StopKey::Next | StopKey::Last) => controls.discard.set(true),
                Some(StopKey::Previous | StopKey::First) => controls.discard.set(false),
                _ => {}
            }
            cx.notify();
            return;
        }
        let ssh = self.host_fields.is_some();
        if self.method_menu_key(MethodForm::Host, event, window, cx) {
            return;
        }
        let controls = &self.host_editor_controls;
        if event.keystroke.key == "enter"
            && event.keystroke.modifiers.number_of_modifiers() == 1
            && event.keystroke.modifiers.secondary()
        {
            cx.stop_propagation();
            if !event.is_held {
                self.host_editor_action(ssh, 3, cx);
            }
            return;
        }
        let Some(key) = StopKey::of(event) else {
            return;
        };
        let Some(handle) = [
            &controls.protocols,
            &controls.tabs,
            &controls.advanced,
            &controls.methods,
            &controls.remember,
            &controls.passphrase,
            &controls.actions,
        ]
        .into_iter()
        .find(|h| h.is_focused(window)) else {
            return;
        };
        cx.stop_propagation();
        if let StopKey::Tab { back } = key {
            let stops = if ssh {
                self.host_dialog_tab_stops()
            } else {
                self.protocol_dialog_tab_stops()
            };
            if let Some(index) = stops.iter().position(|stop| stop.is_control(handle)) {
                TabStop::step(&stops, index, back, window, cx);
            }
            cx.notify();
            return;
        }
        if key == StopKey::Choose && event.is_held {
            return;
        }
        let protocol = self
            .hosts
            .protocol_draft()
            .map_or(ProtocolKind::Ssh, |d| d.protocol());
        if handle == &controls.tabs {
            if ssh {
                let tabs = HostEditorTab::ALL;
                let at = tabs
                    .iter()
                    .position(|tab| *tab == self.host_editor_tab)
                    .unwrap_or_default();
                self.choose_host_section(tabs[key.moved(at, tabs.len())], cx);
            } else {
                let tabs = ConnectionEditorTab::for_protocol(protocol);
                let at = tabs
                    .iter()
                    .position(|tab| *tab == self.connection_editor_tab)
                    .unwrap_or_default();
                self.choose_connection_section(tabs[key.moved(at, tabs.len())], cx);
            }
        } else if handle == &controls.protocols {
            let choices = ProtocolKind::ALL;
            let at = controls.protocol_cursor.get().unwrap_or_else(|| {
                choices
                    .iter()
                    .position(|&p| p == protocol)
                    .unwrap_or_default()
            });
            if key == StopKey::Choose {
                self.choose_host_protocol(choices[at], cx);
            } else {
                controls
                    .protocol_cursor
                    .set(Some(key.moved(at, choices.len())));
            }
        } else if handle == &controls.methods {
            if matches!(key, StopKey::Choose | StopKey::Next | StopKey::Previous) {
                self.toggle_method_menu(MethodForm::Host, window, cx);
            }
        } else if handle == &controls.advanced {
            if key == StopKey::Choose {
                self.toggle_host_advanced(cx);
            }
        } else if handle == &controls.actions {
            let at = controls.action_cursor.get().unwrap_or(SAVE_ACTION);
            if key == StopKey::Choose {
                self.host_editor_action(ssh, at, cx);
            } else {
                controls
                    .action_cursor
                    .set(Some(key.moved(at, ACTION_COUNT)));
            }
        } else if key == StopKey::Choose {
            if handle == &controls.passphrase {
                self.toggle_key_passphrase(cx);
            } else if ssh {
                self.toggle_remember(cx);
            } else {
                self.toggle_connection_remember(cx);
            }
        }
        cx.notify();
    }

    /// Each segmented setting is one stop. Arrows only preview a change.
    /// Mouse and keyboard commit through the same typed setter.
    pub(super) fn host_switch<T: Copy + Eq + 'static, const N: usize>(
        &self,
        switch: HostSwitch,
        value: T,
        choices: [(T, &'static str, impl Into<SharedString>); N],
        window: &Window,
        cx: &mut Context<Self>,
        select: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static,
    ) -> Div {
        let controls = &self.host_editor_controls;
        let focus = &controls.switches[switch as usize];
        let focused = focus.is_focused(window);
        let pointed = controls.switch_cursor.get().filter(|(id, _)| *id == switch);
        if !focused && pointed.is_some() {
            controls.switch_cursor.set(None);
        }
        let values = choices.each_ref().map(|(v, _, _)| *v);
        let at = pointed.map_or_else(
            || values.iter().position(|v| *v == value).unwrap_or_default(),
            |(_, at)| at,
        );
        let metrics = self.metrics();
        let anchor = focus.clone();
        let choices = choices.map(|(value, id, label)| (value, id, label.into()));
        let labels = choices
            .iter()
            .map(|(_, _, label): &(T, &'static str, SharedString)| label.as_ref());
        let mut row = components::segmented_in(self.host_form_width(), labels, metrics)
            .relative()
            .track_focus(focus)
            .on_mouse_down(
                gpui::MouseButton::Left,
                self.hold_host_focus(HostFocus::Switch(switch)),
            )
            .debug_selector(move || switch.selector().to_owned())
            .child(
                self.host_anchor(HostFocus::Switch(switch), move |window, _| {
                    anchor.is_focused(window)
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let Some(key) = StopKey::of(event) else {
                    return;
                };
                cx.stop_propagation();
                let controls = &this.host_editor_controls;
                match key {
                    StopKey::Tab { back } => {
                        let stops = this.host_dialog_tab_stops();
                        let handle = &controls.switches[switch as usize];
                        if let Some(index) = stops.iter().position(|s| s.is_control(handle)) {
                            TabStop::step(&stops, index, back, window, cx);
                        }
                    }
                    StopKey::Choose if !event.is_held => {
                        controls.switch_cursor.set(None);
                        select(this, values[at], cx);
                    }
                    StopKey::Choose => {}
                    moving => controls
                        .switch_cursor
                        .set(Some((switch, moving.moved(at, N)))),
                }
                cx.notify();
            }));
        for (index, (choice, id, label)) in choices.into_iter().enumerate() {
            let selector = format!("{}.{id}", switch.selector());
            row = row.child(
                components::segment(label, choice == value, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .when(focused && at == index, |item| {
                        item.border_color(theme::swatch(palette::ACCENT))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let controls = &this.host_editor_controls;
                        controls.switch_cursor.set(None);
                        window.focus(&controls.switches[switch as usize]);
                        select(this, choice, cx);
                        cx.notify();
                    })),
            );
        }
        row
    }

    /// Reveal a field once on focus. Subsequent manual scrolling stays put.
    pub(super) fn host_field_anchor(&self, field: &Entity<TextField>) -> impl IntoElement + use<> {
        let field = field.clone();
        self.host_anchor(HostFocus::Field(field.entity_id()), move |window, cx| {
            field.read(cx).focus_handle().is_focused(window)
        })
    }

    /// [`Self::host_field_anchor`] for a control of the form that is not a field.
    pub(super) fn host_control_anchor(
        &self,
        name: &'static str,
        control: &FocusHandle,
    ) -> impl IntoElement + use<> {
        let control = control.clone();
        self.host_anchor(HostFocus::Control(name), move |window, _| {
            control.is_focused(window)
        })
    }

    /// Scrolls the form so the part this stands in starts at the top, once after it was
    /// `wanted`: Advanced when it is unfolded or turned to another page, a list when it
    /// was refused.
    pub(super) fn host_reveal(&self, wanted: &Rc<Cell<bool>>) -> impl IntoElement + use<> {
        let wanted = wanted.clone();
        let open = self.host_editor_controls.advanced_open.get();
        let scroll = self.host_body_scroll.clone();
        canvas(
            move |bounds, window, cx| {
                if !wanted.replace(false) || !open {
                    return;
                }
                let mut offset = scroll.offset();
                let lowest = -scroll.max_offset().height.max(px(0.));
                // The keyboard's field may have moved the form in this very frame, so the
                // distance is taken from the offset these bounds were laid out at.
                let drawn = window.element_offset().y;
                let y = (drawn + scroll.bounds().top() - bounds.top()).clamp(lowest, px(0.));
                if y != offset.y {
                    offset.y = y;
                    scroll.set_offset(offset);
                    // The new offset is drawn by the next frame.
                    let shell = window.current_view();
                    cx.defer(move |cx| cx.notify(shell));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// For the press on a control that is only partly on screen: the form stays where it
    /// is, or the control would move from under the pointer before it is released.
    pub(in crate::app::view) fn hold_host_control(
        &self,
        name: &'static str,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
        self.hold_host_focus(HostFocus::Control(name))
    }

    fn hold_host_focus(
        &self,
        id: HostFocus,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
        let revealed = self.host_editor_controls.revealed.clone();
        move |_, _, _| revealed.set(Some(id))
    }

    fn host_anchor<F: Fn(&Window, &App) -> bool + 'static>(
        &self,
        id: HostFocus,
        focused: F,
    ) -> impl IntoElement + use<F> {
        let revealed = self.host_editor_controls.revealed.clone();
        let scroll = self.host_body_scroll.clone();
        let above = self.metrics().control_height();
        let below = self.metrics().space(spacing::TIGHT);
        canvas(
            move |bounds, window, cx| {
                if !focused(window, cx) {
                    if revealed.get() == Some(id) {
                        revealed.set(None);
                    }
                    return;
                }
                let view = scroll.bounds();
                if view.size.height <= px(0.) || revealed.replace(Some(id)) == Some(id) {
                    return;
                }
                let mut offset = scroll.offset();
                if bounds.top() < view.top() {
                    offset.y += view.top() - bounds.top() + above;
                } else if bounds.bottom() > view.bottom() {
                    offset.y -= bounds.bottom() - view.bottom() + below;
                } else {
                    return;
                }
                offset.y = offset
                    .y
                    .clamp(-scroll.max_offset().height.max(px(0.)), px(0.));
                scroll.set_offset(offset);
                // The new offset is drawn by the next frame.
                let shell = window.current_view();
                cx.defer(move |cx| cx.notify(shell));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }
}

pub(super) const SAVE_ACTION: usize = 2;
const ACTION_COUNT: usize = 4;

impl ShelluneView {
    pub(super) fn host_editor_action(&mut self, ssh: bool, index: usize, cx: &mut Context<Self>) {
        // Validation can shrink the body and move a still-focused field off-screen.
        // A new attempt should reveal it again even when the field has not changed.
        self.host_editor_controls.revealed.set(None);
        match index {
            0 if self
                .host_test_state
                .as_ref()
                .is_some_and(|test| test.outcome == HostTestOutcome::Running) =>
            {
                self.cancel_host_connection_test_with_status(cx);
            }
            0 => self.start_host_connection_test(ssh, cx),
            1 if ssh => self.request_close_host_editor(cx),
            1 => self.request_close_connection_editor(cx),
            SAVE_ACTION if ssh => {
                let _ = self.save_host(cx);
            }
            SAVE_ACTION => {
                let _ = self.save_connection(cx);
            }
            3 if ssh => self.save_and_connect(cx),
            3 => self.save_and_connect_connection(cx),
            _ => {}
        }
    }
}
