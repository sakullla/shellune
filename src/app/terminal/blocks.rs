//! Command history inside a terminal. List entries are read from block
//! metadata. Only the open detail loads retained output.

use super::*;

const BLOCK_STATUS_WIDTH: f32 = 80.0;
/// The same for a status told by its mark and exit code.
const BLOCK_STATUS_SHORT_WIDTH: f32 = 28.0;
/// A panel narrower than this gives its room to the commands, before zoom.
const BLOCK_PANEL_NARROW: f32 = 760.0;

/// How much a row of commands says beside the command itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum BlockRowFace {
    /// The status in words and the time.
    Full,
    /// The status in words. The details beside the list say the time.
    Untimed,
    /// The status as its mark and exit code, where the command needs the room.
    Short,
}

impl TerminalPane {
    /// Whether the five filters fold into one drop-down: they do when their tabs,
    /// measured in the weight the chosen one is drawn in, do not fit on one line of
    /// the panel (R5). No width is assumed per language; the words are measured.
    pub(super) fn filters_fold(
        &self,
        window: &Window,
        metrics: Metrics,
        layout: OverlayLayout,
    ) -> bool {
        let Some(panel) = layout.panel else {
            return false;
        };
        let strings = self.locale.strings();
        let size = metrics.label_size();
        let tab_edges = f32::from(
            metrics.space(spacing::TIGHT + spacing::HALF) * 2.0
                + px(components::HAIRLINE_WIDTH * 2.0),
        );
        let gap = f32::from(metrics.space(spacing::HALF));
        let track = gap * 2.0 + components::HAIRLINE_WIDTH * 2.0;
        let tabs: f32 = BLOCK_FILTERS
            .iter()
            .map(|filter| {
                caption_width_weighted(
                    window,
                    filter_name(*filter, strings),
                    size,
                    FontWeight::MEDIUM,
                ) + tab_edges
                    + LAYOUT_SLACK
            })
            .sum::<f32>()
            + gap * (BLOCK_FILTERS.len() - 1) as f32
            + track;
        let room =
            panel.width - f32::from(metrics.scale(spacing::TIGHT) * 4.0 + metrics.hit_target());
        tabs > room
    }

    /// The panel floating over the grid: the find bar and the command blocks (R1).
    ///
    /// The bar and the block list read one query, so a search means the same thing
    /// in both: the numbers come from the real scrollback, the rows from the blocks
    /// whose command or output matches with the same switches.
    pub(super) fn block_overlay(
        &mut self,
        metrics: Metrics,
        layout: OverlayLayout,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if self.window_search.is_some() {
            self.start_window_query(cx);
        } else {
            self.refresh_listed_ids();
        }
        let strings = self.locale.strings();
        let frame = layout.panel.unwrap_or_default();
        let at_top = layout.panel_side == OverlayPanelSide::Top;
        let ringed = self.blocks_focused;
        let mut panel = div()
            .absolute()
            .when(ringed, |panel| {
                panel.shadow(vec![BoxShadow {
                    color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.4).into(),
                    offset: point(px(0.0), px(0.0)),
                    blur_radius: px(0.0),
                    spread_radius: px(SEARCH_FOCUS_HALO),
                }])
            })
            .when(at_top, |panel| panel.top(px(frame.y)).border_b_1())
            .when(!at_top, |panel| {
                panel.bottom(px(layout.panel_bottom_inset)).border_t_1()
            })
            .left(px(0.0))
            .right(px(0.0))
            // The bar grows with the text; the panel stops at the height the overlay
            // layout leaves after focus mode and the frame's own small size are counted.
            .max_h(px(frame.height))
            .flex()
            .flex_col()
            .id("terminal.blocks")
            .overflow_y_scroll()
            .track_scroll(&self.block_panel_scrolling.panel)
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .gap(metrics.scale(spacing::HAIRLINE))
            .bg(theme::swatch(shell_palette::CHROME))
            .border_color(theme::swatch(shell_palette::BORDER))
            .debug_selector(|| "terminal.blocks".to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .when(self.search_open, |panel| {
                panel.child(self.search_bar(metrics, cx))
            });
        if self.window_search.is_some() {
            return panel.child(self.window_results(metrics, cx));
        }
        // Rows belong to a working integration only: a failed one is reported by the
        // bar's note and nothing else, and classic mode draws no headerless rows (R2).
        if !self.core.shows_command_blocks() {
            return panel;
        }

        let gap = metrics.scale(spacing::HAIRLINE);
        let padding = metrics.scale(spacing::HAIRLINE) * 2.0;
        let search_height = if self.search_open {
            metrics.compact_control_height()
                + metrics.space(spacing::HALF) * 2.0
                + px(components::HAIRLINE_WIDTH * 2.0)
                + gap
        } else {
            px(0.0)
        };
        let reserved = padding
            + block_header_height(metrics)
            + gap
            + search_height
            + px(components::HAIRLINE_WIDTH);
        let height = (px(frame.height) - reserved).max(metrics.scale(BLOCK_ROW_HEIGHT));
        panel = panel.child(self.block_header(metrics, strings, viewport, cx));
        let narrow = px(frame.width) < metrics.scale(BLOCK_PANEL_NARROW);
        let rows = self.block_rows_region(metrics, strings, height, narrow, cx);
        let Some(id) = self.block_details else {
            return panel.child(rows);
        };

        let detail = if let Some(block) = self.core.command_block(id) {
            self.block_details_view(block, metrics, !at_top, narrow, viewport, cx)
        } else {
            self.gone_block_details_view(id, metrics, strings)
        };
        panel.child(
            div()
                .w_full()
                .h(height)
                .flex()
                .flex_none()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "terminal.blocks.split".to_owned())
                .child(rows.w(gpui::relative(if narrow { 0.42 } else { 0.37 })))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .rounded(metrics.radius_medium())
                        .bg(theme::swatch(shell_palette::CANVAS))
                        .child(detail),
                ),
        )
    }

    /// What the block list shows under the header: the rows, the one reason an
    /// expression could not be read, or the empty state that names its cause (R2).
    fn block_rows_region(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        available: Pixels,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let region = div()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(|| "terminal.blocks.region".to_owned());
        let Some(cached) = self.listed_ids.as_ref() else {
            return region;
        };
        let rows = match &cached.rows {
            // An unusable expression is not an empty list: the reason is drawn in the
            // expression engine's own words, the same way the find bar draws it, so a
            // broken pattern is never mistaken for "nothing ran" (R2).
            Err(failure) => {
                return region.child(
                    div()
                        .debug_selector(|| "terminal.blocks.error".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Danger.text())
                        .child(SharedString::from(format!(
                            "{}: {}",
                            strings.terminal_search_invalid, failure.reason
                        ))),
                );
            }
            Ok(rows) => rows.clone(),
        };
        if rows.is_empty() {
            // Zero rows under a query or a filter say which condition keeps them out
            // and offer to drop both; zero rows under no conditions at all simply
            // have nothing to say yet (R2).
            let queried = !self.search_query.is_empty();
            let filtered = self.block_filter != BlockFilter::All;
            if !queried && !filtered {
                return region;
            }
            let filter_label = filter_name(self.block_filter, strings);
            let cause = match (queried, filtered) {
                (true, true) => crate::app::copy::fill(
                    strings.terminal_blocks_cause_both,
                    &[("query", &self.search_query), ("filter", filter_label)],
                ),
                (true, false) => crate::app::copy::fill(
                    strings.terminal_blocks_cause_query,
                    &[("query", &self.search_query)],
                ),
                _ => crate::app::copy::fill(
                    strings.terminal_blocks_cause_filter,
                    &[("filter", filter_label)],
                ),
            };
            let message =
                crate::app::copy::fill(strings.terminal_blocks_empty, &[("cause", &cause)]);
            return region.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "terminal.blocks.empty".to_owned())
                    .child(
                        div()
                            .min_w_0()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .child(SharedString::from(message)),
                    )
                    .child(
                        components::compact_button(
                            strings.terminal_blocks_clear,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .id("terminal.blocks.clear")
                        .debug_selector(|| "terminal.blocks.clear".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.clear_block_conditions(cx);
                            },
                        )),
                    ),
            );
        }

        // The rows are virtualized at one fixed height: the list element builds row
        // elements only for the range the viewport can show, so a thousand recorded
        // commands cost the frame of a handful (R5).
        let row_height = metrics.scale(BLOCK_ROW_HEIGHT);
        let count = rows.len();
        let list_height = if self.block_details.is_some() {
            available
        } else {
            (row_height * count.min(BLOCK_LIST_ROWS) as f32).min(available)
        };
        let selected =
            (self.blocks_focused && self.blocks_part == BlocksPart::Rows).then_some(self.block_row);
        let details = self.block_details;
        let weak: WeakEntity<Self> = cx.entity().downgrade();
        #[cfg(test)]
        let built = self.block_rows_built.clone();
        #[cfg(not(test))]
        let built: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>> = None;
        #[cfg(test)]
        let built = Some(built);
        let row_rows = rows.clone();
        let scroll = self.block_list_scroll.clone();
        let list = uniform_list("terminal.blocks.rows", count, move |range, _window, cx| {
            if let Some(counter) = &built {
                counter.fetch_add(range.len(), std::sync::atomic::Ordering::Relaxed);
            }
            let mut items = Vec::with_capacity(range.len());
            for index in range {
                let Some(row) = row_rows.get(index) else {
                    continue;
                };
                // Only a row GPUI actually builds reads its command. The cached list
                // is metadata alone, so scrolling past hundreds of evicted or invisible
                // rows never copies their commands or retained output (R5).
                let command = weak
                    .read_with(cx, |pane, _| pane.command_for_visible_block_row(row.id))
                    .unwrap_or_default();
                items.push(block_row_element(
                    VisibleBlockRow {
                        row,
                        command,
                        selected: selected == Some(index),
                        details_open: details == Some(row.id),
                        face: match (details, narrow) {
                            (None, _) => BlockRowFace::Full,
                            (Some(_), false) => BlockRowFace::Untimed,
                            (Some(_), true) => BlockRowFace::Short,
                        },
                    },
                    row_height,
                    &weak,
                    metrics,
                    strings,
                ));
            }
            items
        })
        .track_scroll(scroll)
        .h(list_height)
        .w_full()
        .debug_selector(|| "terminal.blocks.rows".to_owned());
        region.child(
            div()
                .relative()
                .flex_none()
                .h(list_height)
                .w_full()
                .overflow_hidden()
                .child(list)
                .child(crate::app::scrollbar::for_list(
                    "terminal.blocks.scroll",
                    &self.block_list_scroll,
                )),
        )
    }

    /// The tombstone of details whose block has fallen out of the bounded book (R2).
    ///
    /// The copies are gone with the text, so they are not drawn as dead controls and
    /// the keyboard has no detail-action layer here. Rerun stays visible but disabled
    /// with the real reason: hiding the end of an open details view would look as if
    /// the panel itself had vanished.
    fn gone_block_details_view(
        &self,
        id: CommandBlockId,
        metrics: Metrics,
        strings: &crate::app::copy::Strings,
    ) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .pt(metrics.scale(spacing::HAIRLINE))
            .debug_selector(move || format!("terminal.block.detail.{}", id.get()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(|| "terminal.block.detail.status".to_owned())
                    .child(
                        components::compact_button_with_state(
                            strings.terminal_block_rerun,
                            components::Variant::Ghost,
                            components::ControlState::Disabled,
                            metrics,
                        )
                        .id("terminal.block.detail.rerun")
                        .debug_selector(|| "terminal.block.detail.rerun".to_owned()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "terminal.block.detail.rerun_reason".to_owned())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .child(SharedString::from(strings.terminal_rerun_gone.to_owned())),
                    ),
            )
    }

    /// Keep actions visible while the command and its retained output scroll
    /// as one document. The command can span arbitrarily many lines.
    fn block_details_view(
        &self,
        block: CommandBlock,
        metrics: Metrics,
        upward: bool,
        narrow: bool,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = block.id;
        let strings = self.locale.strings();
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let header = self.block_detail_actions_row(&block, metrics, upward, narrow, viewport, cx);
        let command = if block.command.trim().is_empty() {
            SharedString::from(ux.block_command_missing)
        } else {
            SharedString::from(block.command)
        };
        let scroll = self.block_output_scroll.clone();
        let mut reader = div()
            .id(("terminal.block.reader", id.get()))
            .track_scroll(&scroll)
            .overflow_y_scroll()
            .size_full()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::TIGHT))
            .debug_selector(|| "terminal.block.detail.reader".to_owned())
            .child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .font_family(monospace_family())
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                    .debug_selector(|| "terminal.block.detail.command".to_owned())
                    .child(command),
            );
        if block.output_omitted {
            reader = reader.child(
                div()
                    .flex_none()
                    .debug_selector(|| "terminal.block.detail.omitted".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .child(strings.terminal_block_omitted),
            );
        }
        if !block.output.is_empty() {
            reader = reader.child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .debug_selector(|| "terminal.block.detail.output".to_owned())
                    .font_family(monospace_family())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                    .child(SharedString::from(block.output)),
            );
        } else if !block.output_omitted {
            reader = reader.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(if block.status == BlockStatus::Running {
                        ux.block_waiting
                    } else {
                        ux.block_empty_output
                    }),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .debug_selector(move || format!("terminal.block.detail.{}", id.get()))
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(reader)
                    .child(crate::app::scrollbar::bar(
                        "terminal.block.reader.scroll",
                        scroll,
                    )),
            )
    }

    /// The keyboard ring of the detail control the keyboard is on (ADR-6).
    fn detail_ring(selected: bool) -> Vec<BoxShadow> {
        if selected {
            vec![BoxShadow {
                color: theme::faded(theme::swatch(shell_palette::FOCUS_RING), 0.55).into(),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(SEARCH_FOCUS_HALO),
            }]
        } else {
            Vec::new()
        }
    }

    /// The details' actions on one wrapping line: run again, send to the assistant
    /// when it is on, and "More" for the copies and the note (R5).
    ///
    /// Two labelled buttons at most stand in the open details; the rest are one
    /// press away in the menu, which the keyboard reaches the same way. Run again is
    /// disabled with its reason beside it when it cannot run, not hidden.
    fn block_detail_actions_row(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        upward: bool,
        narrow: bool,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = block.id;
        let strings = self.locale.strings();
        let rerun_reason = self.rerun_block_reason(id);
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let mut row = div()
            .flex()
            .flex_none()
            .when(!narrow, |row| row.flex_wrap())
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(if narrow {
                spacing::HAIRLINE
            } else {
                spacing::NARROW
            }))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::NARROW))
            .border_b_1()
            .border_color(theme::swatch(shell_palette::BORDER))
            .debug_selector(|| "terminal.block.detail.actions".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .map(|status| {
                        // A long time gives way to the actions.
                        if narrow {
                            status.min_w_0().overflow_hidden().whitespace_nowrap()
                        } else {
                            status.flex_none()
                        }
                    })
                    .mr_auto()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "terminal.block.detail.status".to_owned())
                    .child(if narrow {
                        block_status_short(block.status, metrics)
                    } else {
                        block_status(block.status, strings, metrics)
                    })
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                            .debug_selector(|| "terminal.block.detail.duration".to_owned())
                            .child(SharedString::from(duration_label(block.duration))),
                    ),
            );
        // In a narrow panel the actions stay on one line as icons, named by tooltips.
        let face = |icon: Icon, label: &'static str| {
            if narrow {
                components::icon_only_button(icon, metrics)
            } else {
                components::compact_button(label, components::Variant::Ghost, metrics)
            }
        };
        for (index, action) in self.detail_actions().into_iter().enumerate() {
            let selected = self.blocks_focused && self.blocks_part == BlocksPart::Detail(index);
            let ring = Self::detail_ring(selected);
            row = row.child(match action {
                DetailAction::EditCommand | DetailAction::Rerun => {
                    let edit = action == DetailAction::EditCommand;
                    let (label, selector, variant, disabled) = if edit {
                        (
                            crate::app::copy::terminal_linkage_ux::terminal_linkage_for(
                                self.locale,
                            )
                            .block_edit,
                            "terminal.block.detail.edit",
                            components::Variant::Ghost,
                            block.status == BlockStatus::Running,
                        )
                    } else {
                        (
                            strings.terminal_block_rerun,
                            "terminal.block.detail.rerun",
                            components::Variant::Ghost,
                            rerun_reason.is_some(),
                        )
                    };
                    let state = if disabled {
                        components::ControlState::Disabled
                    } else {
                        components::ControlState::Resting
                    };
                    if narrow {
                        let icon = if edit { Icon::Pencil } else { Icon::Play };
                        components::icon_only_button_with_state(icon, state, metrics)
                    } else {
                        components::compact_button_with_state(label, variant, state, metrics)
                    }
                    .shadow(ring)
                    .id(selector)
                    .debug_selector(move || selector.to_owned())
                    .when(narrow, |control| {
                        control.tooltip(components::tooltip(label))
                    })
                    .when(!disabled, |control| {
                        control.on_click(cx.listener(move |this, _, _, cx| {
                            this.run_detail_action(id, action, cx);
                        }))
                    })
                    .into_any_element()
                }
                DetailAction::AskAi => face(Icon::Sparkle, ux.block_ask)
                    .shadow(ring)
                    .id("terminal.block.detail.ask_ai")
                    .tooltip(components::tooltip(
                        crate::app::copy::ai_for(self.locale).terminal_ask_block,
                    ))
                    .debug_selector(|| "terminal.block.detail.ask_ai".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.run_detail_action(id, DetailAction::AskAi, cx);
                    }))
                    .into_any_element(),
                DetailAction::Explain | DetailAction::Fix => {
                    let (label, icon, selector) = if action == DetailAction::Explain {
                        (
                            ux.block_explain_label,
                            Icon::Info,
                            "terminal.block.detail.explain",
                        )
                    } else {
                        (
                            ux.block_fix_label,
                            Icon::Settings,
                            "terminal.block.detail.fix",
                        )
                    };
                    face(icon, label)
                        .shadow(ring)
                        .id(selector)
                        .debug_selector(move || selector.to_owned())
                        .tooltip(components::tooltip(if action == DetailAction::Explain {
                            ux.block_explain
                        } else {
                            ux.block_fix
                        }))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.run_detail_action(id, action, cx);
                        }))
                        .into_any_element()
                }
                DetailAction::More => self
                    .block_more_control(block, metrics, ring, upward, viewport, cx)
                    .into_any_element(),
            });
        }
        row.child(
            components::icon_only_button(Icon::Close, metrics)
                .id("terminal.block.detail.close")
                .debug_selector(|| "terminal.block.detail.close".to_owned())
                .tooltip(components::tooltip(ux.block_collapse))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.block_details == Some(id) {
                        this.dismiss_block_details();
                        cx.notify();
                    }
                })),
        )
        .when_some(rerun_reason, |row, reason| {
            row.child(
                div()
                    .w_full()
                    .debug_selector(|| "terminal.block.detail.rerun_reason".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .child(SharedString::from(reason.to_owned())),
            )
        })
    }

    /// The details' "More" button and, while it is open, its menu: copy the command,
    /// the output or both, and save the block to a note (R5).
    ///
    /// The menu floats beside the button, above it when the panel rests on the bottom
    /// edge and below it when the panel is at the top, so it opens towards the grid
    /// rather than past the window.
    fn block_more_control(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        ring: Vec<BoxShadow>,
        upward: bool,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let button = components::icon_only_button(Icon::More, metrics)
            .shadow(ring)
            .id("terminal.block.detail.more")
            .debug_selector(|| "terminal.block.detail.more".to_owned())
            .tooltip(components::tooltip(ux.block_more))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.block_more_open = !this.block_more_open;
                cx.notify();
            }));
        let mut wrapper = div().relative().flex_none().child(button);
        if self.block_more_open {
            self.block_menus_drawn.set(BlockMenusDrawn {
                more: true,
                ..self.block_menus_drawn.get()
            });
            let menu = self.block_more_menu(block, metrics, cx);
            wrapper = wrapper.child(block_popover(
                "terminal.block.detail.more.backdrop",
                PopoverPlace {
                    right: true,
                    upward,
                },
                viewport,
                menu,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.block_more_open = false;
                    if matches!(this.blocks_part, BlocksPart::DetailMenu(_)) {
                        this.blocks_part = BlocksPart::Detail(this.detail_actions().len() - 1);
                    }
                    cx.notify();
                }),
                metrics,
            ));
        }
        wrapper
    }

    /// The card of the details' "More" menu.
    fn block_more_menu(
        &self,
        block: &CommandBlock,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = block.id;
        let strings = self.locale.strings();
        let mut menu = components::menu_card("terminal.block.detail.more.menu", metrics);
        for (index, item) in self.detail_menu_items().into_iter().enumerate() {
            let (label, icon, selector) = match item {
                DetailMenuItem::CopyCommand => (
                    strings.terminal_block_copy_command,
                    Icon::Copy,
                    "terminal.block.detail.copy_command",
                ),
                DetailMenuItem::CopyOutput => (
                    if block.output_omitted {
                        strings.terminal_block_copy_output_retained
                    } else {
                        strings.terminal_block_copy_output
                    },
                    Icon::Copy,
                    "terminal.block.detail.copy_output",
                ),
                DetailMenuItem::CopyBoth => (
                    if block.output_omitted {
                        strings.terminal_block_copy_both_retained
                    } else {
                        strings.terminal_block_copy_both
                    },
                    Icon::Copy,
                    "terminal.block.detail.copy_both",
                ),
                DetailMenuItem::SaveNote => (
                    crate::app::copy::notes_for(self.locale).terminal_save_block,
                    Icon::File,
                    "terminal.block.detail.save_note",
                ),
            };
            let selected = self.blocks_focused && self.blocks_part == BlocksPart::DetailMenu(index);
            menu = menu.child(
                components::menu_entry_selected(
                    label,
                    selector,
                    Some(icon),
                    true,
                    false,
                    selected,
                    metrics,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.run_detail_menu_item(id, item, cx);
                })),
            );
        }
        menu
    }

    /// The block list's own header: the five filters as directly selectable
    /// switches (R2).
    ///
    /// They are the tabs every other page has, so the current condition is read off the
    /// header itself rather than remembered;
    /// the keyboard's filter is ringed while the panel holds the keyboard. A panel too
    /// narrow for the five on one line folds them into one drop-down (R5).
    fn block_header(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .h(block_header_height(metrics))
            .debug_selector(|| "terminal.blocks.header".to_owned());
        if self.block_filters_folded.get() {
            header = header.child(self.block_filter_dropdown(metrics, strings, viewport, cx));
        } else {
            let mut tabs = components::page_tabs(metrics);
            for (index, filter) in BLOCK_FILTERS.iter().enumerate() {
                let filter = *filter;
                let on = self.block_filter == filter;
                let ringed = self.blocks_focused
                    && self.blocks_part == BlocksPart::Filters
                    && self.block_filter_cursor == index;
                let key = match filter {
                    BlockFilter::All => "all",
                    BlockFilter::Running => "running",
                    BlockFilter::Unknown => "unknown",
                    BlockFilter::Failed => "failed",
                    BlockFilter::ExitedZero => "zero",
                };
                tabs = tabs.child(
                    components::page_tab(filter_name(filter, strings), on, metrics)
                        .id(SharedString::from(format!("terminal.blocks.filter.{key}")))
                        .debug_selector(move || format!("terminal.blocks.filter.{key}"))
                        .when(ringed, |tab| tab.shadow(Self::detail_ring(true)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.set_block_filter(filter, cx);
                        })),
                );
            }
            header = header.child(tabs);
        }
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        // The number is a result: with no search and no filter it would only be a total.
        let narrowed = !self.search_query.is_empty() || self.block_filter != BlockFilter::All;
        let count = narrowed.then(|| {
            let count = crate::app::copy::fill(
                ux.block_count,
                &[("count", &self.listed_row_count().to_string())],
            );
            div()
                .truncate()
                .debug_selector(|| "terminal.blocks.condition".to_owned())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                .child(SharedString::from(count))
        });
        header
            .child(div().min_w_0().flex_1().text_right().children(count))
            .child(
                components::icon_only_button(Icon::Minimize, metrics)
                    .id("terminal.blocks.hide")
                    .debug_selector(|| "terminal.blocks.hide".to_owned())
                    .tooltip(components::tooltip(ux.block_hide))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_presentation(TerminalMode::Classic, cx);
                    })),
            )
    }

    /// The five filters folded into one drop-down for a narrow panel (R5): the chosen
    /// filter's name on a trigger, and while it is open the five as a menu whose
    /// commands are the same filters the chips apply.
    fn block_filter_dropdown(
        &self,
        metrics: Metrics,
        strings: &'static crate::app::copy::Strings,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ux = crate::app::copy::terminal_pane_ux::terminal_pane_ux_for(self.locale);
        let open = self.block_filter_menu_open;
        let ringed = self.blocks_focused && self.blocks_part == BlocksPart::Filters;
        let trigger = components::select_trigger(
            filter_name(self.block_filter, strings),
            None,
            open,
            true,
            components::TriggerShape::default(),
            metrics,
        )
        .when(ringed && !open, |trigger| {
            trigger.shadow(Self::detail_ring(true))
        })
        .id("terminal.blocks.filter")
        .debug_selector(|| "terminal.blocks.filter".to_owned())
        .tooltip(components::tooltip(ux.block_filter))
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.block_filter_menu_open = !this.block_filter_menu_open;
            this.block_filter_cursor = BLOCK_FILTERS
                .iter()
                .position(|filter| *filter == this.block_filter)
                .unwrap_or(0);
            cx.notify();
        }));
        let mut wrapper = div().relative().flex_none().min_w_0().child(trigger);
        if open {
            self.block_menus_drawn.set(BlockMenusDrawn {
                filters: true,
                ..self.block_menus_drawn.get()
            });
            let mut menu = components::menu_card("terminal.blocks.filter.menu", metrics);
            for (index, filter) in BLOCK_FILTERS.iter().copied().enumerate() {
                let selector = match filter {
                    BlockFilter::All => "terminal.blocks.filter.all",
                    BlockFilter::Running => "terminal.blocks.filter.running",
                    BlockFilter::Unknown => "terminal.blocks.filter.unknown",
                    BlockFilter::Failed => "terminal.blocks.filter.failed",
                    BlockFilter::ExitedZero => "terminal.blocks.filter.zero",
                };
                let chosen = self.block_filter == filter;
                let selected = self.blocks_focused
                    && self.blocks_part == BlocksPart::Filters
                    && self.block_filter_cursor == index;
                menu = menu.child(
                    components::menu_entry_selected(
                        filter_name(filter, strings),
                        selector,
                        chosen.then_some(Icon::Check),
                        true,
                        false,
                        selected,
                        metrics,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.block_filter_menu_open = false;
                        this.block_filter_cursor = index;
                        this.set_block_filter(filter, cx);
                        cx.notify();
                    })),
                );
            }
            wrapper = wrapper.child(block_popover(
                "terminal.blocks.filter.backdrop",
                PopoverPlace {
                    right: false,
                    upward: false,
                },
                viewport,
                menu,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.block_filter_menu_open = false;
                    cx.notify();
                }),
                metrics,
            ));
        }
        wrapper
    }
}

/// A menu floating beside the panel control that opened it, over a backdrop that
/// closes it when the pointer presses anywhere else (R5).
///
/// The anchor is a point at one corner of the control's wrapper, so the menu opens
/// beside the control wherever the panel has scrolled it; the window keeps it inside
/// by switching sides when there is no room.
fn block_popover(
    backdrop: &'static str,
    place: PopoverPlace,
    viewport: gpui::Size<Pixels>,
    menu: gpui::Div,
    close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    metrics: Metrics,
) -> gpui::Div {
    let corner = match (place.upward, place.right) {
        (true, true) => gpui::Corner::BottomRight,
        (true, false) => gpui::Corner::BottomLeft,
        (false, true) => gpui::Corner::TopRight,
        (false, false) => gpui::Corner::TopLeft,
    };
    let gap = metrics.scale(spacing::HAIRLINE);
    let anchor = div()
        .absolute()
        .w(px(0.0))
        .h(px(0.0))
        .when(place.right, |anchor| anchor.right_0())
        .when(!place.right, |anchor| anchor.left_0())
        .when(place.upward, |anchor| anchor.top_0())
        .when(!place.upward, |anchor| anchor.bottom_0());
    anchor
        .child(
            gpui::deferred(
                gpui::anchored().position(gpui::Point::default()).child(
                    div()
                        .id(backdrop)
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .on_any_mouse_down(move |event, window, cx| {
                            cx.stop_propagation();
                            close(event, window, cx);
                        }),
                ),
            )
            .with_priority(3),
        )
        .child(
            gpui::deferred(
                gpui::anchored()
                    .anchor(corner)
                    .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .occlude()
                            .when(place.upward, |card| card.pb(gap))
                            .when(!place.upward, |card| card.pt(gap))
                            .child(menu),
                    ),
            )
            .with_priority(4),
        )
}

/// A filter's name in the pane's language.
fn filter_name(filter: BlockFilter, strings: &crate::app::copy::Strings) -> &'static str {
    match filter {
        BlockFilter::All => strings.terminal_filter_all,
        BlockFilter::Running => strings.terminal_filter_running,
        BlockFilter::Unknown => strings.terminal_filter_unknown,
        BlockFilter::Failed => strings.terminal_filter_failed,
        BlockFilter::ExitedZero => strings.terminal_filter_zero,
    }
}

/// One row of the virtualized block list (R2, R5).
///
/// A row is the status mark and its text, the one-line command summary, the known
/// duration and the details entry - nothing more: the copy and rerun actions live
/// in the details, where the whole command is read before it is copied or sent
/// again. The row itself and its details entry are the same toggle, so the pointer
/// has one target rather than two that disagree.
///
/// The click goes through the weak entity because the virtualized list builds rows
/// outside the render borrow; the action is the same `toggle_block_details` the
/// keyboard's Enter activates, so the two paths cannot diverge (ADR-5).
fn block_row_element(
    visible: VisibleBlockRow<'_>,
    row_height: Pixels,
    weak: &WeakEntity<TerminalPane>,
    metrics: Metrics,
    strings: &crate::app::copy::Strings,
) -> gpui::Stateful<gpui::Div> {
    let VisibleBlockRow {
        row,
        command,
        selected,
        details_open,
        face,
    } = visible;
    let id = row.id;
    let command = if command.is_empty() {
        strings.terminal_rerun_empty.to_owned()
    } else {
        command
    };
    let command = components::line_text(command);
    let weak_row = weak.clone();
    let weak_details = weak.clone();
    let toggle = move |_event: &gpui::ClickEvent, _window: &mut Window, cx: &mut App| {
        let _ = weak_row.update(cx, |pane, cx| pane.toggle_block_details(id, cx));
    };
    let state = if selected || details_open {
        components::ControlState::Selected
    } else {
        components::ControlState::Resting
    };
    block_row(state, *row, command, face, strings, metrics)
        .id(SharedString::from(format!(
            "terminal.block.row.{}",
            id.get()
        )))
        .h(row_height)
        // The keyboard can be on another row than the one whose details are open.
        .when(selected, |row| {
            row.border_color(theme::swatch(shell_palette::FOCUS_RING))
        })
        .debug_selector(move || format!("terminal.block.{}", id.get()))
        .on_click(toggle)
        .child(
            components::icon_only_button(
                if details_open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics,
            )
            .id(SharedString::from(format!(
                "terminal.block.details.{}",
                id.get()
            )))
            .debug_selector(move || format!("terminal.block.details.{}", id.get()))
            .tooltip(components::tooltip(strings.terminal_block_details))
            .on_click(move |_event, _window, cx| {
                // The row under the button is the same toggle; a click must not
                // reach it, or the details would open and close in one press.
                cx.stop_propagation();
                let _ = weak_details.update(cx, |pane, cx| pane.toggle_block_details(id, cx));
            }),
        )
}

fn block_status_label(status: BlockStatus, strings: &crate::app::copy::Strings) -> String {
    match status {
        BlockStatus::Running => strings.terminal_block_running.to_owned(),
        BlockStatus::Unknown => strings.terminal_block_unknown.to_owned(),
        BlockStatus::Exited(code) => format!("{} {code}", strings.terminal_block_exit),
    }
}

/// The height of the panel's header: the track its filters stand in.
pub(super) fn block_header_height(metrics: Metrics) -> Pixels {
    metrics.compact_control_height()
        + metrics.space(spacing::HALF) * 2.0
        + px(components::HAIRLINE_WIDTH * 2.0)
}

/// One command in a list of them: how it ended, its first line and what `face`
/// has room for.
///
/// The panel over a terminal and the drawer's page both draw it, so a command looks the
/// same in either. The caller adds the id, the height, the press and its own buttons.
pub(in crate::app) fn block_row(
    state: components::ControlState,
    row: CommandBlockMeta,
    command: gpui::StyledText,
    face: BlockRowFace,
    strings: &crate::app::copy::Strings,
    metrics: Metrics,
) -> gpui::Div {
    components::compact_row_frame(state, false, metrics)
        .overflow_hidden()
        .cursor_pointer()
        .child(if face == BlockRowFace::Short {
            block_status_short(row.status, metrics)
        } else {
            block_status(row.status, strings, metrics).min_w(metrics.scale(BLOCK_STATUS_WIDTH))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(monospace_family())
                .text_size(metrics.label_size())
                .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                .debug_selector(|| "terminal.block.command".to_owned())
                .child(command),
        )
        .when(face == BlockRowFace::Full, |line| {
            line.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(shell_palette::TEXT_MUTED))
                    .map(|timing| {
                        if row.status == BlockStatus::Running {
                            timing.child(components::loading_indicator(metrics))
                        } else {
                            timing.child(SharedString::from(duration_label(row.duration)))
                        }
                    }),
            )
        })
}

/// A command's status as every list states one: a mark told apart by its shape, and its
/// words. A non-zero exit is also heavier.
pub(in crate::app) fn block_status(
    status: BlockStatus,
    strings: &crate::app::copy::Strings,
    metrics: Metrics,
) -> gpui::Div {
    let tone = block_tone(status);
    components::status_words(block_status_label(status, strings), tone, metrics)
        .when(tone == Tone::Danger, |words| {
            words.font_weight(FontWeight::SEMIBOLD)
        })
}

/// [`block_status`] without its words: the mark, and the exit code of a command that ended.
/// The caller has the words in a tooltip or in the details beside it.
pub(in crate::app) fn block_status_short(status: BlockStatus, metrics: Metrics) -> gpui::Div {
    let tone = block_tone(status);
    let code = match status {
        BlockStatus::Exited(code) => code.to_string(),
        BlockStatus::Running | BlockStatus::Unknown => String::new(),
    };
    components::status_words(code, tone, metrics)
        .min_w(metrics.scale(BLOCK_STATUS_SHORT_WIDTH))
        .when(tone == Tone::Danger, |words| {
            words.font_weight(FontWeight::SEMIBOLD)
        })
}

fn block_tone(status: BlockStatus) -> Tone {
    match status {
        BlockStatus::Exited(0) => Tone::Positive,
        BlockStatus::Exited(_) => Tone::Danger,
        BlockStatus::Unknown => Tone::Warning,
        BlockStatus::Running => Tone::Accent,
    }
}

pub(in crate::app) fn duration_label(duration: Option<std::time::Duration>) -> String {
    let Some(duration) = duration else {
        return "\u{2014}".to_owned();
    };
    // Each step keeps two units at most, so a long build reads "12 min 5 s" rather
    // than "725.3 s", and a command too quick to time does not claim it took nothing.
    let millis = duration.as_millis();
    let seconds = duration.as_secs();
    if millis == 0 {
        "<1 ms".to_owned()
    } else if millis < 1000 {
        format!("{millis} ms")
    } else if seconds < 60 {
        format!("{:.1} s", millis as f64 / 1000.0)
    } else if seconds < 3600 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{} h {} min", seconds / 3600, (seconds % 3600) / 60)
    }
}
