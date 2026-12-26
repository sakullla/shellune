use super::*;

const STATIC_LIST_HEIGHT: f32 = 368.0;
const DETAILS_SHARE: f32 = 0.40;

impl Filter {
    fn label(self, zh: bool) -> (&'static str, &'static str) {
        match self {
            Self::All => ("all", if zh { "全部" } else { "All" }),
            Self::Active => ("active", if zh { "传输中" } else { "Active" }),
            Self::Conflict => ("conflict", if zh { "待处理" } else { "Conflicts" }),
            Self::Failed => ("failed", if zh { "失败" } else { "Failed" }),
            Self::Finished => ("finished", if zh { "已结束" } else { "Finished" }),
        }
    }
}

impl ShelluneView {
    fn choose_transfer_filter(
        &mut self,
        filter: Filter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inspection = &mut self.transfer_inspection;
        if filter != inspection.index.filter {
            inspection.index.filter = filter;
            inspection.refilter(self.workspace.transfers().items());
        }
        window.focus(&inspection.center_focus);
        cx.notify();
    }

    pub(in crate::app::view) fn reset_transfer_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let inspection = &self.transfer_inspection;
        if inspection.search.read(cx).is_composing()
            || (inspection.search.read(cx).text().is_empty()
                && inspection.index.filter == Filter::All)
        {
            return false;
        }
        inspection
            .search
            .update(cx, |field, cx| field.set_text("", cx));
        self.choose_transfer_filter(Filter::All, window, cx);
        true
    }

    fn transfer_filters(&self, cx: &mut Context<Self>) -> Div {
        let inspection = &self.transfer_inspection;
        let metrics = self.metrics();
        let zh = self.workspace.locale() == Locale::Chinese;
        inspection.search.update(cx, |field, cx| {
            field.set_placeholder(
                if zh {
                    "搜索文件、路径、主机或协议"
                } else {
                    "Search files, paths, hosts or protocols"
                },
                cx,
            );
        });
        let mut bar = div()
            .flex()
            .flex_none()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "transfers.center.filters".to_owned())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mr(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "transfers.center.search".to_owned())
                    .child(inspection.search.clone()),
            );
        for (filter, count) in Filter::ALL.into_iter().zip(inspection.index.counts) {
            let selected = inspection.index.filter == filter;
            let (key, label) = filter.label(zh);
            bar = bar.child(
                components::compact_button(format!("{label} ({count})"), Variant::Ghost, metrics)
                    .id(SharedString::from(format!("transfers.center.filter.{key}")))
                    .debug_selector(move || format!("transfers.center.filter.{key}"))
                    .when(selected, |button| {
                        button
                            .bg(theme::swatch(palette::ACCENT_TINT))
                            .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    })
                    .when(!selected && filter == Filter::Conflict && count > 0, |b| {
                        b.text_color(Tone::Warning.text())
                    })
                    .when(!selected && filter == Filter::Failed && count > 0, |b| {
                        b.text_color(Tone::Danger.text())
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.choose_transfer_filter(filter, window, cx)
                    })),
            );
        }
        if self.transfers.has_finished()
            && inspection.index.query.is_empty()
            && inspection.index.filter == Filter::All
        {
            bar = bar.child(
                self.text_button(
                    SharedString::from("transfers.center.clear_finished"),
                    copy::ux_for(self.workspace.locale()).transfers_clear_finished,
                    Variant::Secondary,
                    cx,
                    |view, cx| {
                        let index = &view.transfer_inspection.index;
                        if index.filter == Filter::All && index.query.is_empty() {
                            view.clear_finished_transfers(None, cx)
                        }
                    },
                )
                .ml(metrics.space(spacing::TIGHT))
                .tooltip(components::tooltip(if zh {
                    "移除已完成、失败和已取消的记录，保留磁盘文件"
                } else {
                    "Remove completed, failed and cancelled entries. Files stay on disk."
                })),
            );
        }
        bar
    }

    pub(in crate::app::view) fn transfer_center(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let metrics = self.metrics();
        let inspection = &self.transfer_inspection;
        let rows = inspection.index.rows(None);
        let items = self.workspace.transfers().items();
        let mut content = div().flex().flex_1().min_w_0().min_h_0().overflow_hidden();
        if rows.is_empty() {
            let zh = self.workspace.locale() == Locale::Chinese;
            content = content
                .items_center()
                .justify_center()
                .gap(metrics.space(spacing::SNUG))
                .debug_selector(|| "transfers.center.no_results".to_owned())
                .child(
                    div()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(if zh {
                            "没有符合条件的传输"
                        } else {
                            "No matching transfers"
                        }),
                )
                .child(
                    components::compact_button(
                        if zh { "显示全部" } else { "Show all" },
                        Variant::Secondary,
                        metrics,
                    )
                    .id("transfers.center.reset")
                    .debug_selector(|| "transfers.center.reset".to_owned())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.reset_transfer_search(window, cx);
                    })),
                );
        } else {
            content = content.child(self.transfer_list(None, cx));
            if let Some(id) = self.inspected_transfer(None)
                && let Some(row) = rows.iter().find(|r| r.id == id)
                && let Some(task) = items.get(row.item)
            {
                content = content.child(
                    div()
                        .flex()
                        .flex_col()
                        .h_full()
                        .w(gpui::relative(DETAILS_SHARE))
                        .min_w_0()
                        .border_l_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .child(self.task_paths(None, row.index, task, cx)),
                );
            }
        }
        div()
            .id("transfer-center-list")
            .debug_selector(|| "drawer.transfers".to_owned())
            .track_focus(&inspection.center_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(self.transfer_filters(cx))
            .child(content)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let search = view.transfer_inspection.search.read(cx);
                if search.is_composing() {
                    return;
                }
                if search.focus_handle().is_focused(window) {
                    if matches!(
                        event.keystroke.key.as_str(),
                        "up" | "down" | "tab" | "enter"
                    ) && !event.keystroke.modifiers.modified()
                    {
                        let rows = view.transfer_inspection.index.rows(None);
                        if let Some(row) = rows.first() {
                            view.place_transfer_cursor(None, Cursor::row(row.id), window, cx);
                        } else {
                            window.focus(&view.transfer_inspection.center_focus);
                        }
                        cx.stop_propagation();
                    }
                    return;
                }
                if view.transfer_list_key(None, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
    }

    pub(in crate::app::view) fn transfer_rows(&self, _list: Div, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .h(self.metrics().scale(STATIC_LIST_HEIGHT))
            .child(self.transfer_center(cx))
    }
}
