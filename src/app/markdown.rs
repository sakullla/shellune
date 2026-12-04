//! Draws the Markdown blocks of [`shellune_core::parse_markdown`]: assistant replies,
//! a reply still streaming and runbook note bodies all go through here (ADR-1).
//!
//! Text blocks are drawn as wrapping text with their inline marks - code on a tint,
//! strong at a heavier weight, emphasis in italics, a link's words in the accent (the
//! address is never opened). A fenced code block is drawn where it stands in the text,
//! once, as a card: a language label and, when the caller offers them, Copy, Insert
//! and Run. What those three do, and the names tests find them by, belong to the
//! caller, so the AI panel and the notes keep their own selectors and their own way to
//! reach the terminal.

// The AI panel and the notes draw through here as each adopts it (ADR-4, ADR-5).
#![cfg_attr(not(test), allow(dead_code))]

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Div, FontStyle, FontWeight, HighlightStyle, SharedString, StyledText,
    UnderlineStyle, Window, div, px,
};
use shellune_core::{MdBlock, MdInline, NoteCodeBlock};

use crate::app::components::{self, ControlState, Variant};
use crate::app::copy::{self, Locale};
use crate::app::terminal::monospace_family;
use crate::app::theme::{self, Metrics, palette, radius, spacing};

/// The tallest a code block's text is drawn before it scrolls, before zoom.
pub const CODE_MAX_HEIGHT: f32 = 240.0;

/// How far each level of a nested list is indented, before zoom.
const LIST_INDENT: f32 = 16.0;

/// What a press on one of a code block's buttons asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeAction {
    /// Put the code on the clipboard.
    Copy,
    /// Type the code into the active terminal without running it.
    Insert,
    /// Run the code in the active terminal, behind the terminal's confirmation.
    Run,
}

/// What a press on a code block's button does.
pub type CodeActionHandler = Rc<dyn Fn(CodeAction, &NoteCodeBlock, &mut Window, &mut App)>;

/// The buttons a caller puts on the code blocks it draws.
#[derive(Clone)]
pub struct CodeActions {
    /// Whether a live terminal can take the code now; Insert and Run are unavailable
    /// otherwise and say why.
    pub live_terminal: bool,
    /// What each button does.
    pub on_action: CodeActionHandler,
}

/// How a caller wants one document drawn.
#[derive(Clone)]
pub struct MarkdownOptions {
    /// The start of every selector this document's parts are named by: block `n` is
    /// `{prefix}.md.{n}`, code block `i` is `{prefix}.code_block.{i}` with its buttons
    /// `{prefix}.code.copy.{i}`, `{prefix}.code.insert.{i}` and `{prefix}.code.run.{i}`.
    pub prefix: SharedString,
    /// The buttons on code blocks; `None` draws the cards without buttons.
    pub actions: Option<CodeActions>,
    /// The language the buttons speak.
    pub locale: Locale,
}

impl MarkdownOptions {
    /// A document named by `prefix`, without code buttons.
    pub fn new(prefix: impl Into<SharedString>, locale: Locale) -> Self {
        Self {
            prefix: prefix.into(),
            actions: None,
            locale,
        }
    }

    /// The same document with buttons on its code blocks.
    #[must_use]
    pub fn with_actions(mut self, actions: CodeActions) -> Self {
        self.actions = Some(actions);
        self
    }
}

/// Draws a document's blocks in a column as wide as its parent.
pub fn render_markdown(blocks: &[MdBlock], options: &MarkdownOptions, metrics: Metrics) -> Div {
    let mut column = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::TIGHT))
        .text_size(metrics.body_size())
        .text_color(theme::swatch(palette::TEXT_PRIMARY));
    for (n, block) in blocks.iter().enumerate() {
        let prefix = options.prefix.clone();
        let element = match block {
            MdBlock::Code(code) => code_card(code, options, metrics).into_any_element(),
            other => text_block(other, metrics)
                .debug_selector(move || format!("{prefix}.md.{n}"))
                .into_any_element(),
        };
        column = column.child(element);
    }
    column
}

/// One block that is not code.
fn text_block(block: &MdBlock, metrics: Metrics) -> Div {
    match block {
        MdBlock::Heading { level, inlines } => {
            let size = match level {
                1 => metrics.title_size(),
                2 => metrics.emphasis_size(),
                _ => metrics.body_size(),
            };
            div()
                .w_full()
                .min_w_0()
                .pt(metrics.scale(spacing::HALF))
                .text_size(size)
                .font_weight(FontWeight::SEMIBOLD)
                .child(styled_inlines(inlines))
        }
        MdBlock::Paragraph(inlines) => div().w_full().min_w_0().child(styled_inlines(inlines)),
        MdBlock::ListItem {
            ordered,
            number,
            depth,
            inlines,
        } => {
            let marker = if *ordered {
                format!("{}.", number.unwrap_or(1))
            } else if *depth == 0 {
                "•".to_owned()
            } else {
                "◦".to_owned()
            };
            div()
                .flex()
                .items_start()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::NARROW))
                .pl(metrics.scale(LIST_INDENT) * (*depth as f32))
                .child(
                    div()
                        .flex_none()
                        .min_w(metrics.scale(spacing::SNUG))
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(marker)),
                )
                .child(div().flex_1().min_w_0().child(styled_inlines(inlines)))
        }
        MdBlock::Quote(inlines) => div()
            .w_full()
            .min_w_0()
            .pl(metrics.scale(spacing::TIGHT))
            .border_l_2()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(styled_inlines(inlines)),
        MdBlock::Rule => div()
            .w_full()
            .h(px(components::HAIRLINE_WIDTH))
            .my(metrics.scale(spacing::HALF))
            .bg(theme::swatch(palette::BORDER)),
        // Code is drawn by `code_card`; nothing reaches here for it.
        MdBlock::Code(code) => div().child(SharedString::from(code.code.clone())),
    }
}

/// A run of inlines as one wrapping text, with each mark as a highlight over its range.
fn styled_inlines(inlines: &[MdInline]) -> StyledText {
    let mut text = String::new();
    let mut highlights = Vec::new();
    for inline in inlines {
        let start = text.len();
        text.push_str(inline.text());
        let range = start..text.len();
        let style = match inline {
            MdInline::Text(_) => None,
            MdInline::Code(_) => Some(HighlightStyle {
                background_color: Some(theme::swatch(palette::SURFACE_HOVER).into()),
                color: Some(theme::swatch(palette::TEXT_PRIMARY).into()),
                ..HighlightStyle::default()
            }),
            MdInline::Strong(_) => Some(HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..HighlightStyle::default()
            }),
            MdInline::Emphasis(_) => Some(HighlightStyle {
                font_style: Some(FontStyle::Italic),
                ..HighlightStyle::default()
            }),
            MdInline::Link { .. } => Some(HighlightStyle {
                color: Some(theme::swatch(palette::ACCENT).into()),
                underline: Some(UnderlineStyle {
                    thickness: px(components::HAIRLINE_WIDTH),
                    color: Some(theme::swatch(palette::ACCENT).into()),
                    wavy: false,
                }),
                ..HighlightStyle::default()
            }),
        };
        if let Some(style) = style
            && !range.is_empty()
        {
            highlights.push((range, style));
        }
    }
    StyledText::new(SharedString::from(text)).with_highlights(highlights)
}

/// A fenced code block where it stands in the text: its language, its buttons and the
/// code in the terminal's face.
fn code_card(block: &NoteCodeBlock, options: &MarkdownOptions, metrics: Metrics) -> Div {
    let strings = copy::shared_for(options.locale);
    let index = block.index;
    let prefix = options.prefix.clone();
    let language = block
        .language
        .clone()
        .unwrap_or_else(|| strings.code_plain.to_owned());
    let mut header = div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE))
        .px(metrics.scale(spacing::TIGHT))
        .py(metrics.scale(spacing::HALF))
        .border_b_1()
        .border_color(theme::swatch(palette::BORDER))
        .child({
            let prefix = prefix.clone();
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(move || format!("{prefix}.code.lang.{index}"))
                .child(SharedString::from(language))
        });
    if let Some(actions) = options.actions.as_ref() {
        header = header
            .child(code_button(
                CodeAction::Copy,
                strings.code_copy,
                strings.code_copy_hint,
                true,
                Variant::Ghost,
                block,
                &prefix,
                actions,
                metrics,
            ))
            .child(code_button(
                CodeAction::Insert,
                strings.code_insert,
                if actions.live_terminal {
                    strings.code_insert_hint
                } else {
                    strings.code_no_terminal
                },
                actions.live_terminal,
                Variant::Secondary,
                block,
                &prefix,
                actions,
                metrics,
            ))
            .child(code_button(
                CodeAction::Run,
                strings.code_run,
                if actions.live_terminal {
                    strings.code_run_hint
                } else {
                    strings.code_no_terminal
                },
                actions.live_terminal,
                Variant::Secondary,
                block,
                &prefix,
                actions,
                metrics,
            ));
    }
    let body_prefix = prefix.clone();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::CANVAS))
        .overflow_hidden()
        .debug_selector(move || format!("{prefix}.code_block.{index}"))
        .child(header)
        .child(
            div()
                .id(SharedString::from(format!(
                    "{body_prefix}.code.body.{index}"
                )))
                .debug_selector(move || format!("{body_prefix}.code.body.{index}"))
                .w_full()
                .min_w_0()
                .max_h(metrics.scale(CODE_MAX_HEIGHT))
                .overflow_y_scroll()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::NARROW))
                .font_family(monospace_family())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(SharedString::from(block.code.clone())),
        )
}

/// One of a code block's buttons. An unavailable one stays in its place in the
/// disabled face and its tooltip says why.
#[allow(clippy::too_many_arguments)]
fn code_button(
    action: CodeAction,
    label: &'static str,
    hint: &'static str,
    enabled: bool,
    variant: Variant,
    block: &NoteCodeBlock,
    prefix: &SharedString,
    actions: &CodeActions,
    metrics: Metrics,
) -> AnyElement {
    let name = match action {
        CodeAction::Copy => "copy",
        CodeAction::Insert => "insert",
        CodeAction::Run => "run",
    };
    let selector = format!("{prefix}.code.{name}.{}", block.index);
    let state = if enabled {
        ControlState::Resting
    } else {
        ControlState::Disabled
    };
    let button = components::compact_button_with_state(label, variant, state, metrics);
    let named = selector.clone();
    let button = button
        .flex_none()
        .id(SharedString::from(selector))
        .debug_selector(move || named.clone())
        .tooltip(components::tooltip(hint));
    if !enabled {
        return button.into_any_element();
    }
    let handler = actions.on_action.clone();
    let block = block.clone();
    button
        .on_click(move |_event, window, cx| {
            cx.stop_propagation();
            handler(action, &block, window, cx);
        })
        .into_any_element()
}
