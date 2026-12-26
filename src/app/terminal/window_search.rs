//! Window scope for the pane find bar. The window supplies weak identities in
//! tab order. Only an explicit jump can activate one of them.
use super::*;
use crate::app::view::ShelluneView;
use shellune_terminal::core::{HistoryCursor, HistoryPattern, SearchLine};
use std::rc::Rc;
use std::sync::Arc;

const RESULT_ROW_HEIGHT: f32 = 34.0;
const VISIBLE_HITS: usize = 3;

pub(crate) struct SearchSource {
    pub pane: WeakEntity<TerminalPane>,
    pub tag: EventTag,
    pub label: String,
}

struct MatchingLine {
    source: Rc<SearchSource>,
    row: SearchLine,
    first: usize,
}

pub(super) struct WindowSearch {
    owner: WeakEntity<ShelluneView>,
    query: String,
    options: SearchOptions,
    pattern: Option<Arc<HistoryPattern>>,
    scan: Option<gpui::Task<()>>,
    searching: bool,
    stale: bool,
    rows: Vec<MatchingLine>,
    total: usize,
    selected: usize,
    scroll: gpui::UniformListScrollHandle,
}

impl WindowSearch {
    fn new(owner: WeakEntity<ShelluneView>) -> Self {
        Self {
            owner,
            query: String::new(),
            options: SearchOptions::default(),
            pattern: None,
            scan: None,
            searching: false,
            stale: false,
            rows: Vec::new(),
            total: 0,
            selected: 0,
            scroll: gpui::UniformListScrollHandle::new(),
        }
    }

    fn row(&self, index: usize) -> Option<&MatchingLine> {
        if index >= self.total {
            return None;
        }
        self.rows.get(
            self.rows
                .partition_point(|row| row.first <= index)
                .checked_sub(1)?,
        )
    }

    pub(super) fn note(&self) -> SearchNote {
        if self.stale {
            return SearchNote::Stale;
        }
        let total = self.total;
        let position = if total == 0 { 0 } else { self.selected + 1 };
        if self.searching {
            SearchNote::Updating { position, total }
        } else if total == 0 {
            SearchNote::Empty
        } else {
            SearchNote::Position { position, total }
        }
    }

    fn select(&mut self, next: usize) {
        let previous = self.selected;
        self.selected = next;
        self.stale = false;
        self.scroll.scroll_to_item(
            next,
            if next > previous {
                gpui::ScrollStrategy::Bottom
            } else {
                gpui::ScrollStrategy::Top
            },
        );
    }

    fn step(&mut self, delta: i32) {
        if self.total > 0 {
            self.select(crate::app::palette::step(
                self.selected,
                delta as isize,
                self.total,
            ));
        }
    }
}

impl TerminalPane {
    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_window_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_window_search(window, cx);
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn captured_search_sources(&self) -> usize {
        self.window_search
            .as_ref()
            .filter(|state| !state.searching)
            .map(|state| {
                state
                    .rows
                    .iter()
                    .map(|hit| hit.source.pane.entity_id())
                    .collect::<std::collections::HashSet<_>>()
                    .len()
            })
            .unwrap_or_default()
    }

    pub(super) fn toggle_window_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_search.take().is_none() {
            let Some(view) = window.root::<ShelluneView>().flatten() else {
                return;
            };
            self.window_search = Some(WindowSearch::new(view.downgrade()));
            self.search_hits.clear();
            self.search_mark = None;
            self.search_error = None;
            self.output_search_pending = false;
        } else {
            self.refresh_search(true);
        }
        self.blocks_focused = false;
        self.focus_search_query(window, cx);
        cx.notify();
    }

    /// Replacing the state drops its task. No detached completion can write
    /// to a later query, including one with the same text after cancellation.
    pub(super) fn invalidate_window_query(&mut self) {
        let Some(state) = self.window_search.as_mut() else {
            return;
        };
        self.output_search_pending = false;
        if state.query != self.search_query || state.options != self.search_options {
            *state = WindowSearch::new(state.owner.clone());
            self.search_error = None;
        }
    }

    // A live pane can be detached and adopted by another window. Discard the
    // entire old result set before the pane is first displayed there.
    pub(super) fn check_search_window(&mut self, window: &Window) {
        if let Some(state) = &self.window_search
            && window
                .root::<ShelluneView>()
                .flatten()
                .is_none_or(|view| view.entity_id() != state.owner.entity_id())
        {
            self.window_search = None;
            self.refresh_search(false);
        }
    }

    #[cfg(test)]
    pub(crate) fn window_search_active(&self) -> bool {
        self.window_search.is_some()
    }

    pub(super) fn start_window_query(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.window_search.as_mut() else {
            return;
        };
        if self.search_query.is_empty() || state.scan.is_some() {
            return;
        }
        state.query.clone_from(&self.search_query);
        state.options = self.search_options;
        state.searching = true;
        let query = state.query.clone();
        let options = state.options;
        let owner = state.owner.clone();
        state.scan = Some(cx.spawn(async move |weak, cx| {
            let compiled = cx
                .background_executor()
                .spawn(async move { HistoryPattern::new(&query, options).map(Arc::new) })
                .await;
            let pattern = match compiled {
                Ok(pattern) => pattern,
                Err(error) => {
                    let _ = weak.update(cx, |pane, cx| {
                        if let Some(state) = &mut pane.window_search {
                            state.searching = false;
                        }
                        pane.search_error = Some(error.reason);
                        cx.notify();
                    });
                    return;
                }
            };
            let Ok(sources) = owner.read_with(cx, |view, cx| view.search_sources(cx)) else {
                return;
            };
            for source in sources {
                let source = Rc::new(source);
                let Ok(Some(mut cursor)) = source
                    .pane
                    .read_with(cx, |pane, _| HistoryCursor::new(&pane.core))
                else {
                    continue;
                };
                loop {
                    let Ok(Some(batch)) = owner.read_with(cx, |view, cx| {
                        if !view.contains_search_source(&source, cx) {
                            return None;
                        }
                        source
                            .pane
                            .read_with(cx, |pane, _| cursor.read(&pane.core))
                            .ok()
                    }) else {
                        break;
                    };
                    if batch.is_empty() {
                        break;
                    }
                    let matcher = pattern.clone();
                    let matches = cx
                        .background_executor()
                        .spawn(async move { matcher.matches(batch) })
                        .await;
                    if matches.is_empty() {
                        continue;
                    }
                    if weak
                        .update(cx, |pane, cx| {
                            let Some(state) = pane.window_search.as_mut() else {
                                return;
                            };
                            state.pattern = Some(pattern.clone());
                            for (row, count) in matches {
                                state.rows.push(MatchingLine {
                                    source: source.clone(),
                                    row,
                                    first: state.total,
                                });
                                state.total += count;
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
            let _ = weak.update(cx, |pane, cx| {
                if let Some(state) = pane.window_search.as_mut() {
                    state.searching = false;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn step_window_result(&mut self, step: i32, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.window_search {
            state.step(step);
            self.block_panel_scrolling.panel.scroll_to_item(1);
            cx.notify();
        }
    }

    pub(super) fn page_window_results(&mut self, down: bool, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.window_search
            && state.total > 0
        {
            state.select(if down {
                (state.selected + VISIBLE_HITS).min(state.total - 1)
            } else {
                state.selected.saturating_sub(VISIBLE_HITS)
            });
            cx.notify();
        }
    }

    /// Repeat the scan against the current tabs without closing the bar or
    /// jumping to an unrelated replacement session at the same list index.
    pub(super) fn refresh_window_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_search.is_some() {
            self.restart_window_scan(cx);
            self.focus_search_query(window, cx);
        }
    }

    // Submit runs while the text field is borrowed. It already has focus.
    fn restart_window_scan(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.window_search.as_mut() else {
            return;
        };
        *state = WindowSearch::new(state.owner.clone());
        self.search_error = None;
        cx.notify();
    }

    pub(super) fn choose_window_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = &self.window_search {
            if state.stale || (state.total == 0 && !state.searching && self.search_error.is_none())
            {
                self.restart_window_scan(cx);
            } else {
                self.jump_to_window_result(state.selected, window, cx);
            }
        }
    }

    fn jump_to_window_result(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.window_search else {
            return;
        };
        let Some(pattern) = state.pattern.clone() else {
            return;
        };
        let Some(hit) = state.row(index) else { return };
        let source = hit.source.clone();
        let owner = state.owner.clone();
        let origin = cx.entity().downgrade();
        // The chosen result can belong to the calling pane. Release its mutable
        // borrow before verifying and moving focus.
        window.defer(cx, move |window, cx| {
            let Ok(Some((query, options, position))) = origin.read_with(cx, |pane, cx| {
                let state = pane.window_search.as_ref()?;
                if !Arc::ptr_eq(&pattern, state.pattern.as_ref()?) {
                    return None;
                }
                let hit = state.row(index)?;
                let position = owner
                    .read_with(cx, |view, cx| {
                        if !view.contains_search_source(&source, cx) {
                            return None;
                        }
                        source
                            .pane
                            .read_with(cx, |target, _| {
                                pattern.resolve(&target.core, &hit.row, index - hit.first)
                            })
                            .ok()
                            .flatten()
                    })
                    .ok()
                    .flatten();
                Some((state.query.clone(), state.options, position))
            }) else {
                return;
            };
            let activated = position.is_some()
                && owner
                    .update(cx, |view, cx| {
                        view.activate_search_source(&source, window, cx)
                    })
                    .unwrap_or(false);
            let Some(position) = position.filter(|_| activated) else {
                let _ = origin.update(cx, |pane, cx| {
                    if let Some(state) = &mut pane.window_search {
                        state.stale = true;
                        cx.notify();
                    }
                });
                return;
            };
            if source.pane.entity_id() != origin.entity_id() {
                let _ = origin.update(cx, |pane, cx| pane.close_search(window, cx));
            }
            let _ = source.pane.update(cx, |target, cx| {
                target.window_search = None;
                if !target.search_open {
                    target.search_scroll = target.core.parked_viewport();
                }
                target.search_open = true;
                target.blocks_focused = false;
                target.search_query = query;
                target.search_cursor = target.search_query.len();
                target.search_selection = None;
                target.sync_to_search_field(cx);
                target.search_options = options;
                target.search_mark = Some(SearchMark::Window {
                    anchor: target.core.anchor_search(position.line, position.column),
                    length: position.length,
                });
                target.search_evicted = false;
                target.refresh_search(false);
                target.reveal_current();
                target.focus_search_query(window, cx);
                cx.notify();
            });
        });
    }

    pub(super) fn window_results(&self, metrics: Metrics, cx: &mut Context<Self>) -> gpui::Div {
        let region = div().flex().flex_col().flex_none().w_full();
        let Some(state) = &self.window_search else {
            return region;
        };
        if state.total == 0 {
            return region;
        }
        let weak = cx.entity().downgrade();
        let height = metrics.scale(RESULT_ROW_HEIGHT);
        let list_height = height * state.total.min(VISIBLE_HITS) as f32;
        let list = uniform_list(
            "terminal.window.results",
            state.total,
            move |range, _, cx| {
                range
                    .filter_map(|index| {
                        let (source, preview, selected) = weak
                            .read_with(cx, |pane, _| {
                                let state = pane.window_search.as_ref()?;
                                let hit = state.row(index)?;
                                let text = state
                                    .pattern
                                    .as_ref()?
                                    .excerpt_with_match(&hit.row, index - hit.first);
                                Some((hit.source.clone(), text, state.selected == index))
                            })
                            .ok()
                            .flatten()?;
                        let pane = weak.clone();
                        let title = &source.label;
                        let (preview, occurrence) = preview;
                        let display = components::highlighted_text(
                            preview.clone(),
                            occurrence.into_iter().collect(),
                        );
                        Some(
                            div()
                                .id(("terminal.window.row", index))
                                .h(height)
                                .w_full()
                                .debug_selector(move || format!("terminal.window.row.{index}"))
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::TIGHT))
                                .px(metrics.scale(spacing::HALF))
                                .text_size(metrics.caption_size())
                                .cursor_pointer()
                                .rounded(metrics.scale(radius::SMALL))
                                .when(selected, |row| {
                                    row.bg(theme::swatch(shell_palette::ACCENT_TINT))
                                })
                                .hover(|s| s.bg(theme::swatch(shell_palette::ACCENT_TINT)))
                                .child(
                                    div()
                                        .w(gpui::relative(0.30))
                                        .flex_none()
                                        .truncate()
                                        .text_color(theme::swatch(if selected {
                                            shell_palette::ACCENT_ON_TINT
                                        } else {
                                            shell_palette::TEXT_SECONDARY
                                        }))
                                        .child(SharedString::from(title.clone())),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(monospace_family())
                                        .text_color(theme::swatch(shell_palette::TEXT_PRIMARY))
                                        .child(display),
                                )
                                .tooltip(components::tooltip(SharedString::from(format!(
                                    "{title} · {preview}"
                                ))))
                                .on_click(move |_, window, cx| {
                                    let _ = pane.update(cx, |pane, cx| {
                                        if pane
                                            .window_search
                                            .as_ref()
                                            .and_then(|s| s.row(index))
                                            .is_some_and(|row| Rc::ptr_eq(&row.source, &source))
                                        {
                                            pane.jump_to_window_result(index, window, cx);
                                        }
                                    });
                                    cx.stop_propagation();
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(state.scroll.clone())
        .h(list_height)
        .w_full();
        region.child(
            div()
                .relative()
                .debug_selector(|| "terminal.window.results".to_owned())
                .h(list_height)
                .flex_none()
                .w_full()
                .overflow_hidden()
                .child(list)
                .child(crate::app::scrollbar::for_list(
                    "terminal.window.scroll",
                    &state.scroll,
                )),
        )
    }
}
