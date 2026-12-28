//! The one-row head of the AI and Notes panels beside a terminal (R6, ADR-7), and the
//! rule that keeps the keyboard in the panel when the control that had it is gone.

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Div, FocusHandle, Window, div};

use super::{SessionSidePanel, ShelluneView};
use crate::app::nav::Destination;
use crate::app::theme::spacing;

/// The panel that has the keyboard, as of the last frame.
pub(super) struct HeldKeyboard {
    panel: SessionSidePanel,
    by: FocusHandle,
}

fn page_of(panel: SessionSidePanel) -> Destination {
    match panel {
        SessionSidePanel::Ai => Destination::Ai,
        SessionSidePanel::Notes => Destination::Notes,
        SessionSidePanel::Monitor => Destination::Monitor,
    }
}

impl ShelluneView {
    /// The head of the AI or Notes panel: `leading` says what is open, `actions` are the
    /// panel's own, then come Expand and Close.
    pub(super) fn side_panel_head(
        &self,
        panel: SessionSidePanel,
        leading: AnyElement,
        actions: AnyElement,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.right_dock_integrated_tabs(cx).is_none() {
            return self.side_panel_header_row(panel, leading, Some(actions), cx);
        }
        // One row for the tools sharing the column and the panel's own title and actions:
        // a narrow column names the tools by their icons (R6).
        let own = div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(self.metrics().space(spacing::HAIRLINE))
            .child(leading)
            .child(actions);
        self.side_panel_header_row(
            panel,
            div().into_any_element(),
            Some(own.flex_1().into_any_element()),
            cx,
        )
    }

    /// Notes, before a frame is built, which of the two panels holds the keyboard. Its
    /// control can be missing from the coming frame: a menu that closes, a button that no
    /// longer applies, the panel's own page changing.
    pub(super) fn side_panel_note_keyboard(&mut self, window: &Window, cx: &App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let held = [SessionSidePanel::Ai, SessionSidePanel::Notes]
            .into_iter()
            .find(|panel| {
                self.destination_focus(page_of(*panel))
                    .contains(&focused, window)
            });
        if let Some(panel) = held {
            self.side_panel_held = Some(HeldKeyboard { panel, by: focused });
        } else if self
            .side_panel_held
            .as_ref()
            .is_some_and(|held| held.by != focused)
        {
            self.side_panel_held = None;
        }
    }

    /// Keeps the keyboard in the AI or Notes panel when the control that had it is gone,
    /// and answers whether it did. Left to the page, the keyboard would go to the
    /// terminal, and the next keys would be typed into the shell. When one of the two took
    /// the other's place the keyboard follows; a closed panel leaves it to the page.
    pub(super) fn side_panel_keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(held) = self.side_panel_held.take() else {
            return false;
        };
        if self.palette.is_some() || self.has_blocking_modal(cx) {
            return false;
        }
        let other = match held.panel {
            SessionSidePanel::Ai => SessionSidePanel::Notes,
            _ => SessionSidePanel::Ai,
        };
        let Some(panel) = [held.panel, other]
            .into_iter()
            .find(|panel| self.side_panel_tab_drawn(*panel))
        else {
            return false;
        };
        // The panel itself has the keyboard until the next frame gives it to the
        // composer, the list or the editor.
        window.focus(self.destination_focus(page_of(panel)));
        if panel == SessionSidePanel::Ai {
            self.focus_ai_prompt_pending = true;
        } else {
            self.notes_take_keyboard();
        }
        cx.notify();
        true
    }

    /// Gives the keyboard, on the next frame, to what the notes panel is showing: the
    /// question it asks, the field last written in, the find bar, or the list.
    pub(super) fn notes_take_keyboard(&mut self) {
        if self.notes_question().is_some() {
            self.focus_notes_panel();
        } else if self.notes_panel.editor.is_some() {
            self.note_mode_focus_pending = true;
        } else if self.notes_panel.find_open {
            self.notes_panel.find_focus_pending = true;
        } else {
            self.notes_panel.list_focus_pending = true;
        }
    }
}
