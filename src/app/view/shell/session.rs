//! Stable destinations on the terminal status bar. Each button operates on
//! its own dock slot, including when two panels are visible together.

use super::*;
use crate::app::copy::workbench_ux::workbench_ux_for;
use crate::app::view::SessionSidePanel;

impl ShelluneView {
    pub(super) fn session_tool_button(
        &self,
        id: &'static str,
        icon: Icon,
        label: &'static str,
        description: &'static str,
        binding: &'static str,
        active: bool,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let tip = match self.keymap.label(binding) {
            Some(key) => format!("{description} ({key})"),
            None => description.to_owned(),
        };
        let ink = theme::swatch(if active {
            palette::ACCENT_ON_TINT
        } else {
            palette::TEXT_SECONDARY
        });
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(metrics.hit_target())
            .px(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HALF))
            .rounded(metrics.radius_medium())
            .text_size(metrics.caption_size())
            .font_weight(FontWeight::MEDIUM)
            .text_color(ink)
            .cursor_pointer()
            .when(active, |button| {
                button.bg(theme::swatch(palette::ACCENT_TINT))
            })
            .when(!active, |button| {
                button.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            })
            .tooltip(components::tooltip(SharedString::from(tip)))
            .child(icons::icon(icon, metrics.small_icon_size(), ink))
            .child(label)
    }

    fn toggle_session_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.sidebar_approval()
            && (!self.side_panel_tab_drawn(SessionSidePanel::Ai) || id != self.ai_conversation_id())
        {
            self.ai_select_thread(id, cx);
            self.open_ai_panel(cx);
        } else {
            self.toggle_ai_side_panel(cx);
        }
    }

    pub(super) fn session_side_tools(&self, cx: &mut Context<Self>) -> Div {
        let locale = self.workspace.locale();
        let labels = workbench_ux_for(locale);
        let metrics = self.metrics();
        div()
            .debug_selector(|| "session.sidebar".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .when(self.ai_enabled, |row| {
                row.child(
                    self.session_tool_button(
                        "session.sidebar.ai",
                        Icon::Sparkle,
                        labels.session_chat,
                        copy::ai_for(locale).panel_title,
                        "ai.toggle_panel",
                        self.side_panel_tab_drawn(SessionSidePanel::Ai),
                    )
                    .relative()
                    .when(self.sidebar_approval().is_some(), |button| {
                        button.child(notice_badge(
                            Tone::Warning,
                            "session.sidebar.pending",
                            metrics,
                        ))
                    })
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_session_chat(cx))),
                )
            })
            .when(self.notes_enabled, |row| {
                row.child(
                    self.session_tool_button(
                        "session.sidebar.notes",
                        Icon::File,
                        labels.session_notes,
                        copy::notes_for(locale).title,
                        "notes.toggle_panel",
                        self.side_panel_tab_drawn(SessionSidePanel::Notes),
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_notes_side_panel(cx))),
                )
            })
    }
}
