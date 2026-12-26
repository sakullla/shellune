//! Keyboard navigation follows the controls that actually rendered, including
//! conditional transport inputs, secret rows and expanded tools.

use super::*;
use gpui::{FocusHandle, KeyDownEvent, Stateful};

impl ShelluneView {
    pub(super) fn ext_mcp_focus(&self, selector: impl Into<SharedString>) {
        self.ext_mcp.focus.borrow_mut().pending = Some(selector.into());
    }

    /// Registers one visible control. Reuse its handle while it stays on screen.
    fn ext_mcp_track(
        &self,
        selector: SharedString,
        field: Option<&Entity<TextField>>,
        element: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut focus = self.ext_mcp.focus.borrow_mut();
        let handle = field
            .map(|field| field.read(cx).focus_handle().clone())
            .or_else(|| self.settings_target_focus(&selector))
            .or_else(|| focus.previous.remove(&selector))
            .unwrap_or_else(|| cx.focus_handle());
        focus.order.push((selector.clone(), handle.clone()));
        let pending = focus.pending.as_ref() == Some(&selector);
        if pending {
            focus.pending = None;
        }
        drop(focus);
        let element =
            element
                .debug_selector(move || selector.to_string())
                .when(field.is_none(), |element| {
                    element
                        .track_focus(&handle)
                        .focus(super::super::files_focus_ring)
                });
        if !pending {
            return element;
        }
        element
            .relative()
            .child(self.mcp_scroll_target(self.settings_scroll.clone(), Some(handle)))
    }

    pub(super) fn ext_mcp_control(
        &self,
        selector: impl Into<SharedString>,
        element: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selector = selector.into();
        self.ext_mcp_track(selector.clone(), None, element, cx)
            .id(selector)
    }

    pub(super) fn ext_mcp_field(
        &self,
        selector: impl Into<SharedString>,
        field: &Entity<TextField>,
        cx: &mut Context<Self>,
    ) -> Div {
        let selector = selector.into();
        let invalid = self
            .ext_mcp
            .editor
            .as_ref()
            .and_then(|editor| editor.invalid_field.as_ref())
            .filter(|(id, _)| id == &selector);
        field.update(cx, |field, cx| field.set_invalid(invalid.is_some(), cx));
        let metrics = self.metrics();
        let element = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .child(field.clone())
            .when_some(invalid, |el, (_, message)| {
                el.child(
                    div()
                        .pt(metrics.space(spacing::HALF))
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .debug_selector(|| "settings.ext_mcp.editor.problem".to_owned())
                        .child(message.clone()),
                )
            });
        self.ext_mcp_track(selector, Some(field), element, cx)
    }

    pub(in crate::app::view) fn ext_mcp_settings_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event.keystroke.key.as_str() {
            "tab" => {
                let mut focus = self.ext_mcp.focus.borrow_mut();
                let count = focus.order.len();
                if count == 0 {
                    return false;
                }
                let current = focus
                    .order
                    .iter()
                    .position(|(_, handle)| handle.is_focused(window));
                let index = if event.keystroke.modifiers.shift {
                    (current.unwrap_or(0) + count - 1) % count
                } else {
                    current.map_or(0, |i| (i + 1) % count)
                };
                let (selector, handle): &(SharedString, FocusHandle) = &focus.order[index];
                window.focus(handle);
                focus.pending = Some(selector.clone());
            }
            "escape" if self.ext_mcp.pending_remove.is_some() => {
                if let Some(id) = self.ext_mcp.pending_remove.take() {
                    self.ext_mcp_return_to_row(id, "remove");
                }
            }
            "escape" if self.ext_mcp.editor.is_some() => self.ext_mcp_cancel_editor(cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn ext_mcp_return_to_row(&self, id: ExternalMcpServerId, action: &str) {
        if let Some(index) = self
            .ext_mcp
            .library
            .servers()
            .iter()
            .position(|server| server.id == id)
        {
            self.ext_mcp_focus(format!("settings.ext_mcp.server.{index}.{action}"));
        }
    }
}
