//! Keyboard ownership for destructive two-button questions. The safe choice
//! receives focus for each new subject, even when dialogs replace one another.
use super::close::CloseScope;
use super::*;
use crate::app::scrollbar;
use gpui::{App, KeyUpEvent, KeyboardButton, ScrollHandle, WeakFocusHandle};

mod hosts;
mod shortcuts;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Close(CloseScope),
    Host(HostId),
    Selection(usize),
    ResetShortcuts(u64),
}

impl Target {
    fn prefix(self) -> &'static str {
        match self {
            Self::Close(CloseScope::Application) => "app.close",
            Self::Close(CloseScope::Session(_)) => "session.close",
            Self::Close(CloseScope::LockedTabs) => "tab.locked.close",
            Self::Close(CloseScope::RestoreWindows) => "startup.restore",
            Self::Host(_) => "hosts.confirm",
            Self::Selection(_) => "hosts.batch_confirm",
            Self::ResetShortcuts(_) => "settings.keys.reset",
        }
    }
}

pub(super) struct Controls {
    scope: Option<Target>,
    actions: [FocusHandle; 2],
    restore: Option<WeakFocusHandle>,
    pub(super) scroll: ScrollHandle,
    list: UniformListScrollHandle,
    armed: Option<(KeyboardButton, Target, bool)>,
}

fn activation_key(key: &str) -> Option<KeyboardButton> {
    match key {
        "enter" => Some(KeyboardButton::Enter),
        "space" => Some(KeyboardButton::Space),
        _ => None,
    }
}

impl Controls {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            scope: None,
            actions: std::array::from_fn(|_| cx.focus_handle()),
            restore: None,
            scroll: ScrollHandle::new(),
            list: UniformListScrollHandle::new(),
            armed: None,
        }
    }
}

impl ShelluneView {
    fn confirmation_target(&self) -> Option<Target> {
        if let Some(scope) = self.close_scope() {
            return Some(Target::Close(scope));
        }
        if let Some(revision) = self.reset_keys_revision
            && revision == self.keymap_revision
            && self.workspace.destination() == Destination::Settings
            && !self.layer_above_telnet_open()
            && self.chat_models.is_none()
            && self.paste_watch.is_none()
        {
            return Some(Target::ResetShortcuts(revision));
        }
        // A sync conflict, vault unlock or another layer above a pending host
        // deletion must receive its own keys. A close review sits above them all.
        let target = if self.hosts.is_asking_batch_delete() {
            Target::Selection(self.hosts.selected_count())
        } else {
            Target::Host(self.hosts.pending_delete()?)
        };
        (self.home_shown()
            && !self.telnet_question_open()
            && !self.layer_above_telnet_open()
            && self.chat_models.is_none()
            && self.paste_watch.is_none())
        .then_some(target)
    }

    pub(super) fn confirmation_open(&self) -> bool {
        self.confirmation_target().is_some()
    }

    pub(super) fn settle_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing_app {
            self.closing_edits = self.exit_drafts(cx);
            if !self.app_close_question_active() {
                // A transfer can finish while the question is open. Do not
                // resurrect the stale close request when a new task starts.
                self.cancel_close_app(cx);
            }
        }
        if let Some(id) = self.closing
            && !self.close_needs_confirmation(id)
        {
            self.cancel_close_session(cx);
        }
        if let Some(id) = self.hosts.pending_delete()
            && !self.book.contains_connection(id)
        {
            self.cancel_delete_host(cx);
        }
        if self.reset_keys_revision.is_some_and(|revision| {
            revision != self.keymap_revision
                || self.workspace.destination() != Destination::Settings
        }) {
            self.reset_keys_revision = None;
        }
        let next = self.confirmation_target();
        let changed = self.confirmation.scope != next;
        let on_action = self
            .confirmation
            .actions
            .iter()
            .any(|f| f.is_focused(window));
        if changed {
            if self.confirmation.scope.is_none() {
                self.confirmation.restore = window.focused(cx).map(|f| f.downgrade());
            }
            self.confirmation.scope = next;
            self.confirmation.list = UniformListScrollHandle::new();
            self.confirmation.scroll = if matches!(next, Some(Target::Selection(_))) {
                self.confirmation.list.0.borrow().base_handle.clone()
            } else {
                ScrollHandle::new()
            };
        }
        if next.is_some() {
            // Re-arm the safe choice for each session in a bulk close.
            if (changed || !on_action) && self.mcp_focused_banner_stop_with_cx(window, cx).is_none()
            {
                window.focus(&self.confirmation.actions[0]);
            }
        } else if changed {
            let restore = self.confirmation.restore.take().and_then(|w| w.upgrade());
            if on_action || window.focused(cx).is_none() {
                if let Some(focus) = restore
                    && self
                        .session_of_work_focus(&focus)
                        .is_none_or(|id| self.active == Some(id))
                {
                    window.focus(&focus);
                } else {
                    self.restore_focus(window, cx);
                }
            }
        }
    }

    pub(super) fn confirmation_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.is_held {
            self.confirmation.armed = None;
        }
        let Some(scope) = self.confirmation_target() else {
            return false;
        };
        let key = &event.keystroke;
        let m = key.modifiers;
        if m.alt || m.platform || m.control || (m.shift && key.key != "tab") {
            return true;
        }
        let actions = &self.confirmation.actions;
        let confirm = actions[1].is_focused(window);
        match key.key.as_str() {
            "tab" => window.focus(&actions[usize::from(!confirm)]),
            "left" => window.focus(&actions[0]),
            "right" => window.focus(&actions[1]),
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scrollbar::scroll_by_key(
                    self.metrics().control_height(),
                    &self.confirmation.scroll,
                    &key.key,
                    window,
                );
            }
            "escape" if !event.is_held => {
                self.cancel_question(scope, cx);
                return true;
            }
            key if !event.is_held && self.confirmation.scope == Some(scope) => {
                self.confirmation.armed = activation_key(key).map(|key| (key, scope, confirm));
                return true;
            }
            _ => return true,
        }
        cx.notify();
        true
    }

    // GPUI dispatches a click on key-up to the *currently* focused button.
    // Pair the release with the exact choice that received key-down. An older
    // key can't accept a newly opened question, including the next tab in a queue.
    pub(super) fn confirmation_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = activation_key(&event.keystroke.key) else {
            return;
        };
        let armed = self.confirmation.armed.take();
        let scope = self.confirmation_target();
        if armed.is_none()
            && (scope.is_none() || self.mcp_focused_banner_stop_with_cx(window, cx).is_some())
        {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        let Some((pressed, subject, confirm)) = armed else {
            return;
        };
        if pressed != key
            || event.keystroke.modifiers.number_of_modifiers() != 0
            || scope != Some(subject)
            || !self.confirmation.actions[usize::from(confirm)].is_focused(window)
        {
            return;
        }
        self.answer_question(subject, confirm, window, cx);
    }

    fn cancel_question(&mut self, subject: Target, cx: &mut Context<Self>) {
        match subject {
            Target::Close(CloseScope::Application) => self.cancel_close_app(cx),
            Target::Close(CloseScope::Session(_)) => self.cancel_close_session(cx),
            Target::Close(CloseScope::LockedTabs) => self.cancel_locked_tabs_close(cx),
            Target::Close(CloseScope::RestoreWindows) => self.discard_restore_windows(cx),
            Target::Host(_) => self.cancel_delete_host(cx),
            Target::Selection(_) => self.cancel_batch_delete_hosts(cx),
            Target::ResetShortcuts(_) => {
                self.reset_keys_revision = None;
                cx.notify();
            }
        }
    }

    fn answer_question(
        &mut self,
        subject: Target,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.confirmation_target() != Some(subject) {
            return;
        }
        if !confirm {
            self.cancel_question(subject, cx);
            return;
        }
        match subject {
            Target::Close(CloseScope::Application) => self.confirm_close_app(window, cx),
            Target::Close(CloseScope::Session(_)) => self.confirm_close_session(cx),
            Target::Close(CloseScope::LockedTabs) => self.confirm_locked_tabs_close(cx),
            Target::Close(CloseScope::RestoreWindows) => self.confirm_restore_windows(cx),
            Target::Host(_) => self.confirm_delete_host(cx),
            Target::Selection(_) => self.confirm_batch_delete_hosts(cx),
            Target::ResetShortcuts(_) => self.keys_reset_all(cx),
        }
    }

    pub(super) fn confirmation_footer(
        &self,
        subject: Target,
        cancel: &'static str,
        confirm: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let prefix = subject.prefix();
        let active = self.confirmation.scope == Some(subject);
        let positive = if matches!(subject, Target::Close(_) | Target::ResetShortcuts(_)) {
            "confirm"
        } else {
            "delete"
        };
        let mut footer = components::modal_footer(metrics);
        for (i, (key, text, variant)) in [
            ("cancel", cancel, Variant::Soft),
            (positive, confirm, Variant::Destructive),
        ]
        .into_iter()
        .enumerate()
        {
            let button = components::dialog_button(text, variant, metrics)
                .id(SharedString::from(format!("{prefix}.{key}")))
                .debug_selector(move || format!("{prefix}.{key}"))
                .h(metrics.control_height())
                .when(active, |button| {
                    button
                        .track_focus(&self.confirmation.actions[i])
                        .focus(files_focus_ring)
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.answer_question(subject, i == 1, window, cx);
                }));
            footer = footer.child(button);
        }
        footer
    }
}
