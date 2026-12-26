//! Slash commands and context references share the same upward menu,
//! hit areas, scroll affordance and keyboard behavior.
use super::*;
use crate::app::scrollbar;

const MENU_HEIGHT: f32 = 268.;
const MENU_VIEWPORT_MARGIN: f32 = 252.;
const MENU_MIN_HEIGHT: f32 = 112.;
const COMMAND_WIDTH: f32 = 124.;

enum Menu {
    Slash(Vec<AiSlashCommand>),
    Mention(Vec<AiMentionItem>),
}

impl Menu {
    fn current(&self, panel: &crate::app::ai::AiPanelState) -> (usize, usize) {
        let (index, count) = match self {
            Self::Slash(items) => (panel.slash_highlight, items.len()),
            Self::Mention(items) => (panel.mention_highlight, items.len()),
        };
        let last = count.saturating_sub(1);
        (index.min(last), last)
    }
}

impl ShelluneView {
    /// The other half of a split dock is outside the Chat panel's clip.
    /// Popovers can use that space but must leave the draft reachable.
    pub(super) fn ai_composer_layer(&self, card: Stateful<Div>, gap: gpui::Pixels) -> Div {
        use crate::app::workbench::{DockTool, RightDockLayout};
        let root = div().absolute().left_0().right_0();
        if self.right_dock_layout() != RightDockLayout::Stacked || !self.ai_side_panel_drawn() {
            return root.bottom_full().mb(gap).child(card);
        }
        let above = self.effective_right_dock_tools().first() != Some(&DockTool::Ai)
            || self.right_dock.stacked_ratio > 0.6;
        let margin = self.metrics().space(spacing::SNUG);
        let width = self.right_dock_tool_width(DockTool::Ai) - margin * 2.;
        let overlay = gpui::anchored()
            .anchor(if above {
                gpui::Corner::BottomLeft
            } else {
                gpui::Corner::TopLeft
            })
            .snap_to_window_with_margin(margin)
            .child(card.w(width));
        root.when(above, |el| el.bottom_full().mb(gap))
            .when(!above, |el| el.top_full().mt(gap))
            .child(gpui::deferred(overlay).with_priority(1))
    }

    fn ai_suggestion_menu(&self, cx: &App) -> Option<Menu> {
        if self.open_picker_kind().is_some() || self.ai_panel.inspector.is_some() {
            return None;
        }
        let slash = self.ai_slash_matches(cx);
        if !slash.is_empty() {
            return Some(Menu::Slash(slash));
        }
        let mentions = self.ai_mention_matches(cx);
        (!mentions.is_empty()).then_some(Menu::Mention(mentions))
    }

    pub(super) fn ai_suggestion_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            key,
            "enter" | "tab" | "up" | "down" | "pageup" | "pagedown" | "escape"
        ) {
            return false;
        }
        let Some(menu) = self.ai_suggestion_menu(cx) else {
            return false;
        };
        let (index, last) = menu.current(&self.ai_panel);
        match key {
            "enter" | "tab" => match menu {
                Menu::Slash(mut commands) => {
                    self.ai_apply_slash_command(commands.swap_remove(index), window, cx)
                }
                Menu::Mention(mut items) => {
                    self.ai_apply_mention_item(items.swap_remove(index), window, cx)
                }
            },
            "escape" => {
                let text = self
                    .ai_panel
                    .prompt
                    .as_ref()
                    .map(|area| area.read(cx).text().to_owned());
                match menu {
                    Menu::Slash(_) => {
                        self.ai_panel.slash_dismissed_text = text;
                        self.ai_panel.slash_highlight = 0;
                    }
                    Menu::Mention(_) => {
                        self.ai_panel.mention_dismissed_text = text;
                        self.ai_panel.reset_mention_navigation();
                    }
                }
            }
            _ => {
                let scroll = match menu {
                    Menu::Slash(_) => &self.ai_panel.slash_scroll,
                    Menu::Mention(_) => &self.ai_panel.mention_scroll,
                };
                let step = if matches!(key, "pageup" | "pagedown") {
                    ((scroll.bounds().size.height / self.metrics().compact_control_height()).floor()
                        as usize)
                        .saturating_sub(1)
                        .max(1)
                } else {
                    1
                };
                let next = if matches!(key, "up" | "pageup") {
                    index.saturating_sub(step)
                } else {
                    index.saturating_add(step).min(last)
                };
                match menu {
                    Menu::Slash(_) => {
                        self.ai_panel.slash_highlight = next;
                        scroll.scroll_to_item(next);
                    }
                    Menu::Mention(items) => {
                        self.ai_panel.mention_highlight = next;
                        scroll.scroll_to_item(if next == 0 {
                            0
                        } else {
                            ai_mention_child_index(&items, next)
                        });
                    }
                }
            }
        }
        cx.notify();
        true
    }

    pub(super) fn ai_suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        let menu = self.ai_suggestion_menu(cx)?;
        let locale = self.workspace.locale();
        let labels = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
        let metrics = self.metrics();
        let (active, _) = menu.current(&self.ai_panel);
        let (id, hint, handle) = match menu {
            Menu::Slash(_) => (
                "ai.slash_menu",
                labels.slash_menu_hint,
                &self.ai_panel.slash_scroll,
            ),
            Menu::Mention(_) => (
                "ai.mention_menu",
                labels.mention_menu_hint,
                &self.ai_panel.mention_scroll,
            ),
        };
        let height = (self.viewport_height - metrics.scale(MENU_VIEWPORT_MARGIN))
            .clamp(metrics.scale(MENU_MIN_HEIGHT), metrics.scale(MENU_HEIGHT));
        let tight = metrics.space(spacing::TIGHT);
        let half = metrics.space(spacing::HALF);
        let mut list = div()
            .id(SharedString::from(format!("{id}.list")))
            .debug_selector(move || format!("{id}.list"))
            .track_scroll(handle)
            .overflow_y_scroll()
            .max_h(height)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pr(half)
            .gap(px(components::HAIRLINE_WIDTH));
        match menu {
            Menu::Slash(items) => {
                for (index, command) in items.into_iter().enumerate() {
                    list = list.child(self.ai_command_choice(command, index, index == active, cx));
                }
            }
            Menu::Mention(items) => {
                let mut previous = None;
                for (index, item) in items.into_iter().enumerate() {
                    if previous != Some(item.category) {
                        previous = Some(item.category);
                        list = list.child(
                            div()
                                .flex_none()
                                .w_full()
                                .min_w_0()
                                .px(tight)
                                .pt(if index == 0 { half } else { tight })
                                .pb(half)
                                .text_size(metrics.caption_size())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(item.category.heading(locale)),
                        );
                    }
                    list = list.child(self.ai_context_choice(item, index, index == active, cx));
                }
            }
        }
        let card = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .p(half)
            .gap(half)
            .rounded(metrics.radius_medium())
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::OVERLAY))
            .elevation(Elevation::Overlay)
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .child(list)
                    .child(scrollbar::bar(
                        SharedString::from(format!("{id}.bar")),
                        handle.clone(),
                    )),
            )
            .child(
                div()
                    .debug_selector(move || format!("{id}.hint"))
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .whitespace_normal()
                    .px(tight)
                    .py(half)
                    .border_t_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(hint),
            );
        Some(self.ai_composer_layer(card, half))
    }

    fn ai_command_choice(
        &self,
        command: AiSlashCommand,
        index: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let selector = format!("ai.slash.{}", command.name);
        let name = format!("/{}", command.name);
        let desc = command.desc.clone();
        let tip = format!("{name}\n{desc}");
        choice(selected, metrics)
            .id(("ai.slash.item", index))
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(tip))
            .on_click(cx.listener(move |view, _, window, cx| {
                if view.ai_slash_matches(cx).contains(&command) {
                    view.ai_apply_slash_command(command.clone(), window, cx);
                }
            }))
            .child(
                div()
                    .w(metrics.scale(COMMAND_WIDTH))
                    .max_w(relative(0.4))
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(if selected {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::ACCENT
                    }))
                    .child(components::line_text(name)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(move || format!("ai.slash.{index}.desc"))
                    .child(desc),
            )
    }

    fn ai_context_choice(
        &self,
        item: AiMentionItem,
        index: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let active_ink = if selected {
            palette::ACCENT_ON_TINT
        } else {
            palette::TEXT_PRIMARY
        };
        let selector = item.selector.clone();
        let mut tip = vec![item.title.as_str()];
        if let Some(detail) = &item.detail {
            tip.push(detail);
        }
        if let Some((badge, _)) = &item.badge {
            tip.push(badge);
        }
        let tip = tip.join(" · ");
        let key = self.mention_origin(&item, cx);
        let conversation = self.ai_conversation_id();
        choice(selected, metrics)
            .id(("ai.mention.item", index))
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(tip))
            .child(
                icons::icon(
                    item.icon,
                    metrics.small_icon_size(),
                    theme::swatch(if selected {
                        palette::ACCENT
                    } else {
                        palette::TEXT_MUTED
                    }),
                )
                .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(active_ink))
                            .child(components::line_text(item.title.clone())),
                    )
                    .when_some(item.detail.clone(), |row, text| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(components::line_text(text)),
                        )
                    }),
            )
            .when_some(item.badge.clone(), |row, (label, tone)| {
                row.child(components::chip_within(label, tone, metrics).max_w(relative(0.36)))
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                if view.ai_conversation_id() != conversation
                    || view.mention_origin(&item, cx) != key
                {
                    view.ai_attachment_changed(cx);
                    return;
                }
                view.ai_apply_mention_item(item.clone(), window, cx);
            }))
    }

    fn mention_origin(&self, item: &AiMentionItem, cx: &App) -> Option<shellune_core::EventTag> {
        let session = match item.kind {
            AiMentionKind::SessionOutput(id) => Some(id),
            AiMentionKind::CommandBlock(_)
            | AiMentionKind::File(_)
            | AiMentionKind::OpenMonitor
            | AiMentionKind::Monitor { .. } => self.active,
            AiMentionKind::Note(_) | AiMentionKind::Snippet(_) | AiMentionKind::HostMetadata(_) => {
                None
            }
        }?;
        self.pane_for(session).map(|p| p.read(cx).tag())
    }
}

fn choice(selected: bool, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(metrics.compact_control_height())
        .gap(metrics.space(spacing::TIGHT))
        .px(metrics.space(spacing::TIGHT))
        .py(metrics.space(spacing::HAIRLINE))
        .rounded(metrics.radius_small())
        .cursor_pointer()
        .when(selected, |row| row.bg(theme::swatch(palette::ACCENT_TINT)))
        .when(!selected, |row| {
            row.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
        })
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}
