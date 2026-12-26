//! The action list scrolls independently of its search, scopes and restore action.

use super::*;
use crate::app::components::Variant;
use crate::app::copy::workbench_ux::workbench_ux_for;

impl ShelluneView {
    pub(super) fn settings_shortcuts_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let words = workbench_ux_for(self.workspace.locale());
        let active = self.settings_nav.changed_only;
        let matches = self
            .key_rows_indexed_for(self.keys_search.read(cx).text())
            .len();
        let changed = components::segment(words.shortcuts_changed, active, metrics)
            .id("settings.keys.changed")
            .debug_selector(|| "settings.keys.changed".to_owned())
            .border_1()
            .border_color(theme::swatch(if active {
                palette::ACCENT
            } else {
                palette::BORDER
            }))
            .when(active, |button| {
                button
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            })
            .whitespace_nowrap()
            .h(metrics.control_height())
            .on_click(cx.listener(|view, _, window, cx| {
                view.settings_nav.changed_only = !view.settings_nav.changed_only;
                view.restart_shortcut_results();
                window.focus(view.destination_focus(Destination::Settings));
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .pt(metrics.space(spacing::BASE))
            .pr(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "settings.keys.toolbar".to_owned())
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "settings.keys.search".to_owned())
                            .child(self.keys_search.clone()),
                    )
                    .child(changed),
            )
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .child(self.settings_keys_scope(cx).flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "settings.keys.matches".to_owned())
                            .child(copy::fill_count(words.shortcuts_matches, matches)),
                    ),
            )
    }

    pub(super) fn settings_keys_footer(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux_for(self.workspace.locale());
        let count = self.keymap.custom_count();
        let state = if count > 0 {
            components::ControlState::Resting
        } else {
            components::ControlState::Disabled
        };
        div()
            .flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .pr(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::SNUG))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.settings_keys_hint),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "settings.keys.count".to_owned())
                    .child(ux.keys_custom_summary.replace("{}", &count.to_string())),
            )
            .child(
                components::compact_button_with_state(
                    ux.keys_reset_all,
                    Variant::Secondary,
                    state,
                    metrics,
                )
                .id("settings.keys.reset_all")
                .debug_selector(|| "settings.keys.reset_all".to_owned())
                .when(count > 0, |button| {
                    button.on_click(cx.listener(|view, _, _, cx| {
                        view.reset_keys_revision = Some(view.keymap_revision);
                        cx.notify();
                    }))
                }),
            )
    }

    pub(super) fn settings_keys_empty(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .items_center()
            .justify_center()
            .py(metrics.space(spacing::LOOSE))
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .debug_selector(|| "settings.keys.empty".to_owned())
            .child(copy::ux_for(locale).keys_no_match)
            .child(
                components::compact_button(
                    workbench_ux_for(locale).shortcuts_clear,
                    Variant::Secondary,
                    metrics,
                )
                .id("settings.keys.clear")
                .debug_selector(|| "settings.keys.clear".to_owned())
                .on_click(cx.listener(|view, _, window, cx| view.show_key_action("", window, cx))),
            )
    }

    pub(super) fn settings_conflict_choices(
        &self,
        actions: [&'static str; 2],
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let mut choices = div()
            .flex()
            .flex_wrap()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::BASE))
            .pb(metrics.space(spacing::SNUG));
        for action in actions {
            let Some(spec) = keymap::action(action) else {
                continue;
            };
            let id = format!("settings.keys.conflict.{action}");
            choices = choices.child(
                components::compact_button(spec.name(locale), Variant::Secondary, metrics)
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.show_key_action(action, window, cx)
                    })),
            );
        }
        choices
    }

    pub(in crate::app::view) fn show_key_action(
        &mut self,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_nav.scope = None;
        self.settings_nav.changed_only = false;
        self.keys_search.update(cx, |field, cx| {
            field.set_text(action, cx);
            field.select_all(cx);
        });
        self.restart_shortcut_results();
        window.focus(self.keys_search.read(cx).focus_handle());
        cx.notify();
    }

    pub(in crate::app::view) fn show_all_shortcut_states(&mut self) {
        self.settings_nav.changed_only = false;
        self.restart_shortcut_results();
    }

    pub(in crate::app::view) fn restart_shortcut_results(&mut self) {
        self.keys_selected = 0;
        self.keys_control = 0;
        self.settings_keys_virtual.borrow_mut().reveal = None;
        if self.settings_nav.category == Category::Keys {
            self.settings_nav.nav_focus = false;
            self.settings_reveal(Category::Keys);
        }
    }

    pub(super) fn shortcut_page_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers.shift || self.has_blocking_modal(cx) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let field = self.keys_search.read(cx);
        if key == "tab" && !field.focus_handle().is_focused(window) {
            window.focus(field.focus_handle());
            return true;
        }
        if !matches!(key, "home" | "end" | "pageup" | "pagedown")
            || field.focus_handle().is_focused(window)
        {
            return false;
        }
        let Some(last) = self.key_rows(cx).len().checked_sub(1) else {
            return true;
        };
        let row = self.settings_keys_virtual.borrow().default_height;
        let page = (self.settings_scroll.bounds().size.height / row)
            .floor()
            .max(1.) as usize;
        self.keys_selected = match key {
            "home" => 0,
            "end" => last,
            "pageup" => self.keys_selected.saturating_sub(page).min(last),
            _ => (self.keys_selected + page).min(last),
        };
        self.keys_control = 0;
        self.settings_keys_virtual.borrow_mut().reveal = Some(self.keys_selected);
        window.focus(self.destination_focus(Destination::Settings));
        cx.notify();
        true
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    pub(crate) fn capture_shortcut_review(
        &mut self,
        conflict: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if conflict {
            let key = self
                .keymap
                .keystroke("tab.close")
                .ok_or("No close shortcut")?;
            let problem = self
                .keymap
                .problem_with("nav.settings", key)
                .ok_or("Expected conflict")?;
            self.keys_capture_start("nav.settings", cx);
            if let Some(capture) = &mut self.key_capture {
                capture.problem = Some(problem);
            }
        } else {
            for action in ["nav.hosts", "nav.settings", "terminal.copy"] {
                self.keymap.unbind(action);
            }
            self.reset_keys_revision = Some(self.keymap_revision);
        }
        cx.notify();
        Ok(())
    }
}
