//! Review every override before restoring the full shortcut map.

use super::*;

impl ShelluneView {
    pub(in crate::app::view) fn reset_keymap_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let subject @ Target::ResetShortcuts(_) = self.confirmation_target()? else {
            return None;
        };
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let words = copy::ux_for(locale);
        let ux = copy::workbench_ux::workbench_ux_for(locale);
        let (header, subtitle) = self.modal_header(
            Some(Icon::Refresh),
            ux.shortcuts_reset_title.to_owned(),
            Some(copy::fill_count(
                ux.shortcuts_reset_body,
                self.keymap.custom_count(),
            )),
            "settings.keys.reset.close",
            cx,
            move |view, cx| view.cancel_question(subject, cx),
        );
        let mut table = components::settings_surface_card(metrics)
            .p(px(0.))
            .gap(px(0.))
            .overflow_hidden();
        let binding = |label: String| {
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(label)
        };
        let display = |keys: &[String]| {
            if keys.is_empty() {
                return words.keys_unbound.to_owned();
            }
            keys.iter()
                .map(|key| keymap::keystroke_label(key, self.keymap.platform()))
                .collect::<Vec<_>>()
                .join("  ")
        };
        let row = || {
            div()
                .flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(metrics.space(spacing::SNUG))
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::SNUG))
        };
        table = table.child(
            row()
                .bg(theme::swatch(palette::CHROME))
                .child(div().flex_1())
                .child(binding(ux.shortcuts_current.into()))
                .child(binding(ux.shortcuts_default.into())),
        );
        for (index, spec) in keymap::ACTIONS.iter().enumerate() {
            if self.keymap.is_default_at(index) {
                continue;
            }
            table = table.child(
                row()
                    .debug_selector(move || format!("settings.keys.reset.row.{}", spec.id))
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .child(spec.name(locale)),
                    )
                    .child(binding(display(self.keymap.keystrokes(spec.id))))
                    .child(binding(display(
                        &spec.default_keystrokes(self.keymap.platform()),
                    ))),
            );
        }
        let body = div()
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::BASE))
            .child(table);
        Some(self.modal_with(
            window,
            subject.prefix(),
            640.,
            shell::ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(self.confirmation_footer(
                    subject,
                    words.keys_capture_cancel,
                    words.keys_reset_all,
                    cx,
                )),
            },
            components::ModalBehaviour {
                scroll: Some(self.confirmation.scroll.clone()),
                ..Default::default()
            },
        ))
    }
}
