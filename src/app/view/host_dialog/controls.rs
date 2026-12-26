//! Keyboard navigation within a host dialog. Arrows can inspect protocols and
//! authentication methods without replacing the draft or changing credentials.

use super::*;

pub(super) const HOST_METHODS: [MethodChoice; 5] = [
    MethodChoice::Auto,
    MethodChoice::Password,
    MethodChoice::KeyFile,
    MethodChoice::Agent,
    MethodChoice::ManagedKey,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app::view) enum HostSwitch {
    Profile,
    Agent,
    X11,
    Keepalive,
    Reconnect,
    Transfer,
    Integration,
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
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostFocus {
    Field(gpui::EntityId),
    Switch(HostSwitch),
}

pub(in crate::app::view) struct HostEditorControls {
    pub(super) protocols: FocusHandle,
    pub(super) tabs: FocusHandle,
    pub(in crate::app::view) methods: FocusHandle,
    pub(in crate::app::view) passphrase: FocusHandle,
    pub(in crate::app::view) remember: FocusHandle,
    pub(in crate::app::view) actions: FocusHandle,
    pub(super) protocol_cursor: Cell<Option<usize>>,
    pub(super) method_cursor: Cell<Option<usize>>,
    pub(super) action_cursor: Cell<Option<usize>>,
    pub(super) discard: Cell<bool>,
    pub(super) diagnostics: ScrollHandle,
    switches: [FocusHandle; 7],
    switch_cursor: Cell<Option<(HostSwitch, usize)>>,
    revealed: Rc<Cell<Option<HostFocus>>>,
}

impl HostEditorControls {
    pub(in crate::app::view) fn new(cx: &mut App) -> Self {
        Self {
            protocols: cx.focus_handle(),
            tabs: cx.focus_handle(),
            methods: cx.focus_handle(),
            passphrase: cx.focus_handle(),
            remember: cx.focus_handle(),
            actions: cx.focus_handle(),
            protocol_cursor: Cell::new(None),
            method_cursor: Cell::new(None),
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

    pub(in crate::app::view) fn navigation(&self, creating: bool) -> Vec<TabStop> {
        let mut stops = Vec::new();
        if creating {
            stops.push(TabStop::Control(self.protocols.clone()));
        }
        stops.push(TabStop::Control(self.tabs.clone()));
        stops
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
            self.switch_form_protocol(protocol, cx);
        }
        self.host_editor_controls.protocol_cursor.set(None);
    }

    pub(super) fn choose_host_method(&mut self, choice: MethodChoice, cx: &mut Context<Self>) {
        self.host_editor_controls.method_cursor.set(None);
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
        self.host_body_scroll.set_offset(gpui::Point::default());
        self.host_editor_controls.method_cursor.set(None);
        self.host_editor_controls.switch_cursor.set(None);
        self.host_editor_controls.revealed.set(None);
        cx.notify();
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
            let Some(draft) = self.hosts.draft() else {
                return;
            };
            let at = controls
                .method_cursor
                .get()
                .unwrap_or_else(|| method_index(draft.auth()));
            if key == StopKey::Choose {
                self.choose_host_method(HOST_METHODS[at], cx);
            } else {
                controls
                    .method_cursor
                    .set(Some(key.moved(at, HOST_METHODS.len())));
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
        let mut row = components::segmented(metrics)
            .relative()
            .track_focus(focus)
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
                window.refresh();
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }
}

pub(super) fn method_index(auth: AuthMethodKind) -> usize {
    HOST_METHODS
        .iter()
        .position(|choice| {
            choice.kind() == auth || (*choice == MethodChoice::KeyFile && auth.needs_key_path())
        })
        .unwrap_or_default()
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
