//! The question stays local to the pane. Only the certificate data scrolls,
//! so a long issuer cannot push either decision below the visible area.
use super::*;
use crate::app::scrollbar;
use gpui::AnyElement;

/// The room the scrolled data keeps however short the pane is: one fingerprint, with
/// its label and copy button.
const FINGERPRINT_MIN_HEIGHT: f32 = 84.0;

fn fingerprint_block(
    label: &'static str,
    fingerprint: &str,
    selector: &'static str,
    strings: &'static Strings,
    metrics: Metrics,
) -> gpui::Div {
    // Wrap only the display. Copy the original fingerprint byte for byte.
    let octets: Vec<_> = fingerprint.split(':').collect();
    let rows = octets.chunks(16).map(|row| {
        div().w_full().min_w_0().child(
            row.chunks(4)
                .map(|group| group.join(":"))
                .collect::<Vec<_>>()
                .join("  "),
        )
    });
    let text = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::HAIRLINE))
        .text_size(metrics.caption_size())
        .font_family(crate::app::terminal::monospace_family())
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .debug_selector(move || selector.to_owned())
        .children(rows);
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::HALF))
        .p(metrics.space(spacing::SNUG))
        .rounded(metrics.radius_medium())
        .bg(theme::swatch(palette::CANVAS))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(label),
                )
                .child(components::copy_on_click(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::HALF))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::ACCENT))
                        .debug_selector(move || format!("{selector}.copy"))
                        .child(icons::icon(
                            Icon::Copy,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                        .child(strings.field_copy),
                    fingerprint.to_owned(),
                )),
        )
        .child(components::copy_on_click(text, fingerprint.to_owned()))
}

impl DesktopPane {
    pub(super) fn certificate_card(&self, metrics: Metrics, cx: &mut Context<Self>) -> AnyElement {
        let strings = self.locale.strings();
        let zh = self.locale == Locale::Chinese;
        let Some(question) = &self.certificate else {
            return div().into_any_element();
        };
        let previous = self
            .previous_pin
            .as_ref()
            .filter(|pin| **pin != question.fingerprint);
        let tone = if previous.is_some() {
            Tone::Danger
        } else {
            Tone::Warning
        };
        let host = if question.host.trim().is_empty() {
            self.target.target()
        } else {
            question.host.clone()
        };

        let mut details = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_PRIMARY));
        if !question.fingerprint.is_empty() {
            details = details.child(fingerprint_block(
                strings.trust_fingerprint,
                &question.fingerprint,
                "desktop.certificate.fingerprint",
                strings,
                metrics,
            ));
        }
        if let Some(pin) = previous {
            details = details.child(fingerprint_block(
                if zh {
                    "上次信任的指纹"
                } else {
                    "Previously trusted fingerprint"
                },
                pin,
                "desktop.certificate.previous",
                strings,
                metrics,
            ));
        }
        for (key, field, value) in [
            (
                "subject",
                strings.desktop_certificate_subject,
                &question.subject,
            ),
            (
                "issuer",
                strings.desktop_certificate_issuer,
                &question.issuer,
            ),
        ] {
            if !value.trim().is_empty() {
                details = details.child(
                    div()
                        .flex()
                        .items_start()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .debug_selector(move || format!("desktop.certificate.{key}"))
                        .child(
                            div()
                                .flex_none()
                                .w(metrics.scale(80.))
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(field),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(value.clone()),
                        ),
                );
            }
        }

        let mut card = components::status_card(
            tone,
            icons::icon(Icon::Lock, metrics.icon_size(), tone.text()).into_any_element(),
            div().child(strings.desktop_certificate_title),
            Some(
                div().min_w_0().child(
                    div()
                        .id("desktop.certificate.host")
                        .min_w_0()
                        .truncate()
                        .tooltip(components::tooltip(host.clone()))
                        .child(host),
                ),
            ),
            metrics,
        )
        .w(metrics.scale(564.))
        .max_w_full()
        .min_w_0()
        .max_h_full()
        .debug_selector(|| "desktop.certificate".to_owned());
        if previous.is_some() {
            card = card.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "desktop.certificate.changed".into())
                    .text_color(Tone::Danger.text())
                    .child(strings.desktop_certificate_changed),
            );
        } else if !question.fingerprint.is_empty() {
            card = card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(if zh {
                        "连接前，请与管理员核对下方指纹。"
                    } else {
                        "Verify this fingerprint with your administrator before connecting."
                    }),
            );
        }
        card = card.child(
            div()
                .relative()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                // Gives way first in a short pane, but never below a whole fingerprint.
                .min_h(metrics.scale(FINGERPRINT_MIN_HEIGHT))
                .child(
                    div()
                        .id("desktop.certificate.scroll")
                        .debug_selector(|| "desktop.certificate.scroll".into())
                        .track_scroll(&self.certificate_scroll)
                        .overflow_y_scroll()
                        .max_h(metrics.scale(314.))
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .pr(scrollbar::track_width(metrics))
                        .child(details),
                )
                .child(scrollbar::bar(
                    "desktop.certificate.scrollbar",
                    self.certificate_scroll.clone(),
                )),
        );
        let mut remember = None;
        if !question.fingerprint.is_empty() {
            remember = Some(
                components::checkbox(
                    "desktop.certificate.remember",
                    strings.desktop_certificate_remember,
                    self.remember_certificate,
                    metrics,
                )
                .debug_selector(|| "desktop.certificate.remember".into())
                .track_focus(&self.certificate_remember_focus)
                .focus(super::super::files_focus_ring)
                .on_click(cx.listener(|pane, _, _, cx| {
                    pane.remember_certificate = !pane.remember_certificate;
                    pane.pin_error = None;
                    cx.notify();
                })),
            );
        }
        if let Some(error) = &self.pin_error {
            card = card.child(
                div()
                    .debug_selector(|| "desktop.certificate.error".into())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .child(crate::app::workspace::sanitize_diagnostic(error)),
            );
        }
        card.child(
            div()
                .flex()
                .flex_none()
                .pt(metrics.space(spacing::SNUG))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE))
                .flex_wrap()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .children(remember)
                .child(div().flex_1())
                .child(
                    components::compact_button(
                        strings.desktop_certificate_reject,
                        Variant::Secondary,
                        metrics,
                    )
                    .id(SharedString::from("desktop.certificate.reject"))
                    .track_focus(&self.certificate_reject_focus)
                    .focus(|style| {
                        style
                            .border_2()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .debug_selector(|| "desktop.certificate.reject".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus);
                        this.answer_certificate(false, cx);
                    })),
                )
                .child(
                    components::compact_button(
                        strings.desktop_certificate_trust,
                        Variant::Primary,
                        metrics,
                    )
                    .id(SharedString::from("desktop.certificate.trust"))
                    .track_focus(&self.certificate_trust_focus)
                    .focus(|style| {
                        style
                            .border_2()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .debug_selector(|| "desktop.certificate.trust".to_owned())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus);
                        this.answer_certificate(true, cx);
                    })),
                ),
        )
        // A pane too short even for that scrolls the whole card, buttons included.
        .id("desktop.certificate.card")
        .overflow_y_scroll()
        .into_any_element()
    }
}
