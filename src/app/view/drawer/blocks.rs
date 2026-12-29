//! Command blocks for the current terminal. The list keeps only metadata. Retained
//! output is fetched for one reader or for a deliberate action on a specific block.

use shellune_terminal::core::{HistoryPattern, SearchOptions};
use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Context, Div, Entity, EntityId, FontWeight, KeyDownEvent, ScrollHandle, ScrollStrategy,
    SharedString, Stateful, UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};
use shellune_core::EventTag;
use shellune_terminal::blocks::CommandBlockMeta;
use shellune_terminal::{BlockFilter, BlockStatus, CommandBlock, CommandBlockId, CopyPart};

use super::{ShelluneView, drawer_page, drawer_row_height, drawer_toolbar};
use crate::app::components::{self, Attention, ButtonSize, ControlState, Variant};
use crate::app::copy;
use crate::app::icons::Icon;
use crate::app::scrollbar;
use crate::app::terminal::{
    BlockRowFace, TerminalPane, block_row, block_status, block_status_short, duration_label,
    monospace_family,
};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::view::overlays::DialogRing;
use crate::app::view::shell::PickerItem;
use crate::app::workbench::BottomDrawerTab;

const FILTERS: [BlockFilter; 5] = [
    BlockFilter::All,
    BlockFilter::Running,
    BlockFilter::Failed,
    BlockFilter::ExitedZero,
    BlockFilter::Unknown,
];

/// How much of the drawer the list of commands takes.
const LIST_SHARE: f32 = 0.41;
/// The same in a drawer whose details have no room for all their words.
const NARROW_LIST_SHARE: f32 = 0.42;
/// What the status and the time of a command take at the head of its details.
const HEADER_STATUS_WIDTH: f32 = 100.0;
/// The least height the output of a command is read in under a row of commands, before
/// zoom. A lower page puts all its commands on one row.
const READER_MIN_HEIGHT: f32 = 56.0;

type Source = (EntityId, EventTag);

#[derive(Default)]
pub(in crate::app::view) struct DrawerBlocks {
    source: Option<Source>,
    search: Option<Entity<TextField>>,
    query: String,
    pattern: Option<HistoryPattern>,
    reveal_match: Cell<bool>,
    generation: Option<u64>,
    filter: BlockFilter,
    counts: [usize; FILTERS.len()],
    rows: Rc<[CommandBlockMeta]>,
    // A deliberate choice follows its id as new commands arrive. Until then the
    // reader follows the latest matching command.
    selected: Option<CommandBlockId>,
    scroll: UniformListScrollHandle,
    output_scroll: ScrollHandle,
    ring: DialogRing,
}

#[derive(Clone, Copy)]
struct Choice {
    source: Source,
    id: CommandBlockId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Jump,
    Edit,
    Run,
    Copy(CopyPart),
    AskAi,
    Snippet,
    Runbook,
}

impl DrawerBlocks {
    fn choice(&self) -> Option<Choice> {
        Some(Choice {
            source: self.source?,
            id: self.selected.or_else(|| self.rows.first().map(|r| r.id))?,
        })
    }

    fn index(&self) -> usize {
        self.selected
            .and_then(|id| self.rows.iter().position(|r| r.id == id))
            .unwrap_or(0)
    }

    fn text(&self, text: String) -> gpui::StyledText {
        let Some(pattern) = &self.pattern else {
            return components::line_text(text);
        };
        let ranges = pattern.ranges(&text).take(256).collect();
        components::highlighted_text(text, ranges)
    }

    fn select(&mut self, index: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let previous = self.index();
        if index != previous {
            self.output_scroll = ScrollHandle::new();
            self.reveal_match.set(self.pattern.is_some());
        }
        self.selected = Some(row.id);
        self.scroll.scroll_to_item(
            index,
            if index > previous {
                ScrollStrategy::Bottom
            } else {
                ScrollStrategy::Top
            },
        );
    }

    fn set_filter(&mut self, filter: BlockFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.generation = None;
        }
    }

    fn refresh(&mut self, pane: &TerminalPane, query: &str) {
        let generation = pane.block_generation();
        if self.generation == Some(generation) && self.query == query {
            return;
        }
        let reset = self.generation.is_none() || self.query != query;
        let old = self.choice();
        let prev = self.index();
        let mut rows = pane.matching_command_blocks(query);
        self.counts = FILTERS.map(|f| rows.iter().filter(|row| f.matches(row.status)).count());
        rows.retain(|row| self.filter.matches(row.status));
        self.rows = Rc::from(rows);
        self.generation = Some(generation);
        if self.query != query {
            self.query = query.to_owned();
            self.pattern = if query.is_empty() {
                None
            } else {
                HistoryPattern::new(query, SearchOptions::literal()).ok()
            };
        }
        if reset
            || !self
                .selected
                .is_some_and(|id| self.rows.iter().any(|row| row.id == id))
        {
            self.selected = None;
        }
        if reset || self.choice().map(|c| c.id) != old.map(|c| c.id) {
            self.output_scroll = ScrollHandle::new();
            self.reveal_match.set(self.pattern.is_some());
            self.scroll = UniformListScrollHandle::new();
        } else if self.index() != prev {
            self.scroll
                .scroll_to_item(self.index(), ScrollStrategy::Top);
        }
    }
}

impl ShelluneView {
    fn sync_drawer_blocks(&mut self, pane: &Entity<TerminalPane>, cx: &mut Context<Self>) {
        let source = (pane.entity_id(), pane.read(cx).tag());
        if self.drawer_blocks.source != Some(source) {
            self.drawer_blocks = DrawerBlocks {
                source: Some(source),
                ..DrawerBlocks::default()
            };
        }
        let copy = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let field = self.drawer_blocks.search.get_or_insert_with(|| {
            let field = cx.new(|cx| {
                let mut search = TextField::new(copy.blocks_search, cx);
                search.set_leading_icon(Icon::Search, cx);
                search.set_clearable(true, cx);
                search.set_bubbles_vertical_arrows(true);
                search
            });
            cx.observe(&field, |_, _, cx| cx.notify()).detach();
            field
        });
        field.update(cx, |field, cx| {
            field.set_placeholder(copy.blocks_search, cx)
        });
        let query = if field.read(cx).is_composing() {
            self.drawer_blocks.query.clone()
        } else {
            field.read(cx).text().trim().to_owned()
        };
        self.drawer_blocks.refresh(pane.read(cx), &query);
    }

    fn reset_drawer_blocks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drawer_blocks.set_filter(BlockFilter::All);
        if let Some(search) = &self.drawer_blocks.search {
            search.update(cx, |field, cx| field.set_text("", cx));
            window.focus(search.read(cx).focus_handle());
        }
        cx.notify();
    }

    pub(in crate::app::view) fn escape_drawer_block_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.bottom_drawer_showing(BottomDrawerTab::Blocks)
            || !self.bottom_drawer_holds_focus(window, cx)
        {
            return false;
        }
        let blocks = &self.drawer_blocks;
        if blocks
            .search
            .as_ref()
            .is_some_and(|s| s.read(cx).is_composing())
        {
            return true;
        }
        if blocks.filter == BlockFilter::All
            && blocks
                .search
                .as_ref()
                .is_none_or(|s| s.read(cx).text().is_empty())
        {
            return false;
        }
        self.reset_drawer_blocks(window, cx);
        true
    }

    pub(in crate::app::view) fn drawer_block_focus(&self, cx: &App) -> gpui::FocusHandle {
        self.drawer_blocks
            .search
            .as_ref()
            .map(|s| s.read(cx).focus_handle().clone())
            .unwrap_or_else(|| self.bottom_drawer_focus.clone())
    }

    pub(super) fn drawer_block_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drawer_menu_open() {
            return;
        }
        let blocks = &self.drawer_blocks;
        let mods = event.keystroke.modifiers;
        if mods.alt
            || mods.platform
            || mods.control
            || blocks
                .search
                .as_ref()
                .is_some_and(|s| s.read(cx).is_composing())
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "tab" if blocks.search.is_some() => {
                blocks.ring.step("", mods.shift, window);
                cx.notify();
            }
            "up" | "down" | "pageup" | "pagedown" if !mods.shift && !blocks.rows.is_empty() => {
                let page = (blocks.scroll.0.borrow().base_handle.bounds().size.height
                    / drawer_row_height(self.metrics()))
                .floor()
                .max(1.0) as usize;
                let old = blocks.index();
                let index = match key {
                    "pageup" => old.saturating_sub(page),
                    "pagedown" => old + page,
                    "up" => old.saturating_sub(1),
                    _ => old + 1,
                }
                .min(blocks.rows.len() - 1);
                self.drawer_blocks.select(index);
                cx.notify();
            }
            "enter" if blocks.ring.focused_control(window).is_none() => {
                if !event.is_held
                    && let Some(choice) = blocks.choice()
                {
                    self.drawer_block_action(choice, Action::Jump, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn drawer_block_pane(&self, source: Source, cx: &App) -> Option<Entity<TerminalPane>> {
        if !self.bottom_drawer_showing(BottomDrawerTab::Blocks)
            || self.drawer_blocks.source != Some(source)
        {
            return None;
        }
        self.active
            .and_then(|id| self.pane_for(id))
            .filter(|pane| pane.entity_id() == source.0 && pane.read(cx).tag() == source.1)
            .cloned()
    }

    fn drawer_block_action(
        &mut self,
        choice: Choice,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let copy = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let Some((pane, block)) = self.drawer_block_pane(choice.source, cx).and_then(|pane| {
            let block = pane.read(cx).command_block(choice.id)?;
            Some((pane, block))
        }) else {
            self.toast(Tone::Warning, copy.blocks_gone, None, cx);
            return;
        };
        let has_command = !block.command.trim().is_empty();
        let exit_code = if let BlockStatus::Exited(code) = block.status {
            Some(code)
        } else {
            None
        };
        match action {
            Action::Jump => {
                if pane.update(cx, |pane, cx| pane.jump_to_block(choice.id, cx)) {
                    window.focus(pane.read(cx).focus_handle());
                } else {
                    self.toast(Tone::Neutral, copy.blocks_jump_not_found, None, cx);
                }
            }
            Action::Edit if has_command && block.status != BlockStatus::Running => {
                self.open_block_draft(&pane, block.command, cx);
            }
            Action::Run => {
                if let Some(reason) = pane.read(cx).rerun_block_reason(choice.id) {
                    self.toast(Tone::Warning, reason, None, cx);
                } else if !self.paste_prompt_open(cx)
                    && self.shows_terminal(self.workspace.destination())
                {
                    // The preview is bound to this pane only. Always show the exact
                    // destination and command before executing, like command history.
                    pane.update(cx, |pane, cx| {
                        let _ = pane.stage_command_confirmed(&block.command, true, true, cx);
                    });
                }
            }
            Action::Copy(part) => {
                let text = block.copy_part(part);
                if !text.is_empty() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    self.toast(Tone::Positive, copy::ux().toast_copied, None, cx);
                }
            }
            Action::AskAi if self.ai_enabled => {
                self.ai_attach_command_block(
                    shellune_ai::CommandBlockContext {
                        command: block.command,
                        output: block.output,
                        exit_code,
                        cwd: block.cwd,
                        unredacted: false,
                    },
                    cx,
                );
                self.open_ai_panel(cx);
            }
            Action::Snippet if has_command => self.history_save_as_snippet(&block.command, cx),
            Action::Runbook if self.notes_enabled => {
                self.open_note_draft_from_command_block(
                    block.command,
                    block.output,
                    exit_code,
                    block.cwd,
                    cx,
                );
            }
            _ => {}
        }
    }

    fn drawer_block_filters(&self, search: &Entity<TextField>, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let blocks = &self.drawer_blocks;
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        blocks.ring.field(
            "drawer.blocks.search",
            search.read(cx).focus_handle().clone(),
        );
        let field = div()
            .debug_selector(|| "drawer.blocks.search".to_owned())
            .child(search.clone());
        let label = |filter: BlockFilter| match filter {
            BlockFilter::All => ("all", wb.blocks_filter_all),
            BlockFilter::Running => ("running", wb.blocks_filter_running),
            BlockFilter::Failed => ("failed", wb.blocks_filter_failed),
            BlockFilter::ExitedZero => ("succeeded", wb.blocks_filter_succeeded),
            BlockFilter::Unknown => ("unknown", self.strings().terminal_block_unknown),
        };
        let mut bar =
            drawer_toolbar(field, metrics).debug_selector(|| "drawer.blocks.filters".to_owned());
        let narrowed = blocks.filter != BlockFilter::All;
        if narrowed {
            bar = bar.child(self.drawer_filter_chip(
                &blocks.ring,
                "drawer.blocks.filter.clear",
                label(blocks.filter).1,
                cx,
                |view, window, cx| view.choose_block_filter(BlockFilter::All, window, cx),
            ));
        }
        let shown: Vec<_> = FILTERS
            .into_iter()
            .zip(blocks.counts)
            .filter(|(filter, count)| {
                *filter == BlockFilter::All || *count > 0 || *filter == blocks.filter
            })
            .collect();
        let items = shown
            .iter()
            .map(|(filter, count)| {
                let (key, words) = label(*filter);
                PickerItem::new(format!("drawer.blocks.filter.{key}"), words)
                    .detail(count.to_string())
                    .chosen(blocks.filter == *filter)
            })
            .collect();
        bar.child(self.drawer_filter(
            &blocks.ring,
            BottomDrawerTab::Blocks,
            "drawer.blocks.filter",
            narrowed,
            items,
            move |view, index, window, cx| {
                if let Some((filter, _)) = shown.get(index) {
                    view.choose_block_filter(*filter, window, cx);
                }
            },
            cx,
        ))
    }

    /// Narrows the list and gives the keyboard to the search, which every filter keeps.
    fn choose_block_filter(
        &mut self,
        filter: BlockFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawer_blocks.set_filter(filter);
        window.focus(&self.drawer_block_focus(cx));
        cx.notify();
    }

    fn drawer_block_row(
        &self,
        index: usize,
        row: CommandBlockMeta,
        choice: Choice,
        command: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let active = self
            .drawer_blocks
            .choice()
            .is_some_and(|c| c.id == choice.id);
        let title = match command.trim() {
            "" => wb.blocks_unknown_command.to_owned(),
            text => text.replace(['\r', '\n'], " "),
        };
        let state = if active {
            ControlState::Selected
        } else {
            ControlState::Resting
        };
        block_row(
            state,
            row,
            self.drawer_blocks.text(title),
            if self.drawer_blocks_narrow() {
                BlockRowFace::Short
            } else {
                BlockRowFace::Full
            },
            self.strings(),
            metrics,
        )
        .id(SharedString::from(format!(
            "drawer.block.id.{}",
            row.id.get()
        )))
        .debug_selector(move || format!("drawer.block.{index}"))
        .h(drawer_row_height(metrics))
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.drawer_blocks.source == Some(choice.source)
                && let Some(pos) = this
                    .drawer_blocks
                    .rows
                    .iter()
                    .position(|r| r.id == choice.id)
            {
                this.drawer_blocks.select(pos);
                if let Some(search) = &this.drawer_blocks.search {
                    window.focus(search.read(cx).focus_handle());
                }
                cx.notify();
            }
        }))
        .when(self.ai_enabled, |item| {
            let ask = components::icon_only_button(Icon::Sparkle, metrics)
                .id(SharedString::from(format!(
                    "drawer.block.ask_ai.{}",
                    choice.id.get()
                )))
                .debug_selector(move || format!("drawer.block.ask_ai.{index}"))
                .tooltip(components::tooltip(wb.history_ask_ai))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.drawer_block_action(choice, Action::AskAi, window, cx);
                }));
            item.child(components::RevealedActions::new(
                format!("drawer.block.actions.{}", choice.id.get()),
                components::ROW_GROUP,
                Attention {
                    selected: active,
                    ..Attention::default()
                },
                div().flex().child(ask),
            ))
        })
    }

    /// Whether the three buttons at the head of a command's details do not fit in words
    /// after its status.
    fn drawer_blocks_narrow(&self) -> bool {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let words = [
            copy::workbench_ux::workbench_ux_for(locale).blocks_jump,
            copy::terminal_linkage_ux::terminal_linkage_for(locale).block_edit,
            self.strings().terminal_block_rerun,
        ]
        .into_iter()
        .fold(metrics.scale(HEADER_STATUS_WIDTH), |sum, label| {
            sum + components::segment_reserved_width(label, metrics) + metrics.icon_size()
        });
        self.bottom_drawer_width() * (1.0 - LIST_SHARE) < words
    }

    /// Whether the page is too low for a second row of commands under the output.
    fn drawer_blocks_short(&self, window: &Window) -> bool {
        let metrics = self.metrics();
        // The toolbar, and the commands over and under the output.
        let around = metrics.control_height()
            + (metrics.hit_target() + metrics.space(spacing::HAIRLINE)) * 2.0
            + metrics.space(spacing::HAIRLINE) * 3.0;
        self.drawer_body_height(window) < around + metrics.scale(READER_MIN_HEIGHT)
    }

    fn drawer_block_list(&self, choice: Choice, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let weak = cx.entity().downgrade();
        let snapshot = self.drawer_blocks.rows.clone();
        let scroll = self.drawer_blocks.scroll.clone();
        let list = uniform_list("drawer.blocks.list", snapshot.len(), move |range, _, cx| {
            weak.update(cx, |view, cx| {
                if !Rc::ptr_eq(&snapshot, &view.drawer_blocks.rows) {
                    return Vec::new();
                }
                let Some(pane) = view.drawer_block_pane(choice.source, cx) else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let row = *snapshot.get(index)?;
                        let command = pane.read(cx).command_for_visible_block_row(row.id);
                        let choice = Choice {
                            source: choice.source,
                            id: row.id,
                        };
                        Some(view.drawer_block_row(index, row, choice, command, cx))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .track_scroll(scroll.clone())
        .size_full();
        div()
            .relative()
            .h_full()
            .w(gpui::relative(if self.drawer_blocks_narrow() {
                NARROW_LIST_SHARE
            } else {
                LIST_SHARE
            }))
            .min_w_0()
            .overflow_hidden()
            .pr(metrics.space(spacing::TIGHT))
            .debug_selector(|| "drawer.blocks.list".to_owned())
            .child(list)
            .child(scrollbar::for_list("drawer.blocks.scrollbar", &scroll))
    }
    fn drawer_block_detail(
        &self,
        choice: Choice,
        block: CommandBlock,
        rerun_reason: Option<&'static str>,
        short: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let linkage = copy::terminal_linkage_ux::terminal_linkage_for(locale);
        let strings = self.strings();
        let no_command = block
            .command
            .trim()
            .is_empty()
            .then_some(strings.terminal_rerun_empty);
        let no_output = block.output.is_empty().then_some(wb.blocks_no_output);
        let running =
            (block.status == BlockStatus::Running).then_some(strings.terminal_rerun_running);
        let button = |key: &'static str,
                      action: Action,
                      body: Div,
                      disabled: Option<&'static str>,
                      tooltip: Option<&'static str>| {
            let name = format!("drawer.blocks.detail.{key}");
            // An icon has no words of its own, so why it is off follows what it does.
            let tip = match (tooltip, disabled) {
                (Some(label), Some(reason)) if locale == copy::Locale::Chinese => {
                    Some(SharedString::from(format!("{label}：{reason}")))
                }
                (Some(label), Some(reason)) => {
                    Some(SharedString::from(format!("{label}: {reason}")))
                }
                (label, reason) => reason.or(label).map(SharedString::from),
            };
            let control = body
                .id(SharedString::from(name.clone()))
                .debug_selector(move || format!("drawer.blocks.detail.{key}"))
                .when_some(tip, |button, tip| button.tooltip(components::tooltip(tip)));
            if disabled.is_some() {
                control.opacity(0.5).cursor_default()
            } else {
                self.drawer_blocks
                    .ring
                    .control(name, control, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.drawer_block_action(choice, action, window, cx)
                    }))
            }
        };
        // Here going to the command keeps its icon and tooltip, so that using and running
        // it again stay whole, and the assistant is asked from the chosen row.
        let narrow = self.drawer_blocks_narrow();
        // Where the page is too low for two rows of commands, all of them are icons on one.
        let command = |icon: Icon, label: &'static str| {
            if short {
                components::icon_only_button(icon, metrics)
            } else {
                components::icon_label_button_sized(
                    icon,
                    label,
                    Variant::Ghost,
                    ButtonSize::Compact,
                    metrics,
                )
            }
        };
        let copies = |icon: Icon, label: &'static str| {
            if short {
                components::icon_only_button(icon, metrics)
            } else {
                components::compact_button(label, Variant::Ghost, metrics)
            }
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "drawer.blocks.detail.actions".to_owned())
            .child(if narrow {
                // Beside all the commands the time has no room: the mark says it.
                let time = duration_label(block.duration);
                block_status_short(block.status, metrics)
                    .id("drawer.blocks.detail.status")
                    .when(short, |status| status.tooltip(components::tooltip(time)))
                    .into_any_element()
            } else {
                block_status(block.status, strings, metrics).into_any_element()
            })
            .when_some(block.duration.filter(|_| !short), |row, duration| {
                row.child(
                    div()
                        .flex_none()
                        .ml(metrics.space(spacing::HAIRLINE))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(SharedString::from(duration_label(Some(duration)))),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!short, |d| d.ml(metrics.space(spacing::HAIRLINE)))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .when_some(block.cwd.filter(|_| !short), |d, cwd| {
                        d.font_family(monospace_family())
                            .child(SharedString::from(cwd))
                    }),
            )
            .child(button(
                "jump",
                Action::Jump,
                if narrow || short {
                    components::icon_only_button(Icon::ArrowUp, metrics)
                } else {
                    components::icon_label_button_sized(
                        Icon::ArrowUp,
                        wb.blocks_jump,
                        Variant::Ghost,
                        ButtonSize::Compact,
                        metrics,
                    )
                },
                None,
                Some(wb.blocks_navigation),
            ))
            .child(button(
                "edit",
                Action::Edit,
                command(Icon::Pencil, linkage.block_edit),
                running.or(no_command),
                short.then_some(linkage.block_edit),
            ))
            .child(button(
                "rerun",
                Action::Run,
                command(Icon::Play, strings.terminal_block_rerun),
                rerun_reason,
                short.then_some(strings.terminal_block_rerun),
            ));
        let mut footer = div()
            .flex()
            .flex_none()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(button(
                "copy_cmd",
                Action::Copy(CopyPart::Command),
                copies(Icon::Terminal, wb.blocks_copy_command),
                no_command,
                short.then_some(wb.blocks_copy_command),
            ))
            .child(button(
                "copy_out",
                Action::Copy(CopyPart::Output),
                copies(Icon::Rows, wb.blocks_copy_output),
                no_output,
                block
                    .output_omitted
                    .then_some(strings.terminal_block_copy_output_retained)
                    .or(short.then_some(wb.blocks_copy_output)),
            ))
            .child(button(
                "copy_both",
                Action::Copy(CopyPart::Both),
                copies(Icon::Copy, wb.blocks_copy_both),
                no_command.and(no_output),
                block
                    .output_omitted
                    .then_some(strings.terminal_block_copy_both_retained)
                    .or(short.then_some(wb.blocks_copy_both)),
            ))
            .when(!short, |footer| footer.child(div().flex_1()));
        if self.ai_enabled && !narrow && !short {
            footer = footer.child(button(
                "ask_ai",
                Action::AskAi,
                components::icon_only_button(Icon::Sparkle, metrics),
                None,
                Some(wb.history_ask_ai),
            ));
        }
        footer = footer.child(button(
            "save_snippet",
            Action::Snippet,
            components::icon_only_button(Icon::Star, metrics),
            no_command,
            Some(wb.blocks_save_snippet),
        ));
        if self.notes_enabled {
            footer = footer.child(button(
                "save_runbook",
                Action::Runbook,
                components::icon_only_button(Icon::File, metrics),
                None,
                Some(wb.blocks_save_runbook),
            ));
        }

        let (header, footer) = if short {
            (header.child(footer), None)
        } else {
            (header, Some(footer))
        };
        let blocks = &self.drawer_blocks;
        let scroll = &blocks.output_scroll;
        let mut reveal = blocks.reveal_match.replace(false)
            && blocks
                .pattern
                .as_ref()
                .is_some_and(|p| p.ranges(&block.command).next().is_none());
        let mut reader = div()
            .id("drawer.blocks.detail.output")
            .debug_selector(|| "drawer.blocks.detail.output".to_owned())
            .track_scroll(scroll)
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::TIGHT))
            .font_family(monospace_family())
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(
                div()
                    .flex_none()
                    .min_w_0()
                    .w_full()
                    .whitespace_normal()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .pb(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "drawer.blocks.detail.command".to_owned())
                    .child(blocks.text(if no_command.is_some() {
                        wb.blocks_unknown_command.to_owned()
                    } else {
                        block.command
                    })),
            )
            .when(block.output_omitted, |list| {
                list.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .child(wb.blocks_output_omitted),
                )
            });
        if block.output.is_empty() {
            reader = reader.child(
                div()
                    .flex_none()
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(if running.is_some() {
                        wb.blocks_waiting
                    } else {
                        wb.blocks_no_output
                    }),
            );
        } else {
            // Bound the number of layout nodes even if the retained tail consists
            // almost entirely of line breaks. Preserve newlines within each group.
            let lines = block.output.lines().collect::<Vec<_>>();
            let group = lines.len().div_ceil(128);
            for (i, chunk) in lines.chunks(group).enumerate() {
                let line = i * group;
                let text = chunk.join("\n");
                if reveal
                    && blocks
                        .pattern
                        .as_ref()
                        .is_some_and(|p| p.ranges(&text).next().is_some())
                {
                    scroll.scroll_to_top_of_item(i + 1 + usize::from(block.output_omitted));
                    reveal = false;
                }
                reader = reader.child(
                    div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .debug_selector(move || format!("drawer.blocks.detail.line.{line}"))
                        .child(blocks.text(if text.is_empty() {
                            " ".to_owned()
                        } else {
                            text
                        })),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .debug_selector(|| "drawer.blocks.detail".to_owned())
            .pl(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE))
            .border_l_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(theme::swatch(palette::SURFACE_SUNKEN))
                    .rounded(metrics.radius_medium())
                    .child(reader)
                    .child(scrollbar::bar(
                        "drawer.blocks.output.scrollbar",
                        scroll.clone(),
                    )),
            )
            .children(footer)
    }

    pub(super) fn bottom_drawer_blocks_body(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let pane = self.active.and_then(|id| self.pane_for(id)).cloned();
        let root = drawer_page(metrics).debug_selector(|| "drawer.blocks".to_owned());
        let Some(pane) = pane.filter(|p| p.read(cx).recent_command_blocks(0).0 > 0) else {
            self.drawer_blocks = DrawerBlocks::default();
            let reason = self
                .active
                .and_then(|id| self.pane_for(id))
                .map_or(wb.blocks_need_terminal, |pane| {
                    pane.read(cx).empty_blocks_reason()
                });
            return root
                .items_center()
                .justify_center()
                .px(metrics.space(spacing::BASE))
                .child(
                    components::empty_state(
                        Icon::Terminal,
                        wb.drawer_tab_blocks,
                        Some(SharedString::from(reason)),
                        None,
                        metrics,
                    )
                    .debug_selector(|| "drawer.blocks.empty".to_owned()),
                );
        };
        self.sync_drawer_blocks(&pane, cx);
        let blocks = &self.drawer_blocks;
        blocks.ring.begin();
        let Some(search) = &blocks.search else {
            return root;
        };
        let root = root.child(self.drawer_block_filters(search, cx));
        let Some((choice, block)) = blocks.choice().and_then(|choice| {
            pane.read(cx)
                .command_block(choice.id)
                .map(|block| (choice, block))
        }) else {
            let clear = components::compact_button(
                self.strings().terminal_blocks_clear,
                Variant::Secondary,
                metrics,
            )
            .id("drawer.blocks.reset")
            .debug_selector(|| "drawer.blocks.reset".to_owned())
            .on_click(cx.listener(|this, _, window, cx| this.reset_drawer_blocks(window, cx)));
            return root.child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "drawer.blocks.filter.empty".to_owned())
                    .child(wb.blocks_filter_empty)
                    .child(blocks.ring.control("drawer.blocks.reset", clear, cx)),
            );
        };
        let reason = pane.read(cx).rerun_block_reason(choice.id);
        root.child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(self.drawer_block_list(choice, cx))
                .child(self.drawer_block_detail(
                    choice,
                    block,
                    reason,
                    self.drawer_blocks_short(window),
                    cx,
                )),
        )
    }
}
