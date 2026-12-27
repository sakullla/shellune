//! Stable destinations on the terminal status bar. Each button operates on
//! its own dock slot, including when two panels are visible together.

use super::*;
use crate::app::view::SessionSidePanel;

impl ShelluneView {
    /// One icon of the bar under a terminal: every one has the same square target and the
    /// selected fill of the top bar's icons, and its name and shortcut in the tooltip (R2).
    pub(in crate::app::view) fn bottom_bar_icon(
        &self,
        id: &'static str,
        icon: Icon,
        name: &str,
        binding: Option<&str>,
        active: bool,
    ) -> Stateful<Div> {
        let tip = match binding.and_then(|binding| self.keymap.label(binding)) {
            Some(key) => format!("{name} ({key})"),
            None => name.to_owned(),
        };
        self.bar_icon(id, icon, tip, active)
            .size(self.metrics().hit_target())
            .flex_none()
    }

    pub(in crate::app::view) fn toggle_session_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.sidebar_approval()
            && (!self.side_panel_tab_drawn(SessionSidePanel::Ai) || id != self.ai_conversation_id())
        {
            self.ai_select_thread(id, cx);
            self.open_ai_panel(cx);
        } else {
            self.toggle_ai_side_panel(cx);
        }
    }

    pub(super) fn session_ai_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.bottom_bar_icon(
            "session.sidebar.ai",
            Icon::Sparkle,
            copy::ai_for(self.workspace.locale()).panel_title,
            Some("ai.toggle_panel"),
            self.side_panel_tab_drawn(SessionSidePanel::Ai),
        )
        .relative()
        .when(self.sidebar_approval().is_some(), |button| {
            button.child(notice_badge(
                Tone::Warning,
                "session.sidebar.pending",
                self.metrics(),
            ))
        })
        .on_click(cx.listener(|view, _, _, cx| view.toggle_session_chat(cx)))
    }

    pub(super) fn session_notes_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.bottom_bar_icon(
            "session.sidebar.notes",
            Icon::File,
            copy::notes_for(self.workspace.locale()).title,
            Some("notes.toggle_panel"),
            self.side_panel_tab_drawn(SessionSidePanel::Notes),
        )
        .on_click(cx.listener(|view, _, _, cx| view.toggle_notes_side_panel(cx)))
    }
}
