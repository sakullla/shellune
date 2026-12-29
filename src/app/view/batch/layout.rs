//! How the surfaces of the task centre share the page: what stays above the scroll, the two
//! panes that take the height that is left, and the cards in them.

use super::*;
use shellune_core::HostRun;

/// The least height of the two panes; in a lower window the page scrolls instead.
const PANES_MIN_HEIGHT: f32 = 250.0;
/// What an output card needs besides its step times and its reason.
const OUTPUT_CARD_MIN_HEIGHT: f32 = 170.0;
/// The height of one step time.
const TIMELINE_ROW_HEIGHT: f32 = 24.0;
/// The height a changed host key takes above the output, with both fingerprints.
const CHANGED_KEY_HEIGHT: f32 = 250.0;
/// The height any other question takes there.
const QUESTION_HEIGHT: f32 = 90.0;
/// The least height of a list of entries that fills the page.
const ENTRIES_MIN_HEIGHT: f32 = 150.0;
/// The part of the width the first of the two panes takes.
const FIRST_PANE_SHARE: f32 = 0.42;
/// The least height of an output that fills its card.
const OUTPUT_MIN_HEIGHT: f32 = 72.0;
/// The tallest the step times grow under an output that fills its card.
const TIMELINE_MAX_HEIGHT: f32 = 116.0;
/// The tallest a reason grows above an output that fills its card.
const REASON_MAX_HEIGHT: f32 = 72.0;
/// The least width of the words of an overview before its commands move under them.
const OVERVIEW_WORDS_MIN_WIDTH: f32 = 280.0;
/// The least width of a host's name before the commands of its output move under it.
const OUTPUT_TITLE_MIN_WIDTH: f32 = 160.0;

/// What [`ShelluneView::batch_output_card`] shows of one host.
pub(super) struct OutputCard<'a> {
    pub(super) prefix: &'static str,
    pub(super) host: Option<&'a HostRun>,
    pub(super) actions: Div,
    pub(super) output: Div,
    pub(super) notes: Vec<Div>,
    pub(super) timeline: Vec<Div>,
    pub(super) timeline_scroll: gpui::ScrollHandle,
    /// Whether the card takes the height of its pane, with the output taking what is left.
    pub(super) fill: bool,
}

impl ShelluneView {
    /// What stands between the title and the scrolled body, so it is always in view: the
    /// switch where the title line has no room for it, and the state of a run.
    pub(super) fn batch_pinned(
        &self,
        overview: Option<Div>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let metrics = self.metrics();
        let switch = (!self.batch_inline_tabs()).then(|| self.batch_surface_switch(cx));
        (switch.is_some() || overview.is_some()).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .px(metrics.space(components::PAGE_MARGIN))
                .pb(metrics.space(spacing::SNUG))
                .children(switch)
                .children(overview)
        })
    }

    /// The scrolled body of a surface: as tall as the page, or taller where its content is.
    pub(super) fn batch_body(&self) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .flex_grow()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(components::PAGE_MARGIN))
            .pb(metrics.space(spacing::BASE))
    }

    /// The least height, before zoom, at which the output pane of `host` shows all its parts.
    pub(super) fn batch_output_min_height(
        host: Option<&HostRun>,
        question: Option<&crate::app::batch::BatchQuestion>,
    ) -> f32 {
        use crate::app::batch::BatchQuestion;
        let steps = host.map_or(0, |host| host.steps().len());
        let reason = host.and_then(results::failure_detail).is_some();
        OUTPUT_CARD_MIN_HEIGHT
            + (TIMELINE_ROW_HEIGHT * steps as f32).min(TIMELINE_MAX_HEIGHT)
            + if reason { REASON_MAX_HEIGHT } else { 0.0 }
            + match question {
                Some(BatchQuestion::HostKey {
                    previous: Some(_), ..
                }) => CHANGED_KEY_HEIGHT,
                Some(_) => QUESTION_HEIGHT,
                None => 0.0,
            }
    }

    /// Two panes side by side over the height the page has left. Each scrolls on its own.
    ///
    /// They are laid out inside a box of a known height, so a long list or output in them
    /// never makes the page taller. `least` is the height, before zoom, the second one needs.
    pub(super) fn batch_panes(&self, first: Option<Div>, second: Option<Div>, least: f32) -> Div {
        let metrics = self.metrics();
        let both = first.is_some() && second.is_some();
        div()
            .relative()
            .flex_1()
            .w_full()
            .min_h(metrics.scale(least.max(PANES_MIN_HEIGHT)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .gap(metrics.space(spacing::SNUG))
                    .children(first.map(|pane| {
                        let pane = pane.h_full().min_w_0();
                        if both {
                            pane.flex_none().w(gpui::relative(FIRST_PANE_SHARE))
                        } else {
                            pane.flex_1()
                        }
                    }))
                    .children(second.map(|pane| pane.h_full().flex_1().min_w_0())),
            )
    }

    /// A list of entry cards over the height that is left, with its scrollbar.
    pub(super) fn batch_entries(
        &self,
        list: gpui::UniformList,
        scroll: &gpui::UniformListScrollHandle,
        bar: &'static str,
        height: Option<gpui::Pixels>,
    ) -> Div {
        let metrics = self.metrics();
        crate::app::view::home::entry_list_frame(metrics)
            .map(|frame| match height {
                Some(height) => frame.flex_none().h(height),
                None => frame.flex_1().min_h(metrics.scale(ENTRIES_MIN_HEIGHT)),
            })
            .child(div().absolute().inset_0().child(list.size_full()))
            .child(crate::app::scrollbar::for_list(bar, scroll))
    }

    /// The hosts of a run in one card: what narrows them, then their rows.
    ///
    /// `height` is that of the rows where the card does not fill its pane.
    pub(super) fn batch_hosts_card(
        &self,
        controls: Vec<AnyElement>,
        rows: AnyElement,
        height: Option<gpui::Pixels>,
    ) -> Div {
        let metrics = self.metrics();
        components::table_card(metrics)
            .when(!controls.is_empty(), |card| {
                card.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .p(metrics.space(spacing::TIGHT))
                        .children(controls),
                )
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_h_0()
                    .overflow_hidden()
                    .map(|area| match height {
                        Some(height) => area.flex_none().h(height),
                        None => area.flex_1(),
                    })
                    .child(rows),
            )
    }

    /// The output of one host in a card: who it is, why it failed, what it printed and when
    /// its steps ran.
    pub(super) fn batch_output_card(&self, parts: OutputCard<'_>) -> Div {
        let OutputCard {
            prefix,
            host,
            actions,
            output,
            notes,
            timeline,
            timeline_scroll,
            fill,
        } = parts;
        let metrics = self.metrics();
        let ux = copy::ux();
        let title = div()
            .flex()
            .flex_1()
            .items_center()
            .min_w(metrics.scale(OUTPUT_TITLE_MIN_WIDTH))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(move || format!("{prefix}.output.host"))
            .children(host.map(|host| {
                div()
                    .flex_initial()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.emphasis_size())
                    .font_weight(metrics.title_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(host.target().label().to_owned())
            }))
            .children(host.map(|host| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(host.target().destination())
            }));
        let reason = host.and_then(results::failure_detail).map(|reason| {
            div()
                .id(SharedString::from(format!("{prefix}.output.reason")))
                .debug_selector(move || format!("{prefix}.output.reason"))
                .flex_none()
                .when(fill, |reason| {
                    reason
                        .max_h(metrics.scale(REASON_MAX_HEIGHT))
                        .overflow_y_scroll()
                })
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(redact_batch_text(reason))
        });
        let bar = SharedString::from(format!("{prefix}.timeline.scroll"));
        let steps = div()
            .id(SharedString::from(format!("{prefix}.timeline.steps")))
            .flex()
            .flex_col()
            .when(fill, |steps| {
                steps
                    .max_h(metrics.scale(TIMELINE_MAX_HEIGHT))
                    .track_scroll(&timeline_scroll)
                    .overflow_y_scroll()
            })
            .children(timeline);
        components::card(metrics)
            .debug_selector(move || format!("{prefix}.output.card"))
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(title)
                    .child(actions.flex_none()),
            )
            .children(notes)
            .children(reason)
            .child(if fill {
                output
                    .flex_1()
                    .min_h(metrics.scale(OUTPUT_MIN_HEIGHT))
                    .h_auto()
            } else {
                output
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(move || format!("{prefix}.timeline"))
                    .child(components::section_label(ux.batch_run_timeline, metrics))
                    .child(div().relative().child(steps).when(fill, |area| {
                        area.child(crate::app::scrollbar::bar(bar, timeline_scroll))
                    })),
            )
    }

    /// Which host failed at which step and why, for the overview of a run: the chosen host
    /// where it failed, else the first that did.
    pub(super) fn batch_failure_line(
        &self,
        prefix: &'static str,
        run: &shellune_core::BatchRun,
        selected: Option<HostId>,
    ) -> Option<Div> {
        let ux = copy::ux();
        let failed = |host: &&HostRun| BatchHostFilter::Failed.matches(host.state());
        let record = selected
            .and_then(|id| run.host(id))
            .filter(failed)
            .or_else(|| run.hosts().iter().find(failed))?;
        let step = record
            .steps()
            .iter()
            .find(|step| matches!(step.state(), StepState::Failed | StepState::Interrupted))
            .or_else(|| {
                record
                    .steps()
                    .iter()
                    .find(|step| !step.state().is_successful())
            });
        let mut label = vec![record.target().label().to_owned()];
        if let Some(step) = step {
            label.push(copy::fill(
                ux.batch_run_step,
                &[("index", &(step.index() + 1).to_string())],
            ));
        }
        label.push(host_state_text(record.state(), ux).to_owned());
        if let Some(code) = step.and_then(shellune_core::StepRun::exit) {
            label.push(copy::fill(ux.batch_exit, &[("code", &code.to_string())]));
        }
        if let Some(reason) = step
            .and_then(shellune_core::StepRun::detail)
            .filter(|reason| Some(*reason) != record.detail())
            .or_else(|| results::failure_detail(record))
        {
            label.push(redact_batch_text(reason));
        }
        let index = step.map_or(0, shellune_core::StepRun::index);
        Some(
            div()
                .flex_none()
                .min_w_0()
                .line_clamp(2)
                .text_size(self.metrics().label_size())
                .text_color(theme::swatch(palette::DANGER))
                .debug_selector(move || format!("{prefix}.problem_step.{index}"))
                .child(label.join(" · ")),
        )
    }

    /// The first line of a run's overview: its name, its state in words and its figures,
    /// with the commands that act on it at the end.
    pub(super) fn batch_overview_line(
        &self,
        name: Option<Stateful<Div>>,
        state: Div,
        facts: Vec<Div>,
        actions: Vec<AnyElement>,
    ) -> Div {
        let metrics = self.metrics();
        let words = div()
            .flex()
            .flex_1()
            .flex_wrap()
            .items_center()
            .min_w(metrics.scale(OVERVIEW_WORDS_MIN_WIDTH))
            .gap_x(metrics.space(spacing::SNUG))
            .children(name.map(|name| {
                name.min_w_0()
                    .truncate()
                    .text_size(metrics.emphasis_size())
                    .font_weight(metrics.title_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
            }))
            .child(state)
            .children(facts.into_iter().map(|fact| {
                fact.flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
            }));
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .min_h(metrics.compact_control_height())
            .gap(metrics.space(spacing::TIGHT))
            .child(words)
            .when(!actions.is_empty(), |line| {
                line.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .mr(-components::button_inset(
                            components::ButtonSize::Compact,
                            metrics,
                        ))
                        .children(actions),
                )
            })
    }
}
