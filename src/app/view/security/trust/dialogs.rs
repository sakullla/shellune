//! Trusted identities use the same selectable values and randomart as the
//! connection prompt. The confirmation never abbreviates a fingerprint.

use super::*;

const REVIEW_ROW: f32 = 64.;
const REVIEW_CONFLICT_ROW: f32 = 88.;
const VISIBLE_ENTRIES: usize = 5;

type DialogParts = (String, Option<String>, Icon, Div, Div);

impl ShelluneView {
    pub(in super::super) fn trust_details_dialog(
        &self,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> DialogParts {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let locale = self.workspace.locale();
        let entry = &row.entry;
        let fp = entry.fingerprint();
        let algorithm = entry.algorithm();
        let when = i64::try_from(entry.accepted_unix())
            .ok()
            .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
            .map(|utc| {
                utc.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M %:z")
                    .to_string()
            })
            .unwrap_or_else(|| copy::relative_time(entry.accepted_unix(), remote_now(), locale));
        let accepted = copy::fill(strings.trust_accepted, &[("date", &when)]);
        let mut body = self
            .security_dialog_body("security.dialog.trust-details", cx)
            .child(self.trust_value(
                strings.trust_endpoint,
                "security.dialog.trust-details.host",
                row.server.clone(),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(components::settings_pill_badge(
                        algorithm.to_owned(),
                        Tone::Neutral,
                        metrics,
                    ))
                    .child(format!("{}  ·  {accepted}", row.source(strings))),
            )
            .child(self.trust_value(
                if row.different_local().is_some() {
                    strings.trust_from_vault
                } else {
                    strings.label_fingerprint
                },
                "security.dialog.trust-details.fingerprint",
                fp.to_owned(),
            ));
        if let Some(local) = row.different_local() {
            body = body
                .child(self.trust_value(
                    strings.trust_from_this_mac,
                    "security.dialog.trust-details.local",
                    local.fingerprint().to_owned(),
                ))
                .child(
                    components::banner(Tone::Warning, metrics)
                        .whitespace_normal()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(strings.trust_conflict_hint),
                );
        }
        body = body.child(self.trust_value(
            strings.trust_public_key_label,
            "security.dialog.trust-details.public-key",
            format!("{algorithm} {}", entry.public_key()),
        ));
        if let Some(art) = ssh_randomart_from_fingerprint(algorithm, fp) {
            let mut arts = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .gap(metrics.space(spacing::BASE))
                .child(self.trust_art(
                    if row.different_local().is_some() {
                        strings.trust_from_vault
                    } else {
                        strings.trust_randomart_label
                    },
                    "security.dialog.trust-details.randomart",
                    art,
                ));
            if let Some(local) = row.different_local()
                && let Some(art) = ssh_randomart_from_fingerprint(algorithm, local.fingerprint())
            {
                arts = arts.child(self.trust_art(
                    strings.trust_from_this_mac,
                    "security.dialog.trust-details.local-art",
                    art,
                ));
            }
            body = body.child(arts);
        }
        let footer = components::modal_footer(metrics).child(
            self.text_button(
                "security.dialog.submit".into(),
                strings.close,
                Variant::Primary,
                cx,
                |view, cx| view.security_close_dialog(cx),
            )
            .h(metrics.control_height()),
        );
        (
            strings.trust_details_title.to_owned(),
            None,
            Icon::Lock,
            body,
            footer,
        )
    }

    pub(in super::super) fn trust_review_dialog(
        &self,
        review: &Review,
        scroll: &gpui::UniformListScrollHandle,
        refusal: Option<&str>,
        cx: &mut Context<Self>,
    ) -> DialogParts {
        let strings = self.security_strings();
        let metrics = self.metrics();
        let rows = review.0.clone();
        let count = rows.len();
        let (title, selector, summary) = if let [row] = &*rows {
            (
                strings.trust_delete_title.to_owned(),
                "security.dialog.delete-trust",
                copy::fill(strings.trust_delete_body, &[("server", &row.server)]),
            )
        } else {
            (
                copy::fill(
                    strings.trust_batch_delete_title,
                    &[("count", &count.to_string())],
                ),
                "security.dialog.batch-delete-trust",
                strings.trust_batch_delete_body.to_owned(),
            )
        };
        let conflicts = rows.iter().any(|row| row.different_local().is_some());
        let mut body = self
            .security_dialog_body(selector, cx)
            .children(refusal.map(|error| security_refusal_banner(error.to_owned(), metrics)))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "security.dialog.trust.body".to_owned())
                    .child(summary),
            );
        if conflicts {
            body = body.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "security.dialog.trust.conflict".to_owned())
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(strings.trust_conflict_remove),
            );
        }
        let height = metrics.scale(if conflicts {
            REVIEW_CONFLICT_ROW
        } else {
            REVIEW_ROW
        });
        let list = gpui::uniform_list("trust.review", count, move |range, _, _| {
            range
                .map(|i| {
                    let row = &rows[i];
                    let fp = row.entry.fingerprint();
                    let algorithm = row.entry.algorithm();
                    let local = row.different_local();
                    let source = if local.is_some() {
                        strings.trust_from_vault
                    } else {
                        row.source(strings)
                    };
                    let line = |label: &'static str, value: &str| {
                        div()
                            .flex()
                            .w_full()
                            .items_center()
                            .min_w_0()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                components::copy_on_click(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .font_family(crate::app::terminal::monospace_family())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY)),
                                    value.to_owned(),
                                )
                                .child(value.to_owned()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(label),
                            )
                    };
                    let first = line(source, fp).when(i == 0, |el| {
                        el.debug_selector(|| "security.dialog.trust.fingerprint".to_owned())
                    });
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w_0()
                        .h(height)
                        .justify_center()
                        .id(("trust.review.row", i))
                        .tooltip(components::tooltip(format!(
                            "{}\n{algorithm}\n{fp}",
                            row.server
                        )))
                        .gap(metrics.space(spacing::HAIRLINE))
                        .pr(metrics.space(spacing::SNUG))
                        .text_size(metrics.caption_size())
                        .border_t_1()
                        .border_color(theme::swatch(palette::BORDER_SUBTLE))
                        .debug_selector(move || format!("security.dialog.trust.row.{i}"))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .items_center()
                                .min_w_0()
                                .gap(metrics.space(spacing::SNUG))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(metrics.label_size())
                                        .font_weight(metrics.medium_weight())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(row.server.clone()),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(algorithm.to_owned()),
                                ),
                        )
                        .child(first)
                        .children(local.map(|entry| {
                            line(strings.trust_from_this_mac, entry.fingerprint()).debug_selector(
                                move || format!("security.dialog.trust.alternate.{i}"),
                            )
                        }))
                })
                .collect::<Vec<_>>()
        })
        .size_full()
        .track_scroll(scroll.clone());
        let n = if conflicts { 3 } else { VISIBLE_ENTRIES };
        body = body.child(
            div()
                .relative()
                .flex()
                .w_full()
                .min_w_0()
                .flex_none()
                .h(height * (count.min(n) as f32))
                .overflow_hidden()
                .debug_selector(|| "security.dialog.trust.review".to_owned())
                .child(list)
                .child(crate::app::scrollbar::for_list(
                    "trust.review.scrollbar",
                    scroll,
                )),
        );
        let footer = self.security_dialog_footer(strings.trust_delete_action, Variant::Danger, cx);
        (title, None, Icon::Trash, body, footer)
    }
}
