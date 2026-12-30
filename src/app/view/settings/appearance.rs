//! Application appearance mode and linked terminal theme presets.

use super::*;
use theme::UiThemePreset;

pub(super) fn preset_selector(preset: UiThemePreset) -> &'static str {
    match preset {
        UiThemePreset::Default => "settings.theme.preset.default",
        UiThemePreset::Obsidian => "settings.theme.preset.obsidian",
        UiThemePreset::WarmPaper => "settings.theme.preset.warm_paper",
        UiThemePreset::TokyoNight => "settings.theme.preset.tokyo_night",
        UiThemePreset::CatppuccinMocha => "settings.theme.preset.catppuccin_mocha",
        UiThemePreset::CatppuccinLatte => "settings.theme.preset.catppuccin_latte",
    }
}

pub(super) fn preset_label(preset: UiThemePreset, locale: Locale) -> &'static str {
    let wb = copy::workbench_ux::workbench_ux_for(locale);
    match preset {
        UiThemePreset::Default => wb.theme_preset_default,
        UiThemePreset::Obsidian => wb.theme_preset_obsidian,
        UiThemePreset::WarmPaper => wb.theme_preset_warm_paper,
        UiThemePreset::TokyoNight => wb.theme_preset_tokyo_night,
        UiThemePreset::CatppuccinMocha => wb.theme_preset_catppuccin_mocha,
        UiThemePreset::CatppuccinLatte => wb.theme_preset_catppuccin_latte,
    }
}

impl ShelluneView {
    /// Combined appearance mode + linked shell+terminal theme preset picker (R1).
    pub(super) fn settings_theme_appearance_block(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let mut rows = vec![
            self.settings_row(
                "theme",
                Item::Theme.label(locale),
                Item::Theme.hint(locale),
                self.settings_theme_control(cx),
            ),
            div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .map(|row| self.settings_search_row(row, "theme-presets"))
                .child(
                    div()
                        .id("settings.theme.presets.label")
                        .text_size(metrics.body_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .tooltip(components::tooltip(wb.theme_preset_hint))
                        .child(wb.theme_preset_label),
                )
                .child(self.settings_theme_preset_control(cx)),
        ];
        if let Some(unknown_id) = &self.theme_preset_fallback_notice {
            let detail = wb.theme_preset_fallback_detail.replace("{id}", unknown_id);
            rows.push(self.settings_tone_row(
                Tone::Warning,
                "settings.theme.preset.fallback",
                format!("{} — {detail}", wb.theme_preset_fallback_title),
                None,
            ));
        }
        self.settings_row_stack(rows)
    }

    /// Six curated linked shell+terminal theme preset tiles (R1).
    fn settings_theme_preset_control(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let current = self.ui_theme_preset;
        let window_appearance = theme::appearance();
        let hover = theme::swatch(palette::SURFACE_HOVER);

        let mut grid = div()
            .debug_selector(|| "settings.theme.presets".to_owned())
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT));

        for preset in crate::app::theme::UiThemePreset::ALL {
            let active = preset == current;
            let selector = preset_selector(preset);
            let label = preset_label(preset, locale);
            let polarity = match preset.fixed_appearance() {
                None => wb.theme_preset_adaptive,
                Some(theme::Appearance::Dark) => strings.theme_dark,
                Some(theme::Appearance::Light) => strings.theme_light,
            };
            let preview = preset.preview(window_appearance);

            let swatch = div()
                .flex()
                .w_full()
                .h(metrics.scale(SCHEME_SWATCH_HEIGHT))
                .rounded(metrics.radius_small())
                .overflow_hidden()
                .child(
                    div()
                        .w(metrics.space(spacing::LOOSE))
                        .h_full()
                        .bg(gpui::rgb(preview.chrome)),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .h_full()
                        .bg(gpui::rgb(preview.terminal_bg)),
                )
                .child(
                    div()
                        .w(metrics.space(spacing::SNUG))
                        .h_full()
                        .bg(gpui::rgb(preview.accent)),
                )
                .child(
                    div()
                        .w(metrics.space(spacing::TIGHT))
                        .h_full()
                        .bg(gpui::rgb(preview.terminal_green)),
                );

            let footer = div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .pt(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(theme::swatch(if active {
                            palette::ACCENT_ON_TINT
                        } else {
                            palette::TEXT_PRIMARY
                        }))
                        .child(label),
                );

            grid = grid.child(
                div()
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .tooltip(components::tooltip(format!("{label} · {polarity}")))
                    .when_some(self.settings_target_focus(selector), |tile, focus| {
                        tile.track_focus(&focus)
                            .focus(super::super::files_focus_ring)
                            .on_key_down(cx.listener(
                                move |view, event: &KeyDownEvent, window, cx| {
                                    if event.keystroke.modifiers.modified() {
                                        return;
                                    }
                                    let delta = match event.keystroke.key.as_str() {
                                        "left" => -1,
                                        "right" => 1,
                                        _ => return,
                                    };
                                    let all = theme::UiThemePreset::ALL;
                                    let index = all
                                        .iter()
                                        .position(|candidate| *candidate == preset)
                                        .unwrap_or_default();
                                    let next =
                                        all[crate::app::palette::step(index, delta, all.len())];
                                    view.focus_settings_control(preset_selector(next), window, cx);
                                    cx.stop_propagation();
                                },
                            ))
                    })
                    .flex()
                    .flex_col()
                    // Keep the six presets in balanced rows of three or two,
                    // depending on the available column width.
                    .flex_1()
                    .flex_basis(gpui::relative(0.30))
                    .min_w(metrics.scale(SCHEME_TILE_MIN_WIDTH))
                    .gap(metrics.space(spacing::HALF))
                    .p(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_medium())
                    .when(active, |tile| tile.bg(theme::swatch(palette::ACCENT_TINT)))
                    .cursor_pointer()
                    .when(!active, |tile| tile.hover(move |style| style.bg(hover)))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.set_ui_theme_preset(preset, cx);
                    }))
                    .child(swatch)
                    .child(footer),
            );
        }

        grid
    }

    /// The theme choice.
    fn settings_theme_control(&self, cx: &mut Context<Self>) -> Div {
        let strings = self.strings();
        let choice = self.theme_choice;
        self.segments(
            "settings.theme",
            crate::app::theme::ThemeChoice::ALL
                .iter()
                .map(|candidate| {
                    let label = match candidate {
                        crate::app::theme::ThemeChoice::System => strings.theme_system,
                        crate::app::theme::ThemeChoice::Light => strings.theme_light,
                        crate::app::theme::ThemeChoice::Dark => strings.theme_dark,
                    };
                    (label.to_owned(), *candidate == choice)
                })
                .collect(),
            cx,
            |view, index, cx| view.set_theme(crate::app::theme::ThemeChoice::ALL[index], cx),
        )
    }
}
