//! The confirmation names the saved endpoints that will be removed. Large
//! selections keep every item inspectable without mounting a row for each.
use super::*;
use gpui::uniform_list;

impl ShelluneView {
    pub(in crate::app::view) fn host_delete_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.home_shown() {
            return None;
        }
        let metrics = self.metrics();
        let words = self.strings();
        let ux = copy::ux();
        let shared = copy::shared_for(self.workspace.locale());
        let batch = self.hosts.is_asking_batch_delete();
        let (subject, title, close, warning, explanation, label, notes, records) = if batch {
            let count = self.hosts.selected_count();
            (
                Target::Selection(count),
                copy::fill(
                    ux.hosts_delete_selected_title,
                    &[("count", &count.to_string())],
                ),
                "hosts.batch_confirm.close",
                shared.host_batch_delete_bound_notes_warning,
                ux.hosts_delete_selected_body,
                ux.hosts_delete_selected,
                self.bound_notes_count_for_hosts(|id| self.hosts.selected().contains(id)),
                self.host_delete_list(cx),
            )
        } else {
            let id = self.hosts.pending_delete()?;
            let record = self.book.connection(id)?;
            let ssh = matches!(record, ConnectionRecord::Ssh(_));
            let title = if ssh {
                words.host_delete_question
            } else {
                words.connection_delete_question
            };
            let label = if ssh {
                words.host_delete_confirm
            } else if self.workspace.locale() == Locale::Chinese {
                "删除连接"
            } else {
                "Delete connection"
            };
            (
                Target::Host(id),
                title.to_owned(),
                "hosts.confirm.close",
                shared.host_delete_bound_notes_warning,
                words.host_delete_note,
                label,
                self.bound_notes_count_for_hosts(|other| id == other),
                div().w_full().child(self.delete_record_row(&record, None)),
            )
        };

        let prefix = subject.prefix();
        let (header, subtitle) = self.modal_header_lead(
            Some(components::modal_icon(
                Icon::Trash,
                Some(Tone::Danger),
                metrics,
            )),
            title,
            None,
            None,
            close,
            cx,
            move |view, cx| view.cancel_question(subject, cx),
        );
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap(metrics.space(spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::TIGHT))
            .pb(metrics.space(spacing::BASE))
            .child(records)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(explanation),
            )
            .when(notes > 0, |body| {
                body.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(move || format!("{prefix}.bound_notes"))
                        .child(copy::fill_count(warning, notes)),
                )
            });
        let footer = self.confirmation_footer(subject, words.host_cancel, label, cx);
        Some(
            self.modal_with(
                window,
                prefix,
                if batch { 540. } else { 472. },
                shell::ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                components::ModalBehaviour {
                    scroll: (!batch && self.confirmation.scope == Some(subject))
                        .then(|| self.confirmation.scroll.clone()),
                    ..Default::default()
                },
            ),
        )
    }

    fn delete_record_row(&self, record: &ConnectionRecord, index: Option<usize>) -> Stateful<Div> {
        let metrics = self.metrics();
        let name = record.name().to_owned();
        let route = self.record_target(record);
        let full = format!("{} · {name}\n{route}", record.protocol().label());
        let text = |value: String| {
            let line = div().w_full().min_w_0().child(value);
            if index.is_some() {
                line.truncate()
            } else {
                line.whitespace_normal()
            }
        };
        div()
            .flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(move || {
                index.map_or_else(
                    || "hosts.confirm.target".to_owned(),
                    |i| format!("hosts.batch_confirm.row.{i}"),
                )
            })
            .when_some(index, |row, i| {
                row.h(metrics.scale(54.)).when(i > 0, |row| {
                    row.border_t_1()
                        .border_color(theme::swatch(palette::BORDER_SUBTLE))
                })
            })
            .child(div().flex().flex_none().w(metrics.scale(54.)).child(
                components::settings_pill_badge(record.protocol().label(), Tone::Neutral, metrics),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        text(name)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(metrics.body_size()),
                    )
                    .child(
                        text(route)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .text_size(metrics.caption_size()),
                    ),
            )
            .id(SharedString::from(format!("delete.target.{}", record.id())))
            .tooltip(components::tooltip(full))
    }

    fn host_delete_list(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.hosts.selected();
        // Review in saved order, not the arbitrary order of record identifiers.
        let ids: Vec<_> = self
            .book
            .hosts()
            .iter()
            .map(HostConfig::id)
            .chain(self.book.connections().iter().map(ConnectionRecord::id))
            .filter(|id| selected.contains(*id))
            .collect();
        let view = cx.entity().downgrade();
        let metrics = self.metrics();
        let height = metrics.scale(54.) * (ids.len() as f32).min(6.);
        let scroll = &self.confirmation.list;
        let rows = uniform_list(
            "hosts.batch_confirm.rows",
            ids.len(),
            move |range, _, app| {
                view.read_with(app, |view, _| {
                    range
                        .filter_map(|index| {
                            let record = view.book.connection(ids[index])?;
                            Some(view.delete_record_row(&record, Some(index)))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            },
        )
        .track_scroll(scroll.clone())
        .flex_1()
        .min_w_0()
        .h_full();
        div()
            .flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .h(height)
            .debug_selector(|| "hosts.batch_confirm.list".into())
            .child(rows)
            .when(height > px(0.) && selected.len() > 6, |list| {
                list.child(scrollbar::for_list("hosts.batch_confirm.scroll", scroll))
            })
    }
}
