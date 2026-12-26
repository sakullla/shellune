//! Category navigation is shared by the workbench sidebar and the folded settings page.

use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct CategoryViewport {
    category: Category,
    area: gpui::Size<gpui::Pixels>,
    selected_bounds: Option<gpui::Bounds<gpui::Pixels>>,
}

impl ShelluneView {
    pub(in crate::app::view) fn settings_active_category(&self) -> Category {
        self.settings_nav.category
    }

    /// Use independent handles for the workbench and the folded page. A transient
    /// workbench overlay can display both controls in the same frame.
    fn settings_reveal_category(&self, index: usize, folded: bool) -> impl IntoElement + use<> {
        let category = self.settings_nav.category;
        let (scroll, revealed) = if folded {
            (
                self.settings_nav.category_scroll.clone(),
                self.settings_nav.category_revealed.clone(),
            )
        } else {
            (
                self.settings_nav.sidebar_scroll.clone(),
                self.settings_nav.sidebar_revealed.clone(),
            )
        };
        gpui::canvas(
            move |_, window, cx| {
                let key = CategoryViewport {
                    category,
                    area: scroll.bounds().size,
                    selected_bounds: scroll.bounds_for_item(index),
                };
                if revealed.replace(Some(key)) != Some(key) {
                    scroll.scroll_to_item(index);
                    let view = window.current_view();
                    cx.defer(move |cx| cx.notify(view));
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    }

    pub(in crate::app::view) fn settings_navigation(
        &self,
        active: Category,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let mut groups = div()
            .id("settings.nav.scroll")
            .debug_selector(|| "settings.nav.scroll".to_owned())
            .track_scroll(&self.settings_nav.sidebar_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll();

        let mut active_index = 0;
        // Headings and category rows are direct children so GPUI can scroll to
        // one category, even when its group is taller than the visible area.
        for (group_index, group) in NavGroup::ALL.into_iter().enumerate() {
            groups = groups.child(
                div()
                    .debug_selector(move || format!("settings.nav.group.{}", group.id()))
                    .flex_none()
                    .px(metrics.space(spacing::SNUG))
                    .pt(metrics.space(if group_index == 0 {
                        spacing::HALF
                    } else {
                        spacing::SNUG
                    }))
                    .pb(metrics.space(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(group.label(locale)),
            );
            for &category in group.categories() {
                let chosen = category == active;
                if chosen {
                    active_index = category.index() + group_index + 1;
                }
                let selector = format!("settings.category.{}", category.id());
                groups = groups.child(
                    components::nav_item(
                        Some(category.icon()),
                        category.label(locale),
                        chosen,
                        chosen && self.settings_nav_ringed(),
                        metrics,
                    )
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remember_ai_provider_editor_focus(window, cx);
                        this.settings_select_category(category, cx);
                        window.focus(this.destination_focus(Destination::Settings));
                    })),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .min_h_0()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "settings.nav".to_owned())
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .child(self.settings_search_button(cx)),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(groups)
                    .child(self.settings_reveal_category(active_index, false))
                    .child(crate::app::scrollbar::bar(
                        "settings.nav.scrollbar",
                        self.settings_nav.sidebar_scroll.clone(),
                    )),
            )
            .when(self.settings_nav.nav_focus, |column| {
                column.child(self.settings_nav_hint())
            })
    }

    fn settings_nav_hint(&self) -> Div {
        let metrics = self.metrics();
        div()
            .flex_none()
            .px(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(|| "settings.nav.hint".to_owned())
            .child(copy::ux_for(self.workspace.locale()).settings_nav_hint)
    }

    pub(super) fn settings_nav_ringed(&self) -> bool {
        self.settings_nav.nav_focus
    }

    /// Keep the existing labeled category strip when the workbench sidebar is folded.
    pub(super) fn settings_narrow_bar(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let active = self.settings_nav.category;
        let mut strip = div()
            .id("settings.picker.category")
            .track_scroll(&self.settings_nav.category_scroll)
            .flex()
            .flex_nowrap()
            .items_center()
            .w_full()
            .min_w_0()
            .pb(metrics.space(spacing::NARROW))
            .overflow_x_scroll()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "settings.picker.category".to_owned());

        for candidate in Category::ALL {
            let selected = candidate == active;
            let selector = format!("settings.category.{}", candidate.id());
            let label = candidate.label(locale);
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
            let ink = theme::swatch(if selected {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_SECONDARY
            });
            strip = strip.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_medium())
                    .border_1()
                    .border_color(if selected {
                        theme::swatch(palette::ACCENT)
                    } else {
                        theme::clear()
                    })
                    .when(selected, |pill| {
                        pill.bg(theme::swatch(palette::ACCENT_TINT))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!selected, |pill| {
                        pill.hover(move |s| s.bg(hover_fill).text_color(hover_ink))
                    })
                    .text_size(metrics.caption_size())
                    .text_color(ink)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remember_ai_provider_editor_focus(window, cx);
                        this.settings_select_category(candidate, cx);
                        window.focus(this.destination_focus(Destination::Settings));
                    }))
                    .child(icons::icon(
                        candidate.icon(),
                        metrics.small_icon_size(),
                        ink,
                    ))
                    .child(label),
            );
        }

        let scroll_strip = div()
            .relative()
            .flex_1()
            .min_w_0()
            .child(strip)
            .child(self.settings_reveal_category(active.index(), true))
            .child(crate::app::scrollbar::horizontal_bar(
                "settings.picker.category.hbar",
                self.settings_nav.category_scroll.clone(),
            ));

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .pt(metrics.space(spacing::SNUG))
            .pb(metrics.space(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_nowrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(scroll_strip)
                    .child(
                        div()
                            .flex_none()
                            .child(self.settings_search_button_compact(cx)),
                    ),
            )
            .when(self.settings_nav.nav_focus, |column| {
                column.child(self.settings_nav_hint())
            })
    }
}
