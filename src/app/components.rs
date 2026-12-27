//! Reusable view pieces of the Shellune shell (R12, R13).
//!
//! These helpers take tokens and copy, and return a styled [`gpui::Div`]; they own
//! appearance only. Interaction (click, focus, actions) is added by the caller, so
//! the same chip or row can be used in a list, a header or a confirmation.
//!
//! One table decides how a control looks: [`ControlFace`] gives the fill, border,
//! text, border width and leading mark of a control in each [`ControlState`]. The
//! components below paint their resting face from it and register the hovered face
//! as the pointer style, so a button, an input, a list row and a menu item cannot
//! drift apart. Nothing here invents a colour; every value is a token from
//! [`crate::app::theme`], which is what keeps the two palettes in step.

use gpui::prelude::*;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, BoxShadow, Div, ElementId, Pixels, Rgba,
    SharedString, StyledText, Window, div, linear_color_stop, linear_gradient, point, px,
};

use crate::app::icons::{self, Icon};
use crate::app::theme::{
    self, Elevated, Elevation, Enter, Metrics, StatusMark, Token, Tone, palette, radius, spacing,
    type_scale,
};

/// The visual weight of a button.
///
/// One screen has at most one [`Variant::Primary`]; everything else steps down, so
/// the eye finds the next action without reading every label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// The one action the screen is about: a solid accent fill.
    Primary,
    /// An ordinary command: the panel fill with a strong hairline border.
    Secondary,
    /// A quiet command that only shows its surface under the pointer.
    Ghost,
    /// An action that removes or replaces something.
    Danger,
    /// A square button that holds only an icon: quiet like [`Variant::Ghost`] until it is
    /// pointed at, and always named by a tooltip.
    Icon,
}

impl Variant {
    /// The five weights, in the order the catalogue shows them.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub const ALL: [Self; 5] = [
        Self::Primary,
        Self::Secondary,
        Self::Ghost,
        Self::Danger,
        Self::Icon,
    ];
}

/// How tall a button is: compact 28 in toolbars and rows, regular 32, large 36 for the
/// one call to action of an empty page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    /// 28: toolbars, list rows and banners.
    Compact,
    /// 32: forms, dialogs and pages.
    Regular,
    /// 36: the call to action of an empty page or a welcome.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    Large,
}

impl ButtonSize {
    /// The three sizes, smallest first.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub const ALL: [Self; 3] = [Self::Compact, Self::Regular, Self::Large];

    /// The height of a button of this size.
    #[must_use]
    pub fn height(self, metrics: Metrics) -> Pixels {
        match self {
            Self::Compact => metrics.compact_control_height(),
            Self::Regular => metrics.control_height(),
            Self::Large => metrics.large_control_height(),
        }
    }

    /// The padding either side of the label.
    fn padding(self, metrics: Metrics) -> Pixels {
        metrics.space(match self {
            Self::Compact => spacing::TIGHT + spacing::HALF,
            Self::Regular => spacing::SNUG,
            Self::Large => spacing::BASE,
        })
    }

    /// The label size: a compact button sets its word as a caption.
    fn text(self, metrics: Metrics) -> Pixels {
        match self {
            Self::Compact => metrics.caption_size(),
            Self::Regular | Self::Large => metrics.label_size(),
        }
    }
}

/// What the user is doing to a control, or what the control is doing on its own.
///
/// The set is closed on purpose: a page picks one of these instead of writing its own
/// shade, so "hovered" means the same thing in a button, a row and a menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum ControlState {
    /// Nothing points at the control and it is not doing anything.
    Resting,
    /// The pointer is on it.
    Hovered,
    /// It is being pressed.
    Pressed,
    /// It is the chosen one - the current tab, the picked menu value.
    Selected,
    /// The keyboard is on it.
    Focused,
    /// It holds or submits something that was rejected.
    Invalid,
    /// It cannot be used right now.
    Disabled,
    /// It is waiting for work it started.
    Loading,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ControlState {
    /// Every state, in the order the documentation lists them.
    pub const ALL: [Self; 8] = [
        Self::Resting,
        Self::Hovered,
        Self::Pressed,
        Self::Selected,
        Self::Focused,
        Self::Invalid,
        Self::Disabled,
        Self::Loading,
    ];
}

/// Everything one control paints in one state, as palette tokens.
///
/// The border width and the mark are part of the face because a state is never told
/// by colour alone: a focused control is thicker, a chosen one carries a leading bar,
/// a disabled one loses its pointer and its text drops to the disabled token.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlFace {
    fill: Option<Token>,
    border: Option<Token>,
    border_width: f32,
    text: Token,
    mark: Option<Token>,
    busy: bool,
    pressed: bool,
}

impl ControlFace {
    /// A face with a hairline border and nothing else.
    fn new(fill: Option<Token>, border: Option<Token>, text: Token) -> Self {
        Self {
            fill,
            border,
            border_width: 1.0,
            text,
            mark: None,
            busy: false,
            pressed: false,
        }
    }

    /// The fill behind the control, or nothing to draw one.
    #[must_use]
    pub fn fill_token(self) -> Option<Token> {
        self.fill
    }

    /// The border around the control, or nothing to draw one.
    #[must_use]
    pub fn border_token(self) -> Option<Token> {
        self.border
    }

    /// The label and icon colour.
    #[must_use]
    pub fn text_token(self) -> Token {
        self.text
    }

    /// The leading bar that marks the chosen control, when this state has one.
    #[must_use]
    pub fn mark_token(self) -> Option<Token> {
        self.mark
    }

    /// The border width in logical pixels; 2 marks a focused or rejected control.
    #[must_use]
    pub fn border_width_px(self) -> f32 {
        self.border_width
    }

    /// Whether this face is waiting on work and must say so with an indicator.
    #[must_use]
    pub fn is_busy(self) -> bool {
        self.busy
    }

    /// Whether the pointer is holding this control down.
    ///
    /// A pressed control also thickens its bottom edge, so a press is felt as a change
    /// of edge and not only as a change of tint.
    #[must_use]
    pub fn is_pressed(self) -> bool {
        self.pressed
    }

    /// The fill in the palette being drawn.
    #[must_use]
    pub fn fill_color(self) -> Rgba {
        self.fill_token().map_or_else(theme::clear, theme::swatch)
    }

    /// The border in the palette being drawn.
    #[must_use]
    pub fn border_color(self) -> Rgba {
        self.border_token().map_or_else(theme::clear, theme::swatch)
    }

    /// The label colour in the palette being drawn.
    #[must_use]
    pub fn text_color(self) -> Rgba {
        theme::swatch(self.text)
    }

    fn pressed(self) -> Self {
        Self {
            pressed: true,
            ..self
        }
    }

    fn with_mark(self, mark: Token) -> Self {
        Self {
            mark: Some(mark),
            ..self
        }
    }

    fn busy(self) -> Self {
        Self { busy: true, ..self }
    }

    /// The same face with a secondary ring around it, which is how focus and a
    /// rejected value are drawn: the fill stays as it was, the edge doubles.
    fn ringed(self, ring: Token) -> Self {
        Self {
            border: Some(ring),
            border_width: 2.0,
            ..self
        }
    }
}

/// The face of a [`Variant`] in one [`ControlState`].
///
/// The table is the single answer to "what does this button look like now": every
/// state is one of these rows, so a focused soft button and a focused danger button
/// differ only in the tokens, not in the way the state is expressed.
#[must_use]
pub fn button_face(variant: Variant, state: ControlState) -> ControlFace {
    let resting = match variant {
        Variant::Primary => ControlFace::new(
            Some(palette::ACCENT),
            Some(palette::ACCENT),
            palette::ON_ACCENT,
        ),
        Variant::Secondary => ControlFace::new(
            Some(palette::CARD),
            Some(palette::BORDER_STRONG),
            palette::TEXT_PRIMARY,
        ),
        Variant::Ghost | Variant::Icon => ControlFace::new(None, None, palette::TEXT_SECONDARY),
        Variant::Danger => ControlFace::new(
            Some(palette::DANGER_TINT),
            Some(palette::DANGER_TINT),
            palette::DANGER,
        ),
    };
    let hovered = match variant {
        Variant::Primary => ControlFace::new(
            Some(palette::ACCENT_HOVER),
            Some(palette::ACCENT_HOVER),
            palette::ON_ACCENT,
        ),
        Variant::Danger => resting.with_border(palette::DANGER),
        Variant::Secondary => resting
            .with_fill(palette::SURFACE_HOVER)
            .with_border(palette::BORDER_STRONG),
        Variant::Ghost | Variant::Icon => resting
            .with_fill(palette::SURFACE_HOVER)
            .with_text(palette::TEXT_PRIMARY),
    };
    match state {
        ControlState::Resting => resting,
        ControlState::Hovered => hovered,
        ControlState::Pressed => match variant {
            // The primary button sinks onto a darker accent; the quiet ones take the
            // pressed fill. Every press also thickens the bottom edge, which is the
            // press the pointer can see.
            Variant::Primary => ControlFace::new(
                Some(palette::ACCENT_PRESSED),
                Some(palette::ACCENT_PRESSED),
                palette::ON_ACCENT,
            )
            .pressed(),
            Variant::Ghost | Variant::Icon | Variant::Secondary => resting
                .with_fill(palette::SURFACE_PRESSED)
                .with_text(palette::TEXT_PRIMARY)
                .pressed(),
            Variant::Danger => hovered.pressed(),
        },
        ControlState::Selected => match variant {
            Variant::Primary => ControlFace::new(
                Some(palette::ACCENT_PRESSED),
                Some(palette::ACCENT_PRESSED),
                palette::ON_ACCENT,
            )
            .with_mark(palette::ON_ACCENT),
            Variant::Secondary => resting
                .with_fill(palette::SURFACE_SELECTED)
                .with_border(palette::BORDER_STRONG)
                .with_mark(palette::ACCENT),
            Variant::Ghost | Variant::Icon => resting
                .with_fill(palette::SURFACE_SELECTED)
                .with_text(palette::TEXT_PRIMARY)
                .with_mark(palette::ACCENT),
            Variant::Danger => resting
                .with_border(palette::DANGER)
                .with_mark(palette::DANGER),
        },
        ControlState::Focused => match variant {
            // The focus ring has to be seen against the page and against the fill. On a
            // solid accent button the accent ring would disappear into it, so the edge
            // takes the label's ink instead - the same focus, in the colour that
            // contrasts there.
            Variant::Primary => resting.ringed(palette::ON_ACCENT),
            Variant::Secondary | Variant::Ghost | Variant::Icon | Variant::Danger => {
                resting.ringed(palette::FOCUS_RING)
            }
        },
        ControlState::Invalid => match variant {
            // A rejected form makes its primary action unusable, so the action itself
            // drops its accent fill and says why in the danger tone.
            Variant::Primary => ControlFace::new(
                Some(palette::DANGER_TINT),
                Some(palette::DANGER),
                palette::DANGER,
            )
            .ringed(palette::DANGER),
            Variant::Secondary | Variant::Ghost | Variant::Icon | Variant::Danger => {
                resting.ringed(palette::DANGER)
            }
        },
        ControlState::Disabled => ControlFace::new(
            Some(palette::DISABLED_SURFACE),
            Some(palette::BORDER),
            palette::DISABLED_TEXT,
        ),
        ControlState::Loading => resting.busy(),
    }
}

impl ControlFace {
    fn with_fill(self, fill: Token) -> Self {
        Self {
            fill: Some(fill),
            ..self
        }
    }

    fn with_border(self, border: Token) -> Self {
        Self {
            border: Some(border),
            ..self
        }
    }

    fn with_text(self, text: Token) -> Self {
        Self { text, ..self }
    }
}

/// How far the glow around the control the keyboard is on reaches, in logical pixels
/// before zoom: the blur and the spread of its shadow.
const FOCUS_GLOW_BLUR: f32 = 4.0;
const FOCUS_GLOW_SPREAD: f32 = 2.0;

/// How strongly the focus glow is drawn, as a share of the focus colour.
const FOCUS_GLOW_ALPHA: f32 = 0.3;

/// The direction of the primary button's wash, in degrees: from its top edge down.
const PRIMARY_WASH_ANGLE: f32 = 180.0;

/// The soft glow around the control the keyboard is on, in `token`'s colour.
pub fn focus_glow(token: Token) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme::faded(theme::swatch(token), FOCUS_GLOW_ALPHA).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(FOCUS_GLOW_BLUR),
        spread_radius: px(FOCUS_GLOW_SPREAD),
    }]
}

/// Applies a face to a control: fill, hairline border, border width and label colour.
///
/// The border is always there, transparent when the face has none, so a control does
/// not shift by a pixel when it becomes focused or selected.
fn painted<E: Styled>(base: E, face: ControlFace) -> E {
    let base = base
        .border_color(face.border_color())
        .text_color(face.text_color());
    let base = if face.border_width_px() >= 2.0 {
        base.border_2()
    } else {
        base.border_1()
    };
    // A pressed control thickens its bottom edge, so the press is a change of shape as
    // well as of tint.
    let base = if face.is_pressed() {
        base.border_b_2()
    } else {
        base
    };
    // The control the keyboard is on glows softly in the focus colour: a two-pixel ring
    // alone is found only where the eye already is, and a long form has many fields.
    let base = if face.border_width_px() >= 2.0 && face.border_token() == Some(palette::FOCUS_RING)
    {
        base.shadow(focus_glow(palette::FOCUS_RING))
    } else {
        base
    };
    match face.fill_token() {
        // The primary action's resting fill is a soft wash of its own accent, lighter at
        // the top: the one solid colour in the interface gets a little depth, and the
        // label on it keeps the contrast of the lighter end.
        Some(token) if token == palette::ACCENT => base.bg(linear_gradient(
            PRIMARY_WASH_ANGLE,
            linear_color_stop(gpui::Hsla::from(theme::swatch(palette::ACCENT_HOVER)), 0.0),
            linear_color_stop(gpui::Hsla::from(theme::swatch(palette::ACCENT)), 1.0),
        )),
        Some(_) => base.bg(face.fill_color()),
        None => base,
    }
}

/// The hover style of a face, for the controls that answer the pointer themselves.
fn hover_style(face: ControlFace) -> impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement {
    move |style| {
        style
            .bg(face.fill_color())
            .border_color(face.border_color())
            .text_color(face.text_color())
    }
}

/// The width of the leading bar that marks the chosen item.
const MARK_BAR_WIDTH: f32 = 2.0;
/// The stroke of a hollow status mark and the height of the dash.
const MARK_STROKE: f32 = 1.5;
/// The rounding of the small marks: the bar, the squares and the dash.
const MARK_CORNER: f32 = 1.0;

/// The accent bar a chosen entry carries beside its words, in its place in a row: the
/// bar when `shown`, a clear slot of the same width otherwise, so the words never move
/// when the choice does (settings rows and navigation, ADR-7).
pub fn accent_mark(shown: bool, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .w(px(MARK_BAR_WIDTH))
        .h(metrics.small_icon_size())
        .rounded(px(MARK_CORNER))
        .bg(if shown {
            theme::swatch(palette::ACCENT)
        } else {
            theme::clear()
        })
}

/// The 2px leading bar that says "this one is chosen" without relying on colour.
fn mark_bar(token: Token, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .w(px(MARK_BAR_WIDTH))
        .h(metrics.small_icon_size())
        .rounded(px(MARK_CORNER))
        .bg(theme::swatch(token))
}

/// The accent bar on the leading edge of the chosen entry of a list, a sidebar or a
/// navigation column, `inset` from its top and bottom.
///
/// With the selected fill it is the whole of "chosen" in every one of them: the entry's
/// words and icon keep their ink, and the bar is the part that does not rely on colour.
/// It stands in the entry's own padding, so choosing an entry never moves its content;
/// the entry must be `relative`.
fn chosen_mark(token: Token, inset: Pixels) -> Div {
    div()
        .debug_selector(|| "chosen.mark".to_owned())
        .absolute()
        .left(px(0.0))
        .top(inset)
        .bottom(inset)
        .w(px(MARK_BAR_WIDTH))
        .rounded(px(MARK_CORNER))
        .bg(theme::swatch(token))
}

/// Draws a navigation or sidebar entry as the chosen one, or as one that answers the
/// pointer: the same selected fill and [`chosen_mark`] as a chosen [`list_row`].
fn navigation_entry(base: Div, selected: bool, metrics: Metrics) -> Div {
    let hover_fill = theme::swatch(palette::SURFACE_HOVER);
    let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
    let base = base.relative().cursor_pointer();
    if selected {
        base.bg(theme::swatch(palette::SURFACE_SELECTED))
            .text_color(hover_ink)
            .child(chosen_mark(palette::ACCENT, metrics.space(spacing::NARROW)))
    } else {
        base.text_color(theme::swatch(palette::TEXT_SECONDARY))
            .hover(move |style| style.bg(hover_fill).text_color(hover_ink))
    }
}

/// The silhouette of a tone, drawn in its colour.
///
/// Shape, then word, then colour: a filled disc is live, a hollow ring is waiting, a
/// solid square is a failure, a hollow square is not shipped, a bar is the current
/// object and a dash is nothing in particular. Every shape keeps one square footprint,
/// so a chip is the same size whatever state it is in.
pub fn status_mark(tone: Tone, size: Pixels) -> Div {
    let color = tone.text();
    let shape = match tone.mark() {
        StatusMark::Disc => div().w(size).h(size).rounded_full().bg(color),
        StatusMark::Ring => div()
            .w(size)
            .h(size)
            .rounded_full()
            .border(px(MARK_STROKE))
            .border_color(color),
        StatusMark::Square => div()
            .w(size * 0.86)
            .h(size * 0.86)
            .rounded(px(MARK_CORNER))
            .bg(color),
        StatusMark::Box => div()
            .w(size * 0.86)
            .h(size * 0.86)
            .rounded(px(MARK_CORNER))
            .border(px(MARK_STROKE))
            .border_color(color),
        StatusMark::Bar => div()
            .w(size * 0.34)
            .h(size)
            .rounded(px(MARK_CORNER))
            .bg(color),
        StatusMark::Dash => div()
            .w(size)
            .h(px(MARK_STROKE))
            .rounded(px(MARK_CORNER))
            .bg(color),
        StatusMark::Target => div()
            .flex()
            .items_center()
            .justify_center()
            .w(size)
            .h(size)
            .rounded_full()
            .border(px(MARK_STROKE))
            .border_color(color)
            .child(div().size(size * 0.3).rounded_full().bg(color)),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .child(shape)
}

/// The edge of a [`status_dot`], in logical pixels before zoom.
pub(super) const STATUS_DOT_SIZE: f32 = 7.0;

/// The edge of the mark a waiting card or a pending update shows, in logical pixels
/// before zoom: a step larger than a [`status_dot`], because it stands alone.
pub const ATTENTION_MARK_SIZE: f32 = 10.0;

/// A small status indicator in the tone's own silhouette.
pub fn status_dot(tone: Tone, metrics: Metrics) -> Div {
    status_mark(tone, metrics.scale(STATUS_DOT_SIZE))
}

/// A named status dot that breathes while the state it marks is still on its way, such
/// as a connection being made (R2); `breathing` says whether it is.
///
/// The breath repeats only while full motion is allowed. With reduced motion the dot
/// is drawn still and at full strength: its silhouette and tone already say the state,
/// and the word is in the tooltip of whatever carries the dot. `selector` names the dot,
/// and a breathing dot also carries `<selector>.pulse` so a test can tell the two apart.
pub fn pulsing_status_dot(
    tone: Tone,
    metrics: Metrics,
    breathing: bool,
    id: impl Into<gpui::ElementId>,
    selector: String,
) -> Div {
    let dot = status_dot(tone, metrics);
    let dot = if breathing && theme::motion_allowed() {
        let pulse = format!("{selector}.pulse");
        dot.debug_selector(move || pulse.clone())
            .with_animation(
                id,
                Animation::new(theme::Motion::PULSE)
                    .repeat()
                    .with_easing(gpui::pulsating_between(0.35, 1.0)),
                |dot, delta| dot.opacity(delta),
            )
            .into_any_element()
    } else {
        dot.into_any_element()
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .debug_selector(move || selector.clone())
        .child(dot)
}

/// A compact label that carries a state's word, mark and tone.
///
/// It is a hairline block, not a pill: the mark's shape and the word carry the state,
/// and the tone only agrees with them.
pub fn chip(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    chip_frame(tone, metrics).flex_none().child(label.into())
}

/// A [`chip`] that gives way to the box it is placed in: its words end in an ellipsis
/// rather than running past the box, and the mark stays whole.
pub fn chip_within(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    chip_frame(tone, metrics)
        .flex_initial()
        .min_w_0()
        .overflow_hidden()
        .child(div().min_w_0().truncate().child(label.into()))
}

/// The tint, edge and mark of a chip, without its words.
fn chip_frame(tone: Tone, metrics: Metrics) -> Div {
    // A soft block: the tint and the mark carry the tone, so the edge stays faint. A
    // neutral chip is a plain word - its dash mark read as a minus sign in front of it.
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::NARROW))
        .h(metrics.text_scale(CHIP_HEIGHT))
        .px(metrics.space(spacing::TIGHT))
        .rounded_full()
        .bg(tone.chip_background())
        .border_1()
        .border_color(theme::faded(tone.text(), 0.16))
        .text_size(metrics.caption_size())
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(tone.text())
        .when(tone != Tone::Neutral, |chip| {
            chip.child(status_mark(tone, metrics.text_scale(spacing::NARROW)))
        })
}

/// The height of a [`chip`] and a [`tag`], in logical pixels before zoom.
pub(crate) const CHIP_HEIGHT: f32 = 20.0;

/// A quiet label for a grouping such as a host's group: no mark, because it is not a
/// state.
pub fn tag(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    tag_frame(metrics)
        // At rest a tag is as wide as its words; capped by its parent (a list row's tag
        // column), it ends in an ellipsis instead of spilling over.
        .child(div().min_w_0().truncate().child(line_text(label)))
}

/// A [`tag`] of the window's own words, which are never cut (R7). An ellipsis can appear
/// even at a tag's own width, where the shaped words are narrower than their letters.
pub fn whole_tag(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    tag_frame(metrics).whitespace_nowrap().child(label.into())
}

/// The pill of a tag, without its words.
fn tag_frame(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.text_scale(CHIP_HEIGHT))
        .px(metrics.space(spacing::TIGHT))
        .rounded_full()
        .bg(theme::swatch(palette::SURFACE_SELECTED))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .min_w_0()
}

/// The caption size a keycap's label is set in: a step under the caption, so a
/// shortcut beside a word reads as a hint and not as a second word.
fn kbd_text_size(metrics: Metrics) -> Pixels {
    metrics.text_scale(KBD_TEXT_SIZE)
}

/// The keycap label's size, in logical pixels before zoom: one under the caption.
const KBD_TEXT_SIZE: f32 = type_scale::CAPTION - 1.0;

/// The height of a [`kbd`] keycap, in logical pixels before zoom.
pub const KBD_HEIGHT: f32 = 18.0;

/// A keycap that names a shortcut, such as `Ctrl+K` beside a command (ADR-2).
pub fn kbd(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.text_scale(KBD_HEIGHT))
        .px(metrics.space(spacing::HAIRLINE + 1.0))
        .rounded(metrics.radius_small())
        .bg(theme::swatch(palette::SURFACE))
        .border_1()
        .border_b_2()
        .border_color(theme::swatch(palette::BORDER_STRONG))
        .text_size(kbd_text_size(metrics))
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .child(label.into())
}

/// A shortcut inside a primary action uses the same ink as its label.
pub fn kbd_on_primary(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.scale(KBD_HEIGHT))
        .px(metrics.space(spacing::NARROW))
        .rounded(metrics.radius_small())
        .bg(theme::faded(theme::swatch(palette::ON_ACCENT), 0.14))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::ON_ACCENT))
        .child(label.into())
}

/// The height and the narrowest width of a [`badge`]: a keycap's height, so a count
/// and a shortcut beside one another stand on one line.
const BADGE_SIZE: f32 = KBD_HEIGHT;

/// The height of a [`kind_badge`], in logical pixels before zoom.
const KIND_BADGE_HEIGHT: f32 = 16.0;

/// A count in a small block, for the sidebar and section headings.
pub fn badge(count: usize, tone: Tone, metrics: Metrics) -> Div {
    let (background, text) = match tone {
        Tone::Accent => (palette::ACCENT_TINT, palette::ACCENT_ON_TINT),
        _ => (palette::SURFACE_SELECTED, palette::TEXT_SECONDARY),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(metrics.text_scale(BADGE_SIZE))
        .h(metrics.text_scale(BADGE_SIZE))
        .px(metrics.space(spacing::NARROW))
        .rounded_full()
        .font_weight(gpui::FontWeight::MEDIUM)
        .bg(theme::swatch(background))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(text))
        .child(SharedString::from(count.to_string()))
}

/// A tiny label that names what kind of object something is, such as "SSH".
pub fn kind_badge(label: impl Into<SharedString>, remote: bool, metrics: Metrics) -> Div {
    let (background, text) = if remote {
        (palette::ACCENT_TINT, palette::ACCENT_ON_TINT)
    } else {
        (palette::SURFACE_SELECTED, palette::TEXT_SECONDARY)
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.text_scale(KIND_BADGE_HEIGHT))
        .px(metrics.space(spacing::HAIRLINE + 1.0))
        .rounded(metrics.radius_small())
        .bg(theme::swatch(background))
        .text_size(kbd_text_size(metrics))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::swatch(text))
        .child(label.into())
}

/// The frame every labelled button shares: its height, padding, corner and label size,
/// painted with `face`.
fn button_frame(size: ButtonSize, face: ControlFace, metrics: Metrics) -> Div {
    painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(metrics.space(spacing::NARROW))
            .h(size.height(metrics))
            .px(size.padding(metrics))
            .rounded(metrics.radius_medium())
            .text_size(size.text(metrics))
            .font_weight(gpui::FontWeight::MEDIUM),
        face,
    )
}

/// Add a visible focus ring and a tab stop to an enabled button. GPUI
/// activates its click handler with Enter or Space while focused.
pub fn tab_button(element: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    element.tab_stop(true).focusable().focus(|s| {
        s.border_1()
            .border_color(theme::swatch(palette::FOCUS_RING))
    })
}
/// A command button in one of the [`Variant`] weights, at the regular height.
///
/// It paints its resting face and answers the pointer with its hovered face; the states
/// the caller owns are reached through [`button_with_state`].
pub fn button(label: impl Into<SharedString>, variant: Variant, metrics: Metrics) -> Div {
    button_sized(label, variant, ButtonSize::Regular, metrics)
}

/// [`button`] at one of the three [`ButtonSize`]s.
pub fn button_sized(
    label: impl Into<SharedString>,
    variant: Variant,
    size: ButtonSize,
    metrics: Metrics,
) -> Div {
    let base = button_frame(size, button_face(variant, ControlState::Resting), metrics)
        .cursor_pointer()
        .child(label.into());
    lifted(base, variant).hover(hover_style(button_face(variant, ControlState::Hovered)))
}

/// Only the primary button rests on the page with a soft shadow; every other weight
/// lies flat and is told by its edge.
fn lifted(base: Div, variant: Variant) -> Div {
    match variant {
        Variant::Primary => base.elevation(Elevation::Raised),
        Variant::Secondary | Variant::Ghost | Variant::Danger | Variant::Icon => base,
    }
}

/// [`button`] in a state the caller owns: focused, pressed, disabled or waiting.
///
/// The caller knows whether the keyboard is on the control and whether the work it
/// started is still running, so it passes the state in instead of the component
/// guessing from a colour.
#[cfg_attr(not(test), allow(dead_code))]
pub fn button_with_state(
    label: impl Into<SharedString>,
    variant: Variant,
    state: ControlState,
    metrics: Metrics,
) -> Div {
    let face = button_face(variant, state);
    let base = button_frame(ButtonSize::Regular, face, metrics)
        .when(state != ControlState::Disabled, |el| el.cursor_pointer())
        .child(label.into());
    let base = match face.mark_token() {
        Some(token) => base.child(mark_bar(token, metrics)),
        None => base,
    };
    if face.is_busy() {
        base.child(loading_indicator(metrics))
    } else {
        base
    }
}

/// [`button_sized`] at [`ButtonSize::Compact`] in a state the caller owns.
pub fn compact_button_with_state(
    label: impl Into<SharedString>,
    variant: Variant,
    state: ControlState,
    metrics: Metrics,
) -> Div {
    let face = button_face(variant, state);
    let base = button_frame(ButtonSize::Compact, face, metrics)
        .when(state != ControlState::Disabled, |el| el.cursor_pointer())
        .child(label.into());
    let base = match face.mark_token() {
        Some(token) => base.child(mark_bar(token, metrics)),
        None => base,
    };
    if face.is_busy() {
        base.child(loading_indicator(metrics))
    } else {
        base
    }
}

/// A button that leads with an icon.
///
/// The icon takes the button's text colour, so every variant and hover state works
/// unchanged.
pub fn icon_label_button(
    icon: Icon,
    label: impl Into<SharedString>,
    variant: Variant,
    metrics: Metrics,
) -> Div {
    icon_label_button_sized(icon, label, variant, ButtonSize::Regular, metrics)
}

/// [`icon_label_button`] at one of the three [`ButtonSize`]s: a compact one sits in a
/// toolbar or under a reply beside square icon buttons of the same height.
pub fn icon_label_button_sized(
    icon: Icon,
    label: impl Into<SharedString>,
    variant: Variant,
    size: ButtonSize,
    metrics: Metrics,
) -> Div {
    let color = variant_text(variant);
    let hover_text = theme::swatch(button_face(variant, ControlState::Hovered).text_token());
    let drawing = icons::icon(icon, metrics.small_icon_size(), color);
    let drawing = if matches!(variant, Variant::Ghost | Variant::Icon) {
        drawing.group_hover(ICON_GROUP, move |style| style.text_color(hover_text))
    } else {
        drawing
    };
    let lead = match size {
        ButtonSize::Compact => spacing::TIGHT,
        ButtonSize::Regular | ButtonSize::Large => spacing::SNUG - spacing::HALF,
    };
    let base = button_frame(size, button_face(variant, ControlState::Resting), metrics)
        .group(ICON_GROUP)
        .pl(metrics.scale(lead))
        .cursor_pointer()
        .child(drawing)
        .child(label.into());
    lifted(base, variant).hover(hover_style(button_face(variant, ControlState::Hovered)))
}

/// A square button holding one icon, quiet until pointed at: [`Variant::Icon`].
pub fn icon_only_button(icon: Icon, metrics: Metrics) -> Div {
    let hovered = button_face(Variant::Icon, ControlState::Hovered);
    icon_only_button_hover(icon, metrics, hovered.fill_color(), hovered.text_color())
}

/// [`icon_only_button`] in a state the caller owns. A disabled one keeps its place in
/// the disabled ink and takes no pointer, so its tooltip can still say why; a focused
/// one carries the focus ring the keyboard follows.
pub fn icon_only_button_with_state(icon: Icon, state: ControlState, metrics: Metrics) -> Div {
    match state {
        ControlState::Disabled => {
            let size = metrics.hit_target();
            let ink = theme::swatch(palette::DISABLED_TEXT);
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(size)
                .h(size)
                .rounded(metrics.radius_medium())
                .text_color(ink)
                .child(icons::icon(icon, metrics.small_icon_size(), ink))
        }
        ControlState::Focused => icon_only_button(icon, metrics)
            .border_2()
            .border_color(theme::swatch(palette::FOCUS_RING)),
        _ => icon_only_button(icon, metrics),
    }
}

/// [`icon_only_button`] showing that its action just worked: a check in the positive
/// colour, for the moment after Copy or Save, then the caller draws it as before.
pub fn done_icon_button(metrics: Metrics) -> Div {
    let hovered = button_face(Variant::Icon, ControlState::Hovered);
    let ink = theme::swatch(palette::POSITIVE);
    let size = metrics.hit_target();
    let hover = hovered.fill_color();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .rounded(metrics.radius_medium())
        .text_color(ink)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icons::icon(Icon::Check, metrics.small_icon_size(), ink))
}

/// A square button holding one icon in the face of `variant` and `state`: the
/// composer's send arrow (primary) and its stop square (danger). A disabled one is
/// drawn in the disabled face and takes no pointer.
pub fn variant_icon_button(
    icon: Icon,
    variant: Variant,
    state: ControlState,
    metrics: Metrics,
) -> Div {
    let face = button_face(variant, state);
    let hovered = button_face(variant, ControlState::Hovered);
    let ink = face.text_color();
    let size = metrics.hit_target();
    let base = painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(size)
            .h(size)
            .rounded(metrics.radius_medium()),
        face,
    )
    .child(icons::icon(icon, metrics.small_icon_size(), ink));
    if state == ControlState::Disabled {
        base
    } else {
        base.cursor_pointer().hover(hover_style(hovered))
    }
}

/// [`primary_icon_button`] in a state the caller owns: a disabled one drops the
/// accent for the disabled face, so "cannot send yet" is told by the button itself.
pub fn primary_icon_button_with_state(icon: Icon, state: ControlState, metrics: Metrics) -> Div {
    variant_icon_button(icon, Variant::Primary, state, metrics)
}

/// [`icon_only_button`] for a destructive action: it warns in the danger colour under
/// the pointer, before the click.
pub fn danger_icon_button(icon: Icon, metrics: Metrics) -> Div {
    icon_only_button_hover(
        icon,
        metrics,
        theme::swatch(Tone::Danger.tint()),
        theme::swatch(palette::DANGER),
    )
}

/// [`icon_only_button`] for the one main action of a narrow row - a banner's reconnect
/// drawn without its words: it keeps the primary button's accent fill and ink, so the
/// next step stands apart from the ghost icons beside it.
pub fn primary_icon_button(icon: Icon, metrics: Metrics) -> Div {
    let resting = button_face(Variant::Primary, ControlState::Resting);
    let hovered = button_face(Variant::Primary, ControlState::Hovered).fill_color();
    let ink = resting.text_color();
    let size = metrics.hit_target();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .rounded(metrics.radius_medium())
        .bg(resting.fill_color())
        .text_color(ink)
        .cursor_pointer()
        .hover(move |style| style.bg(hovered))
        .child(icons::icon(icon, metrics.small_icon_size(), ink))
}

/// [`icon_only_button`] for a switch that stays on: while `on` it sits on the accent
/// tint and draws its icon in the tint's own text colour, so the state is read from
/// the button itself and not only from its tooltip.
pub fn toggle_icon_button(icon: Icon, on: bool, metrics: Metrics) -> Div {
    if !on {
        return icon_only_button(icon, metrics);
    }
    let tint = theme::swatch(palette::ACCENT_TINT);
    let ink = theme::swatch(palette::ACCENT_ON_TINT);
    let size = metrics.hit_target();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .rounded(metrics.radius_medium())
        .bg(tint)
        .text_color(ink)
        .cursor_pointer()
        .child(icons::icon(icon, metrics.small_icon_size(), ink))
}

fn icon_only_button_hover(icon: Icon, metrics: Metrics, hover: Rgba, hover_text: Rgba) -> Div {
    let size = metrics.hit_target();
    let resting = variant_text(Variant::Icon);
    div()
        .group(ICON_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .rounded(metrics.radius_medium())
        .text_color(resting)
        .cursor_pointer()
        .hover(move |style| style.bg(hover).text_color(hover_text))
        .child(
            icons::icon(icon, metrics.small_icon_size(), resting)
                .group_hover(ICON_GROUP, move |style| style.text_color(hover_text)),
        )
}

/// The hover group an icon button's drawing follows.
pub const ICON_GROUP: &str = "icon-button";

/// The text colour a variant draws its label in, for icons that sit beside it.
fn variant_text(variant: Variant) -> Rgba {
    theme::swatch(button_face(variant, ControlState::Resting).text_token())
}

/// A compact button for toolbars, rows and banners: [`ButtonSize::Compact`], 28 high.
pub fn compact_button(label: impl Into<SharedString>, variant: Variant, metrics: Metrics) -> Div {
    button_sized(label, variant, ButtonSize::Compact, metrics)
}

/// A row's primary action remains discoverable at rest. Pointer hover,
/// keyboard selection and an open session give it a stronger affordance.
pub fn row_action_button(
    label: impl Into<SharedString>,
    emphasized: bool,
    metrics: Metrics,
) -> Div {
    let soft = ControlFace::new(
        Some(palette::ACCENT_TINT),
        Some(palette::ACCENT_TINT),
        palette::ACCENT_ON_TINT,
    );
    let solid = button_face(Variant::Primary, ControlState::Resting);
    if emphasized {
        return button_frame(ButtonSize::Compact, soft, metrics)
            .cursor_pointer()
            .child(label.into())
            .hover(hover_style(solid));
    }
    button_frame(
        ButtonSize::Compact,
        button_face(Variant::Ghost, ControlState::Resting),
        metrics,
    )
    .cursor_pointer()
    .text_color(theme::swatch(palette::ACCENT))
    .child(label.into())
    .group_hover(ROW_GROUP, hover_style(soft))
    .hover(hover_style(solid))
}

/// A square button that holds a short glyph such as "A+" or "×".
pub fn icon_button(glyph: impl Into<SharedString>, metrics: Metrics) -> Div {
    let size = metrics.hit_target();
    painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .min_w(size)
            .h(size)
            .px(metrics.space(spacing::HAIRLINE))
            .rounded(metrics.radius_medium())
            .text_size(metrics.caption_size())
            .cursor_pointer()
            .child(glyph.into()),
        button_face(Variant::Icon, ControlState::Resting),
    )
    .hover(hover_style(button_face(
        Variant::Icon,
        ControlState::Hovered,
    )))
}

/// One option of a segmented choice: a shell, a view or a sign-in method.
pub fn segment(label: impl Into<SharedString>, selected: bool, metrics: Metrics) -> Div {
    let base = div()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics.compact_control_height())
        .px(metrics.space(spacing::TIGHT + spacing::HALF))
        .rounded(metrics.radius_small())
        .text_size(metrics.label_size())
        .cursor_pointer()
        .child(label.into());
    if selected {
        base.bg(theme::swatch(palette::SEGMENT_THUMB))
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .font_weight(gpui::FontWeight::MEDIUM)
            .border_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .elevation(Elevation::Raised)
    } else {
        let hover = theme::swatch(palette::TEXT_PRIMARY);
        base.text_color(theme::swatch(palette::TEXT_MUTED))
            .border_1()
            .border_color(theme::clear())
            .hover(move |style| style.text_color(hover))
    }
}

/// The track a row of [`segment`]s sits in.
///
/// The track shrinks to its column and wraps. `flex_none` would keep it at the sum of its
/// segments: the settings scroller's horizontal overflow is visible, so that sum becomes
/// the scroller's minimum width, the row grows past the window, and `flex_wrap` never
/// sees a definite line to wrap on. The test font draws CJK narrower than the DirectWrite
/// font the window uses, so the same track stays inside the test window and still paints
/// past the right edge on Windows.
pub fn segmented(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_shrink()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .max_w_full()
        .gap(metrics.space(spacing::HALF))
        .p(metrics.space(spacing::HALF))
        .rounded(metrics.radius_medium())
        .bg(theme::swatch(palette::SEGMENT_TRACK))
        .border_1()
        .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
}

/// Em widths reserved so a label is at least as wide as a UI font, not the test font.
///
/// Wide glyphs (CJK, fullwidth forms) take a full em. Other glyphs take a little over
/// half an em, which covers Segoe-like Latin without exceeding the settings row: a floor
/// wider than the row beats `max_w_full` and the control paints past the card.
const WIDE_EM: f32 = 1.0;
const NARROW_EM: f32 = 0.55;

fn is_wide_glyph(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{115F}'
            | '\u{2329}'..='\u{232A}'
            | '\u{2E80}'..='\u{A4CF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE10}'..='\u{FE19}'
            | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF00}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{1F300}'..='\u{1F64F}'
            | '\u{1F900}'..='\u{1F9FF}'
            | '\u{20000}'..='\u{3FFFD}'
    )
}

/// Width to reserve for `text` at `text_size`, in logical pixels.
pub(crate) fn reserved_text_width(text: &str, text_size: Pixels) -> Pixels {
    let units = text
        .chars()
        .map(|ch| {
            if is_wide_glyph(ch) {
                WIDE_EM
            } else {
                NARROW_EM
            }
        })
        .sum::<f32>();
    text_size * units
}

/// Width a settings row is capped to. A layout bound, not a window minimum: the
/// product is validated at the default size, and a narrowed window still fits.
const NARROW_LAYOUT_WIDTH: f32 = 720.0;

/// Inner width of a settings row in a narrow window at this zoom.
///
/// The window reserves the left activity rail (`ACTIVITY_RAIL_WIDTH`), the page keeps
/// `scale(32)` on each side and the row keeps `scale(16)`. A control floor wider than
/// what remains cannot sit inside the card. The width is a layout cap, not a window
/// minimum: the product is validated at the default size, and nothing wider than this
/// is reserved so a narrowed window still fits its rows.
pub(crate) fn settings_row_content_cap(metrics: Metrics) -> Pixels {
    let window = px(NARROW_LAYOUT_WIDTH);
    let rail = metrics.scale(ACTIVITY_RAIL_WIDTH);
    let page_pad = metrics.space(spacing::LOOSE + 8.0) * 2.0;
    let row_pad = metrics.space(spacing::BASE) * 2.0;
    window - rail - page_pad - row_pad
}

/// Border-box floor for one [`segment`], capped so it still fits in the track.
pub(crate) fn segment_reserved_width(label: &str, metrics: Metrics) -> Pixels {
    let text = reserved_text_width(label, metrics.label_size());
    let padding = metrics.space(spacing::TIGHT + spacing::HALF) * 2.0;
    let border = px(HAIRLINE_WIDTH) * 2.0;
    let track_pad = metrics.space(spacing::HALF) * 2.0;
    let track_border = px(HAIRLINE_WIDTH) * 2.0;
    let cap = settings_row_content_cap(metrics) - track_pad - track_border;
    (text + padding + border).min(cap)
}

/// Border-box floor for a [`compact_button`] label.
pub(crate) fn compact_label_reserved_width(label: &str, metrics: Metrics) -> Pixels {
    let text = reserved_text_width(label, metrics.caption_size());
    let padding = metrics.space(spacing::TIGHT + 2.0) * 2.0;
    let border = px(HAIRLINE_WIDTH) * 2.0;
    (text + padding + border).min(settings_row_content_cap(metrics))
}

/// Border-box floor for a [`kbd`].
pub(crate) fn kbd_reserved_width(label: &str, metrics: Metrics) -> Pixels {
    let text = reserved_text_width(label, kbd_text_size(metrics));
    let padding = metrics.space(spacing::HAIRLINE + 1.0) * 2.0;
    let border = px(HAIRLINE_WIDTH) * 2.0;
    (text + padding + border).min(settings_row_content_cap(metrics))
}

/// A short label above a group of controls.
pub fn section_label(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    // An eyebrow, not a heading: small and quiet, so the content under it leads.
    div()
        .flex_none()
        .text_size(metrics.caption_size())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(label.into())
}

/// A tinted block that carries a notice, a question or a failure in one tone.
///
/// The left edge carries the tone as a solid bar, so a warning is told apart from a
/// failure at a glance and the text keeps its full contrast on the tint.
pub fn banner(tone: Tone, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .gap(metrics.space(spacing::HAIRLINE))
        .px(metrics.space(spacing::SNUG + 2.0))
        .py(metrics.space(spacing::TIGHT + 2.0))
        .rounded(metrics.radius_large())
        .bg(tone.chip_background())
        .border_1()
        .border_color(theme::faded(tone.text(), 0.22))
        .text_size(metrics.label_size())
}

/// A finished notification: the banner's shape, with a mark, a title and one line.
///
/// It is the same block the inline notices use, so a toast and a form's error do not
/// look like two different products.
#[cfg_attr(not(test), allow(dead_code))]
pub fn notice(
    tone: Tone,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    banner(tone, metrics)
        .gap(metrics.space(spacing::HAIRLINE + 1.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .child(status_dot(tone, metrics))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(title.into()),
                ),
        )
        .child(
            div()
                .pl(metrics.space(spacing::TIGHT + STATUS_DOT_SIZE))
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(body.into()),
        )
}

/// The width of the label column of a [`field_row`], in logical pixels before zoom.
const FIELD_ROW_LABEL_WIDTH: f32 = 104.0;

/// A label beside the control it names, for the forms.
pub fn field_row(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::SNUG))
        .min_w_0()
        .child(
            div()
                .flex_none()
                .w(metrics.scale(FIELD_ROW_LABEL_WIDTH))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(label.into()),
        )
}

/// The face of a text field in one state.
///
/// A field is a surface, not a button: it keeps its raised fill and says focus or
/// rejection with a doubled border in the focus or danger colour. Those two are
/// different tokens as well, so the difference survives a monochrome screenshot.
#[must_use]
pub fn field_face(state: ControlState) -> ControlFace {
    let resting = ControlFace::new(
        Some(palette::CARD),
        Some(palette::BORDER),
        palette::TEXT_PRIMARY,
    );
    match state {
        ControlState::Hovered => resting.with_border(palette::BORDER_STRONG),
        ControlState::Pressed => resting.with_border(palette::BORDER_STRONG).pressed(),
        ControlState::Selected => resting.with_mark(palette::ACCENT),
        ControlState::Focused => resting.ringed(palette::FOCUS_RING),
        ControlState::Invalid => resting.ringed(palette::DANGER),
        ControlState::Disabled => ControlFace::new(
            Some(palette::DISABLED_SURFACE),
            Some(palette::BORDER),
            palette::DISABLED_TEXT,
        ),
        ControlState::Loading => resting.busy(),
        ControlState::Resting => resting,
    }
}

/// The state of a field the caller is typing into or has had rejected; a rejection is
/// said before the focus.
#[must_use]
pub fn field_state(focused: bool, invalid: bool) -> ControlState {
    if invalid {
        ControlState::Invalid
    } else if focused {
        ControlState::Focused
    } else {
        ControlState::Resting
    }
}

/// The face of a search box in one state: a [`field_face`] on the fill where its hint
/// reads best, the window's floor in a dark palette and the card in a light one. An
/// unavailable one keeps the disabled fill.
#[must_use]
pub fn search_face(state: ControlState) -> ControlFace {
    let face = field_face(state);
    if state == ControlState::Disabled {
        face
    } else {
        face.with_fill(match theme::appearance() {
            theme::Appearance::Dark => palette::CANVAS,
            theme::Appearance::Light => palette::CARD,
        })
    }
}

/// Draws the one surface of every search box on `base`: the [`search_face`] fill, edge
/// and focus ring, the medium corner, and the stronger edge under the pointer.
pub fn field_surface<E: InteractiveElement + Styled>(
    base: E,
    state: ControlState,
    metrics: Metrics,
) -> E {
    let base = painted(base.rounded(metrics.radius_medium()), search_face(state));
    if state == ControlState::Resting {
        let hover = theme::swatch(palette::BORDER_STRONG);
        base.hover(move |style| style.border_color(hover))
    } else {
        base
    }
}

/// The padding that keeps a field's content `inset` from its resting edge: the ring of a
/// focused or rejected field is wider, and the words must not move when it is drawn.
#[must_use]
pub fn field_inset(state: ControlState, inset: Pixels) -> Pixels {
    let wider = search_face(state).border_width_px() - HAIRLINE_WIDTH;
    (inset - px(wider)).max(px(0.0))
}

/// The frame a text field is drawn inside: fill, hairline border, focus ring.
///
/// The caller keeps its own [`crate::app::text_field::TextField`] and puts it in here, so
/// the frame and the editing behaviour can be reviewed apart.
#[cfg_attr(not(test), allow(dead_code))]
pub fn field_frame(state: ControlState, metrics: Metrics) -> Div {
    let face = field_face(state);
    let base = painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .h(metrics.control_height())
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::TIGHT + 2.0))
            .rounded(metrics.radius_medium()),
        face,
    );
    if face.is_busy() {
        base.child(loading_indicator(metrics))
    } else {
        base
    }
}

/// The card used for every non-populated section state.
///
/// Empty, loading and failed sections share one skeleton — tone, title,
/// body and an optional next step — so the difference between them is what the
/// copy says and which tone carries it, never the shape of the card.
pub fn state_card(
    tone: Tone,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    next_step: Option<SharedString>,
    metrics: Metrics,
) -> Div {
    let emblem_icon = match tone {
        Tone::Danger => None,
        Tone::Warning => None,
        _ => Some(Icon::Layers),
    };
    state_card_with_icon(tone, emblem_icon, title, body, next_step, metrics)
}

/// The edge of a state card's emblem tile, in logical pixels before zoom.
const STATE_EMBLEM_SIZE: f32 = 44.0;

/// The edge of the icon inside a state card's emblem tile.
const STATE_EMBLEM_ICON_SIZE: f32 = 20.0;

/// The widest a state card's lines of words grow, so a long reason wraps into a
/// readable column instead of one line across a wide pane.
const STATE_CARD_WORDS_MAX_WIDTH: f32 = 480.0;

/// [`state_card`] with a chosen emblem: the destination's own icon reads better than
/// a dot when a page is simply empty.
pub fn state_card_with_icon(
    tone: Tone,
    emblem_icon: Option<Icon>,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    next_step: Option<SharedString>,
    metrics: Metrics,
) -> Div {
    let emblem = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(STATE_EMBLEM_SIZE))
        .rounded(metrics.radius_large())
        .bg(tone.chip_background())
        .border_1()
        .border_color(theme::faded(tone.text(), 0.28))
        .child(match emblem_icon {
            Some(icon) => icons::icon(icon, metrics.scale(STATE_EMBLEM_ICON_SIZE), tone.text())
                .into_any_element(),
            None => attention_dot(tone, metrics),
        });

    // Each line of words goes through [`capped_text`]: a column with `w_full()` and a
    // `max_w` asks its wrapping text for its height at the card's whole width and then
    // paints it at the cap, so a sentence that fits across the card but not inside the
    // cap kept a one-line box, painted two lines and ran into the padding and the step
    // under it (R1, R5).
    let cap = metrics.scale(STATE_CARD_WORDS_MAX_WIDTH);
    let mut text = div()
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::HAIRLINE + 2.0))
        .child(capped_text(
            cap,
            div()
                .whitespace_normal()
                .text_size(metrics.title_size())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .font_weight(metrics.title_weight())
                .text_center()
                .debug_selector(|| "state.card.title".to_owned())
                .child(title.into()),
        ))
        .child(capped_text(
            cap,
            div()
                .whitespace_normal()
                .text_size(metrics.body_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .font_weight(metrics.body_weight())
                .text_center()
                .debug_selector(|| "state.card.body".to_owned())
                .child(body.into()),
        ));
    if let Some(step) = next_step {
        text = text.child(
            capped_text(
                cap,
                div()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(match tone {
                        Tone::Neutral | Tone::Planned => theme::swatch(palette::TEXT_MUTED),
                        tone => tone.text(),
                    })
                    .text_center()
                    .debug_selector(|| "state.card.step".to_owned())
                    .child(step),
            )
            .mt(metrics.space(spacing::HAIRLINE)),
        );
    }

    div()
        .debug_selector(|| "state.card".to_owned())
        .flex()
        .flex_col()
        .items_center()
        .gap(metrics.space(spacing::BASE))
        .w_full()
        .px(metrics.space(spacing::LOOSE))
        .py(metrics.space(spacing::LOOSE + 16.0))
        .rounded(metrics.radius_large())
        .bg(theme::swatch(palette::SURFACE))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .elevation(Elevation::Raised)
        .child(emblem)
        .child(text)
}

/// The mark on a waiting card.
///
/// Full motion fades it in once. Reduced motion draws it at full strength immediately,
/// and the card's words stay either way. The fade is not a loop: a load that takes
/// time is still told by the warning copy, not by something that keeps moving.
pub(crate) fn attention_dot(tone: Tone, metrics: Metrics) -> AnyElement {
    let dot = status_mark(tone, metrics.scale(ATTENTION_MARK_SIZE));
    if tone == Tone::Warning && theme::motion_allowed() {
        dot.debug_selector(|| "state.motion.pulse".to_owned())
            .with_animation(
                "state.motion",
                Animation::new(theme::Motion::BASE).with_easing(theme::ease_out()),
                |dot, delta| dot.opacity(0.35 + 0.65 * delta),
            )
            .into_any_element()
    } else if tone == Tone::Warning {
        dot.debug_selector(|| "state.motion.still".to_owned())
            .into_any_element()
    } else {
        dot.into_any_element()
    }
}

/// The face of a list row in one state.
#[must_use]
pub fn row_face(state: ControlState) -> ControlFace {
    let resting = ControlFace::new(
        Some(palette::CARD),
        Some(palette::BORDER),
        palette::TEXT_PRIMARY,
    );
    match state {
        ControlState::Hovered => resting
            .with_fill(palette::SURFACE_HOVER)
            .with_border(palette::BORDER_STRONG),
        ControlState::Pressed => resting
            .with_fill(palette::SURFACE_PRESSED)
            .with_border(palette::BORDER_STRONG)
            .pressed(),
        ControlState::Selected => resting
            .with_fill(palette::SURFACE_SELECTED)
            .with_border(palette::BORDER_STRONG)
            .with_mark(palette::ACCENT),
        ControlState::Focused => resting.ringed(palette::FOCUS_RING),
        ControlState::Invalid => resting.ringed(palette::DANGER),
        ControlState::Disabled => ControlFace::new(
            Some(palette::DISABLED_SURFACE),
            Some(palette::BORDER),
            palette::DISABLED_TEXT,
        ),
        ControlState::Loading => resting.busy(),
        ControlState::Resting => resting,
    }
}

/// A list row frame shared by hosts, sessions and transfers.
pub fn row(metrics: Metrics) -> Div {
    painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_h(metrics.list_row_height() + metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::BASE - 2.0))
            .py(metrics.space(spacing::TIGHT + 2.0))
            .rounded(metrics.radius_large()),
        row_face(ControlState::Resting),
    )
    .hover(hover_style(row_face(ControlState::Hovered)))
}

/// [`row`] in a state the caller owns: the chosen row, the focused row, or the one whose
/// transfer failed.
#[cfg_attr(not(test), allow(dead_code))]
pub fn row_with_state(state: ControlState, metrics: Metrics) -> Div {
    let face = row_face(state);
    let base = painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .w_full()
            .min_h(metrics.list_row_height() + metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::BASE - 2.0))
            .py(metrics.space(spacing::TIGHT + 2.0))
            .rounded(metrics.radius_large()),
        face,
    );
    let base = match face.mark_token() {
        Some(token) => base.child(mark_bar(token, metrics)),
        None => base,
    };
    if face.is_busy() {
        base.child(loading_indicator(metrics))
    } else {
        base
    }
}

/// The face of one menu entry in one state.
#[must_use]
pub fn menu_item_face(state: ControlState) -> ControlFace {
    let resting = ControlFace::new(None, None, palette::TEXT_SECONDARY);
    match state {
        ControlState::Hovered => resting
            .with_fill(palette::SURFACE_HOVER)
            .with_text(palette::TEXT_PRIMARY),
        ControlState::Pressed => resting
            .with_fill(palette::SURFACE_PRESSED)
            .with_text(palette::TEXT_PRIMARY)
            .pressed(),
        ControlState::Selected => ControlFace::new(
            Some(palette::ACCENT_TINT),
            Some(palette::ACCENT_TINT),
            palette::ACCENT_ON_TINT,
        )
        .with_mark(palette::ACCENT),
        ControlState::Focused => resting.ringed(palette::FOCUS_RING),
        ControlState::Invalid => resting.ringed(palette::DANGER),
        ControlState::Disabled => ControlFace::new(None, None, palette::DISABLED_TEXT),
        ControlState::Loading => resting.busy(),
        ControlState::Resting => resting,
    }
}

/// The surface every floating layer that is not a dialog is drawn on - a menu, the
/// command palette, a tooltip, a toast, a floating control bar (ADR-7): the raised
/// layer, a strong hairline, the card radius (8) and the overlay elevation, so all of
/// them read as one kind of object above the page.
pub fn popover_surface() -> Div {
    div()
        .rounded(theme::metrics().radius_large())
        .bg(theme::swatch(palette::RAISED))
        .border_1()
        .border_color(theme::swatch(palette::BORDER_STRONG))
        .elevation(Elevation::Overlay)
}

/// The width of the command palette, in logical pixels (ADR-7): wide enough for a
/// title, target, shortcut and the category picker.
pub const PALETTE_WIDTH: f32 = 656.0;

/// The narrowest a [`menu_card`] is drawn, in logical pixels before zoom.
pub const MENU_MIN_WIDTH: f32 = 200.0;

/// The floating card a menu is drawn in: the [`popover_surface`], so it reads as over
/// the page and not part of it.
///
/// Every context and drop-down menu uses this card, so a session row's menu and a tab's
/// menu are the same object.
pub fn menu_card(selector: &'static str, metrics: Metrics) -> Div {
    popover_surface()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .min_w(metrics.scale(MENU_MIN_WIDTH))
        .gap(px(HAIRLINE_WIDTH))
        .p(metrics.space(spacing::HAIRLINE))
}

/// One command of a [`menu_card`]: an optional icon and a label.
///
/// An unavailable command stays in its place, muted and without a pointer, so the menu
/// does not change shape with the selection; a destructive one is drawn in the danger
/// tone before it is pressed. A command without an icon keeps the icon's room empty,
/// so every label of a menu starts at the same edge whichever of them carry an icon.
/// The label is named `<selector>.label` for the tests that read where it starts.
pub fn menu_entry(
    label: impl Into<SharedString>,
    selector: &'static str,
    icon: Option<Icon>,
    enabled: bool,
    danger: bool,
    metrics: Metrics,
) -> gpui::Stateful<Div> {
    menu_entry_selected(label, selector, icon, enabled, danger, false, metrics)
}

/// One command of a [`menu_card`] that can also be the keyboard's current row.
///
/// It is [`menu_entry`] with the keyboard selection drawn: an interactive fill and
/// a bar at the row's leading edge, so the current row is read from a shape and not
/// from colour alone (ADR-5). Callers that never move a keyboard cursor keep using
/// [`menu_entry`], which is this with `selected` unset.
pub fn menu_entry_selected(
    label: impl Into<SharedString>,
    selector: &'static str,
    icon: Option<Icon>,
    enabled: bool,
    danger: bool,
    selected: bool,
    metrics: Metrics,
) -> gpui::Stateful<Div> {
    let hover = theme::swatch(palette::SURFACE_HOVER);
    let color = if !enabled {
        theme::swatch(palette::TEXT_MUTED)
    } else if danger {
        theme::swatch(palette::DANGER)
    } else {
        theme::swatch(palette::TEXT_PRIMARY)
    };
    let danger_hover = theme::swatch(palette::DANGER_TINT);
    let accent = theme::swatch(palette::ACCENT);
    let selected_fill = theme::swatch_over(palette::SURFACE_SELECTED, palette::RAISED);
    div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        // A menu entry is one compact control high (28): menus list many commands,
        // and a dense, even rhythm is what makes them quick to scan (ADR-7).
        .h(metrics.compact_control_height())
        .px(metrics.space(spacing::TIGHT))
        .rounded(metrics.radius_small())
        .text_size(metrics.label_size())
        .text_color(color)
        .when(enabled && !selected, |item| {
            let hover = if danger { danger_hover } else { hover };
            item.cursor_pointer().hover(move |style| style.bg(hover))
        })
        .when(selected, |item| {
            item.cursor_pointer()
                .bg(selected_fill)
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(metrics.space(spacing::HAIRLINE))
                        .bottom(metrics.space(spacing::HAIRLINE))
                        .w(metrics.space(spacing::HALF))
                        .rounded_full()
                        .bg(accent)
                        .debug_selector(move || format!("{selector}.selected")),
                )
                .hover(move |style| style.bg(selected_fill))
        })
        .child(match icon {
            Some(icon) => icons::icon(icon, metrics.small_icon_size(), color).into_any_element(),
            None => div()
                .flex_none()
                .size(metrics.small_icon_size())
                .into_any_element(),
        })
        // The label takes the room, so a shortcut appended after it sits at the far end
        // without pushing on the gap between the icon and the word.
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .debug_selector(move || format!("{selector}.label"))
                .child(label.into()),
        )
}

/// Moves a menu cursor by `delta` rows (sign is the direction), skipping rows that
/// cannot be activated and wrapping at either end; `None` starts at the first or the
/// last selectable row (ADR-5).
pub(super) fn step_menu_cursor(
    current: Option<usize>,
    selectable: &[bool],
    delta: isize,
) -> Option<usize> {
    let len = selectable.len();
    if len == 0 || !selectable.iter().any(|row| *row) {
        return None;
    }
    let first = selectable.iter().position(|row| *row)?;
    let last = selectable.iter().rposition(|row| *row)?;
    let Some(start) = current.filter(|index| *index < len && selectable[*index]) else {
        return Some(if delta < 0 { last } else { first });
    };
    let step = if delta < 0 { len - 1 } else { 1 };
    let mut index = start;
    for _ in 0..len {
        index = (index + step) % len;
        if selectable[index] {
            return Some(index);
        }
    }
    Some(start)
}

/// The shortcut at the far end of a [`menu_entry`]: the binding in force, quiet, so
/// the command's own word is what the eye reads first.
///
/// The caller names it when a test reads it; an action with no binding draws none.
pub fn menu_shortcut(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .pl(metrics.space(spacing::BASE))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(label.into())
}

/// The check at the far end of a [`menu_entry`] whose setting is on.
pub fn menu_check(metrics: Metrics) -> Div {
    div()
        .flex_none()
        .pl(metrics.space(spacing::BASE))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child("\u{2713}")
}

/// The small heading over one group of a [`menu_card`]'s entries.
pub fn menu_section(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .px(metrics.space(spacing::TIGHT))
        .pt(metrics.space(spacing::NARROW))
        .pb(metrics.space(spacing::HALF))
        .text_size(metrics.caption_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(label.into())
}

/// A [`menu_card`] with its entrance: it rises the few pixels into the
/// place it is anchored at, once per opening (`id` names the opening), and is simply
/// there under reduced motion.
///
/// The rise is a margin on the anchored card, not a move of the anchor, so the menu
/// still opens where it was asked to and its entries are pressable from the first
/// frame.
pub fn menu_enter(
    menu: impl IntoElement + Styled + 'static,
    id: impl Into<ElementId>,
) -> AnyElement {
    theme::enter(menu, id, Enter::Rise)
}

/// A bar of controls that floats over a picture or a page: the raised layer with a
/// strong edge and a mid shadow, like a menu, so it reads as above what it controls.
///
/// The remote desktop's zoom and full-screen controls are drawn on it. The caller
/// places it and adds the controls; a press on the bar stays on the bar.
pub fn floating_bar(metrics: Metrics) -> Div {
    popover_surface()
        .occlude()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::HALF))
        .p(metrics.space(spacing::HAIRLINE))
}

/// The hairline between groups of [`menu_entry`]s.
pub fn menu_divider(metrics: Metrics) -> Div {
    div()
        .flex_none()
        .h(px(HAIRLINE_WIDTH))
        .mx(metrics.space(spacing::HAIRLINE))
        .my(metrics.space(spacing::HALF))
        .bg(theme::swatch(palette::BORDER))
}

/// The panel a choice menu is drawn in: a [`menu_card`] without a selector.
#[cfg_attr(not(test), allow(dead_code))]
pub fn menu_panel(metrics: Metrics) -> Div {
    menu_card("menu.panel", metrics).flex_none().min_w_0()
}

/// One value of a [`menu_panel`], drawn from the [`menu_item_face`] table.
#[cfg_attr(not(test), allow(dead_code))]
pub fn menu_item(label: impl Into<SharedString>, selected: bool, metrics: Metrics) -> Div {
    let state = if selected {
        ControlState::Selected
    } else {
        ControlState::Resting
    };
    let face = menu_item_face(state);
    let base = painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::SNUG))
            .h(metrics.compact_control_height())
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .child(label.into()),
        face,
    );
    if selected {
        // The chosen entry keeps its own face under the pointer: the row has to keep
        // saying which value is set while the pointer travels through the menu.
        base
    } else {
        base.hover(hover_style(menu_item_face(ControlState::Hovered)))
    }
}

/// The face of a dialog's own surface.
#[must_use]
pub fn dialog_face() -> ControlFace {
    ControlFace::new(
        Some(palette::OVERLAY),
        Some(palette::BORDER_STRONG),
        palette::TEXT_PRIMARY,
    )
}

/// The surface every dialog-level layer is drawn on - a [`modal`]'s card and the
/// command palette: the overlay layer with a strong edge, the dialog radius and the
/// highest elevation, its content clipped to its corners.
///
/// It takes no presses through it: what is under a dialog is not reached through it.
pub fn dialog_surface() -> Div {
    painted(
        div()
            .flex()
            .flex_col()
            .rounded(theme::metrics().radius_xlarge())
            .elevation(Elevation::Overlay)
            .overflow_hidden()
            .occlude(),
        dialog_face(),
    )
}

/// The centred panel a dialog is drawn on: the overlay layer at the highest elevation.
#[cfg_attr(not(test), allow(dead_code))]
pub fn dialog_panel(metrics: Metrics) -> Div {
    painted(
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .gap(metrics.space(spacing::BASE))
            .p(metrics.space(spacing::LOOSE))
            .rounded(metrics.radius_xlarge())
            .elevation(Elevation::Overlay),
        dialog_face(),
    )
}

/// The title block at the top of a [`dialog_panel`].
#[cfg_attr(not(test), allow(dead_code))]
pub fn dialog_header(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(metrics.space(spacing::SNUG))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.title_size())
                        .font_weight(metrics.title_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(title.into()),
                )
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(subtitle.into()),
                ),
        )
}

/// A value read as an endpoint: an address, a port, a path, a shortcut.
///
/// These are read character by character, so they are set in the terminal's own
/// monospace face while the labels around them stay in the interface face. It is one of
/// the two places the shell uses two families; the other is the terminal grid.
#[cfg_attr(not(test), allow(dead_code))]
pub fn endpoint(value: impl Into<SharedString>, metrics: Metrics) -> Div {
    let value: SharedString = value.into();
    copy_on_click(
        div()
            .flex_none()
            .min_w_0()
            .truncate()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.label_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY)),
        value.to_string(),
    )
    .child(value)
}

/// Makes a value one click away from the clipboard.
///
/// The shell draws its text itself, and a drawn line cannot be dragged over and
/// selected the way a document's can; the values a person copies elsewhere -
/// addresses, paths, fingerprints, the reason a connection failed - therefore copy
/// whole on a click, and the window says so with a toast ([`crate::app::actions::ShowCopied`]).
pub fn copy_on_click(base: Div, text: impl Into<String>) -> Div {
    let text: String = text.into();
    let hover = theme::swatch(palette::TEXT_PRIMARY);
    base.cursor_pointer()
        .hover(move |style| style.text_color(hover).underline())
        .on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
            window.dispatch_action(Box::new(crate::app::actions::ShowCopied), cx);
        })
}

/// The length of a [`loading_indicator`]'s track, in logical pixels before zoom.
const LOADING_TRACK_WIDTH: f32 = 36.0;

/// The length of the filled part of a [`loading_indicator`].
const LOADING_FILL_WIDTH: f32 = 14.0;

/// The thickness of a [`loading_indicator`], in device-independent pixels: a line,
/// so it stays a line at every text size.
const LOADING_BAR_THICKNESS: f32 = 2.0;

/// A short in-flight bar: the work is running, and the word beside it says what.
///
/// The bar never carries the meaning on its own - a loading button also says what it is
/// doing - and with motion reduced it is drawn still instead of moving.
#[cfg_attr(not(test), allow(dead_code))]
pub fn loading_indicator(metrics: Metrics) -> AnyElement {
    let bar = div()
        .flex_none()
        .w(metrics.scale(LOADING_TRACK_WIDTH))
        .h(px(LOADING_BAR_THICKNESS))
        .rounded_full()
        .bg(theme::swatch(palette::LOADING_TRACK))
        .child(
            div()
                .w(metrics.scale(LOADING_FILL_WIDTH))
                .h_full()
                .rounded_full()
                .bg(theme::swatch(palette::LOADING_FILL)),
        );
    if theme::motion_allowed() {
        bar.debug_selector(|| "state.loading.motion".to_owned())
            .with_animation(
                "state.loading",
                Animation::new(theme::Motion::BASE).with_easing(theme::ease_out()),
                |bar, delta| bar.opacity(0.4 + 0.6 * delta),
            )
            .into_any_element()
    } else {
        bar.debug_selector(|| "state.loading.still".to_owned())
            .into_any_element()
    }
}

/// A label/value pair stacked in a row.
pub fn stacked(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(metrics.space(spacing::HALF))
        .child(
            div()
                .text_size(metrics.body_size())
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .truncate()
                .child(label.into()),
        )
        .child(
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .truncate()
                .child(value.into()),
        )
}

/// A hairline between two groups of controls.
pub fn divider_vertical(metrics: Metrics) -> Div {
    div()
        .flex_none()
        .w(px(HAIRLINE_WIDTH))
        .h(metrics.icon_size())
        .bg(theme::swatch(palette::BORDER))
}

/// The small floating label a control shows under the pointer.
pub struct Tooltip {
    text: SharedString,
}

/// Keep short hints close to their control. Wrap explanations and paths.
const TOOLTIP_TEXT_WIDTH: f32 = 360.0;
const TOOLTIP_LINES: usize = 8;

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let metrics = theme::metrics();
        #[cfg(test)]
        SHOWN_TOOLTIP.with(|shown| *shown.borrow_mut() = Some(self.text.to_string()));

        let size = metrics.caption_size();
        let cap = metrics
            .scale(TOOLTIP_TEXT_WIDTH)
            .min((window.viewport_size().width - metrics.space(spacing::LOOSE) * 2.0).max(size));
        let style = window.text_style();
        let mut width = size;
        for line in self
            .text
            .lines()
            .take(TOOLTIP_LINES)
            .filter(|line| !line.is_empty())
        {
            // A diagnostic may include an entire command or a long unbroken path.
            if line.len() > 512 {
                width = cap;
                break;
            }
            let run = style.to_run(line.len());
            let measured = window
                .text_system()
                .layout_line(line, size, &[run], None)
                .width;
            width = width.max(measured.ceil() + px(HAIRLINE_WIDTH));
            if width >= cap {
                break;
            }
        }
        popover_surface()
            .debug_selector(|| "tooltip".to_owned())
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::NARROW))
            .rounded(metrics.radius_medium())
            .text_size(size)
            .line_height(size * 1.5)
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(
                div()
                    .w(width.min(cap))
                    .whitespace_normal()
                    .overflow_hidden()
                    .line_clamp(TOOLTIP_LINES)
                    .child(self.text.clone()),
            )
    }
}

#[cfg(test)]
thread_local! {
    /// The words of the tooltip drawn last, for the tests.
    static SHOWN_TOOLTIP: std::cell::RefCell<Option<String>> = const {
        std::cell::RefCell::new(None)
    };
}

/// The words of the tooltip drawn since the last call, if one was drawn, for the tests
/// that read what hovering a control says.
#[cfg(test)]
pub fn take_shown_tooltip() -> Option<String> {
    SHOWN_TOOLTIP.with(|shown| shown.borrow_mut().take())
}

/// Builds the tooltip callback a stateful element takes.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_window, cx| cx.new(|_cx| Tooltip { text: text.clone() }).into()
}

/// A card: a block of content on the surface layer, resting on the page at a low
/// elevation.
///
/// It is the one container a page groups its content in - a settings section, a home
/// tile, a status panel - so the corner, edge and shadow of every card agree.
pub fn card(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(metrics.space(spacing::SNUG))
        .p(metrics.space(spacing::BASE))
        .rounded(metrics.radius_large())
        .bg(theme::swatch(palette::CARD))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .elevation(Elevation::Raised)
}

/// Quiet section heading above a Settings group card, with optional concise subtitle (R13).
pub fn settings_section_heading(
    title: impl Into<SharedString>,
    subtitle: Option<&str>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .px(metrics.space(spacing::HAIRLINE))
        .gap(metrics.space(spacing::HAIRLINE))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(metrics.caption_size())
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(title.into()),
        )
        .when_some(subtitle.filter(|text| !text.is_empty()), |column, text| {
            column.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(SharedString::from(text.to_owned())),
            )
        })
}

/// Clean flat-hairline card container for Settings sub-pages (R13).
///
/// Shares the Settings surface layer, subtle border, and comfortable padding without
/// adding nested shadow clutter so complex panels (Security, Sync, AI, MCP) stay calm.
pub fn settings_surface_card(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::SNUG))
        .p(metrics.space(spacing::BASE))
        .rounded(metrics.radius_large())
        .bg(theme::swatch(palette::CARD))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
}

/// A section told by space alone: a quiet heading over rows divided by the subtle
/// hairline, with no fill, no edge and no side padding, so its words line up with the
/// page's and it never draws a box inside a box (R1, ADR-1).
///
/// It replaces [`settings_surface_card`] page by page. Row `i` is `<selector>.row.<i>`.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn plain_section(
    selector: &'static str,
    title: Option<SharedString>,
    note: Option<&str>,
    rows: impl IntoIterator<Item = AnyElement>,
    metrics: Metrics,
) -> Div {
    let subtle = theme::swatch(palette::BORDER_SUBTLE);
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .children(title.map(|title| {
            settings_section_heading(title, note, metrics)
                .px(px(0.0))
                .pb(metrics.space(spacing::HAIRLINE))
        }))
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .debug_selector(move || format!("{selector}.row.{index}"))
                .w_full()
                .min_w_0()
                .py(metrics.space(spacing::TIGHT))
                .when(index > 0, |row| row.border_t_1().border_color(subtle))
                .child(row)
        }))
}

/// Compact quiet pill badge for Settings metadata (polarity tags, installed state, counts) (R12, R13).
pub fn settings_pill_badge(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    let (bg, fg) = match tone {
        Tone::Accent => (
            theme::swatch(palette::ACCENT_TINT),
            theme::swatch(palette::ACCENT_ON_TINT),
        ),
        Tone::Neutral => (
            theme::swatch(palette::SURFACE_SELECTED),
            theme::swatch(palette::TEXT_SECONDARY),
        ),
        other => (other.chip_background(), other.text()),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(metrics.space(spacing::NARROW))
        .py(px(HAIRLINE_WIDTH))
        .rounded(metrics.radius_small())
        .bg(bg)
        .text_size(kbd_text_size(metrics))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into())
}

/// The card a session's state is laid over its terminal in: why it ended, or that it is
/// on its way (R3).
///
/// It floats over the grid, so it is the raised layer at the overlay elevation. The
/// emblem tile carries the tone, the title states the state and the optional line says
/// what it means; the caller appends the actions and any disclosure. A press on the card
/// stays on the card: it occludes the grid under it, while the grid around it keeps its
/// pointer.
///
/// The card has no width of its own: it is placed through [`status_card_slot`], which
/// caps it the way [`capped_text`] caps a line. A card that carried `w_full` and a
/// `max_w` in a column was asked for its height at the column's whole width and painted
/// at the cap, so a long diagnostic painted more lines than its box held and ran out of
/// the card (R5).
pub fn status_card(
    tone: Tone,
    emblem: AnyElement,
    title: Div,
    detail: Option<Div>,
    metrics: Metrics,
) -> Div {
    div()
        .occlude()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_0()
        .gap(metrics.space(spacing::SNUG))
        .p(metrics.space(spacing::WIDE))
        .rounded(metrics.radius_xlarge())
        .bg(theme::swatch(palette::RAISED))
        .border_1()
        .border_color(theme::swatch(palette::BORDER_STRONG))
        .elevation(Elevation::Overlay)
        .cursor_default()
        .child(
            div()
                .flex()
                .items_start()
                .gap(metrics.space(spacing::SNUG))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.large_control_height())
                        .rounded(metrics.radius_large())
                        .bg(tone.chip_background())
                        .child(emblem),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::HALF))
                        .child(
                            title
                                .whitespace_normal()
                                .text_size(metrics.title_size())
                                .font_weight(metrics.title_weight())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY)),
                        )
                        .children(detail.map(|detail| {
                            detail
                                .whitespace_normal()
                                .text_size(metrics.label_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        })),
                ),
        )
}

/// The length of a [`switch`]'s track, in logical pixels before zoom.
const SWITCH_WIDTH: f32 = 34.0;

/// The height of a [`switch`]'s track, in logical pixels before zoom.
const SWITCH_HEIGHT: f32 = 20.0;

/// The gap between a [`switch`]'s knob and its track.
const SWITCH_INSET: f32 = 3.0;

/// An on/off switch for a setting that takes effect at once.
///
/// The knob's side says the state before its colour does: off sits left on a grey
/// track, on sits right on the accent-hued track. The knob keeps the graphic floor on
/// both tracks, hovered or not, in both palettes. The caller gives it an id and a click;
/// the switch only draws.
#[cfg_attr(not(test), allow(dead_code))]
pub fn switch(on: bool, metrics: Metrics) -> Div {
    let width = metrics.scale(SWITCH_WIDTH);
    let height = metrics.scale(SWITCH_HEIGHT);
    let inset = metrics.scale(SWITCH_INSET);
    let knob = height - inset * 2.0;
    let track = if on {
        palette::TRACK_ON
    } else {
        palette::TRACK_OFF
    };
    let hover = theme::swatch(if on {
        palette::TRACK_ON_HOVER
    } else {
        palette::TRACK_OFF_HOVER
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .w(width)
        .h(height)
        .px(inset)
        .rounded_full()
        .bg(theme::swatch(track))
        .cursor_pointer()
        .when(on, |track| track.justify_end())
        .when(!on, |track| track.justify_start())
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .flex_none()
                .size(knob)
                .rounded_full()
                .bg(theme::swatch(palette::KNOB))
                .elevation(Elevation::Raised),
        )
}

/// The hover group a [`checkbox_box`] follows, so the label's row lights the box.
pub const CHECK_GROUP: &str = "checkbox";

/// The edge of a [`checkbox_box`], in logical pixels before zoom.
const CHECKBOX_SIZE: f32 = 16.0;

/// The edge of the tick inside a checked [`checkbox_box`].
const CHECKBOX_TICK_SIZE: f32 = 12.0;

/// The box of a checkbox alone: a hollow square that fills with the accent and a tick
/// when checked.
///
/// It is drawn as what it is - a checkbox - rather than borrowing a chevron, which reads
/// as "open this". Under the pointer of its [`CHECK_GROUP`] an empty box takes the
/// accent edge, so the box says it can be picked before it is.
pub fn checkbox_box(checked: bool, metrics: Metrics) -> Div {
    let accent = theme::swatch(palette::ACCENT);
    let boxed = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(CHECKBOX_SIZE))
        .rounded(metrics.radius(radius::SMALL - 2.0))
        .border_1();
    if checked {
        boxed.bg(accent).border_color(accent).child(icons::icon(
            Icon::Check,
            metrics.scale(CHECKBOX_TICK_SIZE),
            theme::swatch(palette::ON_ACCENT),
        ))
    } else {
        boxed
            .bg(theme::swatch(palette::SURFACE))
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .group_hover(CHECK_GROUP, move |style| style.border_color(accent))
    }
}

/// A checkbox with its label, for a choice inside a form.
pub fn checkbox(
    id: &'static str,
    label: impl Into<SharedString>,
    checked: bool,
    metrics: Metrics,
) -> gpui::Stateful<Div> {
    let hover = theme::swatch(palette::TEXT_PRIMARY);
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .group(CHECK_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .cursor_pointer()
        .text_size(metrics.label_size())
        .text_color(theme::swatch(if checked {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_SECONDARY
        }))
        .hover(move |style| style.text_color(hover))
        .child(checkbox_box(checked, metrics))
        .child(label.into())
}

/// The width of a [`toast`], in logical pixels before zoom.
pub const TOAST_WIDTH: f32 = 340.0;

/// The side of the small round or square tile an icon sits on beside one line of
/// words - a toast's tone, a palette result's kind - in logical pixels before zoom.
pub const ICON_TILE: f32 = 24.0;

/// A finished notification: a tone's icon on its tint, a title and an optional line.
///
/// The caller gives it its id, its close button and its place in the stack; the toast
/// is the [`popover_surface`] and its words, like a menu and a tooltip (ADR-7).
#[cfg_attr(not(test), allow(dead_code))]
pub fn toast(
    tone: Tone,
    icon: Icon,
    title: Div,
    detail: Option<SharedString>,
    metrics: Metrics,
) -> Div {
    toast_with_action(tone, icon, title, detail, None, metrics)
}

/// A [`toast`] with one action under its words: a small text button such as "Open
/// note", which the caller wires to what it does (ADR-3).
pub fn toast_with_action(
    tone: Tone,
    icon: Icon,
    title: Div,
    detail: Option<SharedString>,
    action: Option<AnyElement>,
    metrics: Metrics,
) -> Div {
    popover_surface()
        .flex()
        .items_start()
        .gap(metrics.space(spacing::TIGHT + spacing::HALF))
        .w(metrics.scale(TOAST_WIDTH))
        .p(metrics.space(spacing::SNUG))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics.scale(ICON_TILE))
                .rounded_full()
                .bg(theme::swatch(tone.tint()))
                .child(icons::icon(icon, metrics.small_icon_size(), tone.text())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(
                    title
                        .text_size(metrics.label_size())
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY)),
                )
                .children(detail.map(|detail| {
                    // Collapse multi-line details (e.g. copied logs or diagnostics) into a
                    // compact single-paragraph preview so toast cards never grow tall enough
                    // to cover the window; the full text remains in the hover tooltip.
                    let flattened: String = detail
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>()
                        .join(" \u{00B7} ");
                    let preview = if flattened.chars().count() > 120 {
                        let clipped: String = flattened.chars().take(119).collect();
                        SharedString::from(format!("{clipped}\u{2026}"))
                    } else if flattened.is_empty() {
                        detail
                    } else {
                        SharedString::from(flattened)
                    };
                    div()
                        .min_w_0()
                        .max_h(metrics.caption_size() * 3.0)
                        .overflow_hidden()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .line_clamp(2)
                        .text_ellipsis()
                        .child(preview)
                }))
                .children(
                    action
                        .map(|action| div().flex().pt(metrics.space(spacing::HALF)).child(action)),
                ),
        )
}

/// A wrapping text with a width cap, centred in the row it is given, laid out at the
/// width it is painted at.
///
/// A wrapping text measures its lines once per width it is asked about and paints the
/// lines of the last ask. As a flex item of a column, a text with `w_full()` and a
/// `max_w` was asked for its height at the column's whole width - the cap is not
/// applied there - and then laid out and painted at the capped width: a line that fit
/// across the column but not inside the cap kept a one-line box and painted two, the
/// second over whatever came next (R1). Here the text is an item of a row, where its
/// width is the column's width clamped to the cap before its height is asked for, so
/// the box is as tall as the lines that are painted in it.
///
/// Every centred, capped, wrapping text in a column - an empty state's title and line,
/// a picker's hint - goes through this rather than putting `max_w` on the text itself.
pub fn capped_text(max_width: Pixels, text: Div) -> Div {
    capped(max_width, text)
}

/// Words for a line that ends in an ellipsis where it does not fit: the child of an
/// element with `.truncate()` (and `.min_w_0()` in a row).
///
/// It is the text element itself rather than the bare words so the tests can read back
/// the line as it was shaped and see the "…" that was drawn (R1); in the application it
/// is the same text a string child would give.
pub fn line_text(text: impl Into<SharedString>) -> StyledText {
    let text: SharedString = text.into();
    let element = StyledText::new(text.clone());
    #[cfg(test)]
    drawn::keep(text, element.layout().clone());
    element
}

/// [`line_text`] with the given byte ranges drawn in the accent at medium weight: the
/// part of a search result the query matched, so a list of answers says why each one
/// is there (the command palette).
///
/// The ranges must fall on character boundaries, which is what
/// [`crate::app::palette::highlights`] returns.
pub fn highlighted_text(
    text: impl Into<SharedString>,
    ranges: Vec<std::ops::Range<usize>>,
) -> StyledText {
    let style = gpui::HighlightStyle {
        color: Some(theme::swatch(palette::ACCENT).into()),
        font_weight: Some(gpui::FontWeight::SEMIBOLD),
        ..Default::default()
    };
    line_text(text).with_highlights(ranges.into_iter().map(|range| (range, style)))
}

/// The lines [`line_text`] shaped, as the tests read them back.
#[cfg(test)]
pub mod drawn {
    use std::cell::RefCell;

    use gpui::{SharedString, TextLayout};

    thread_local! {
        static LINES: RefCell<Vec<(SharedString, TextLayout)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn keep(text: SharedString, layout: TextLayout) {
        LINES.with(|lines| lines.borrow_mut().push((text, layout)));
    }

    /// Forgets the lines of earlier tests on this thread.
    pub fn clear() {
        LINES.with(|lines| lines.borrow_mut().clear());
    }

    /// The line `text` was last shaped into: the words that were drawn, with the "…"
    /// where they were cut.
    pub fn shown(text: &str) -> Option<String> {
        LINES.with(|lines| {
            lines
                .borrow()
                .iter()
                .rev()
                .find(|(words, _)| words.as_ref() == text)
                .map(|(_, layout)| layout.text())
        })
    }
}

/// Any block - a card, a column of words - centred with a width cap and laid out at the
/// width it is painted at, by the rule of [`capped_text`].
pub fn capped(max_width: Pixels, block: Div) -> Div {
    div()
        .flex()
        .flex_none()
        .justify_center()
        .w_full()
        .min_w_0()
        .child(block.w_full().min_w_0().max_w(max_width))
}

/// The widest a [`status_card`] grows, in logical pixels before zoom.
pub const STATUS_CARD_WIDTH: f32 = 440.0;

/// Places a [`status_card`] in the column it is shown in: centred, as wide as the
/// column up to [`STATUS_CARD_WIDTH`], and measured at the width it is painted at.
pub fn status_card_slot(card: Div, metrics: Metrics) -> Div {
    capped(metrics.scale(STATUS_CARD_WIDTH), card)
}

/// The edge of an [`empty_state`]'s icon tile, in logical pixels before zoom.
const EMPTY_EMBLEM_SIZE: f32 = 48.0;

/// The edge of the icon inside an [`empty_state`]'s tile.
const EMPTY_EMBLEM_ICON_SIZE: f32 = 22.0;

/// The widest an [`empty_state`]'s title and line grow before they wrap.
const EMPTY_WORDS_MAX_WIDTH: f32 = 420.0;

/// An empty page or section: an icon on the accent tint, a title, an optional line and
/// an optional next step.
///
/// "Empty" is a state of its own and says what to do next; it is not the failure card,
/// so it carries no status tone. The caller names it with its own selector when a page
/// has more than one way to be empty.
pub fn empty_state(
    icon: Icon,
    title: impl Into<SharedString>,
    body: Option<SharedString>,
    action: Option<AnyElement>,
    metrics: Metrics,
) -> Div {
    div()
        .debug_selector(|| "empty.state".to_owned())
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::SNUG))
        .px(metrics.space(spacing::LOOSE))
        .py(metrics.space(spacing::LOOSE + 8.0))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics.scale(EMPTY_EMBLEM_SIZE))
                .rounded(metrics.radius_xlarge())
                .bg(theme::swatch(palette::ACCENT_TINT))
                .child(icons::icon(
                    icon,
                    metrics.scale(EMPTY_EMBLEM_ICON_SIZE),
                    theme::swatch(palette::ACCENT_ON_TINT),
                )),
        )
        .child(capped_text(
            metrics.scale(EMPTY_WORDS_MAX_WIDTH),
            div()
                .whitespace_normal()
                .text_center()
                .text_size(metrics.title_size())
                .font_weight(metrics.title_weight())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .debug_selector(|| "empty.state.title".to_owned())
                .child(title.into()),
        ))
        .children(body.map(|body| {
            capped_text(
                metrics.scale(EMPTY_WORDS_MAX_WIDTH),
                div()
                    .debug_selector(|| "empty.state.body".to_owned())
                    .whitespace_normal()
                    .text_center()
                    .text_size(metrics.body_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(body),
            )
        }))
        .children(action.map(|action| {
            div()
                .debug_selector(|| "empty.state.action".to_owned())
                .mt(metrics.space(spacing::HAIRLINE))
                .child(action)
        }))
}

/// An [`empty_state`] with a standard clickable CTA button (for example, "Clear filter"
/// on an empty search result or a primary creation action on an empty list).
#[allow(clippy::too_many_arguments, dead_code)]
pub fn empty_state_with_cta(
    icon: Icon,
    title: impl Into<SharedString>,
    body: Option<SharedString>,
    cta_id: &'static str,
    cta_label: impl Into<SharedString>,
    cta_variant: Variant,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    metrics: Metrics,
) -> Div {
    let cta = button(cta_label, cta_variant, metrics)
        .id(cta_id)
        .debug_selector(move || cta_id.to_owned())
        .on_click(on_click)
        .into_any_element();
    empty_state(icon, title, body, Some(cta), metrics)
}

/// Standard modal width for narrow confirmations and short prompts, in logical pixels.
#[allow(dead_code)]
pub const MODAL_WIDTH_SM: f32 = 480.0;

/// Standard modal width for form dialogs (host, security, sync, backup), in logical pixels.
#[allow(dead_code)]
pub const MODAL_WIDTH_MD: f32 = 560.0;

/// Standard modal width for wide tool workspaces (batch, forwards, snippets), in logical pixels.
#[allow(dead_code)]
pub const MODAL_WIDTH_LG: f32 = 880.0;

/// The pieces of one centred dialog.
///
/// The subtitle is its own piece and is drawn at the top of the scrolling body.
pub struct ModalContent {
    /// The fixed header: icon tile, title, close button.
    pub header: Div,
    /// The sentence under the title, scrolled with the body.
    pub subtitle: Option<Div>,
    /// What the dialog asks or shows.
    pub body: AnyElement,
    /// The fixed row of actions, primary last.
    pub footer: Option<Div>,
}

/// What a press on the dimmed page around a [`modal`] does.
pub type ModalDismiss = Box<dyn Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static>;

/// How one dialog differs from the shared behaviour of [`modal`].
#[derive(Default)]
pub struct ModalBehaviour {
    /// A fixed top edge for search dialogs whose height changes with the results.
    pub top: Option<Pixels>,
    /// Entrance to use in place of the default dialog motion.
    pub entrance: Option<Enter>,
    /// The handle the scrolling body reports to, for a dialog that scrolls a field
    /// into view itself (the host editor).
    pub scroll: Option<gpui::ScrollHandle>,
    /// What a press on the scrim does. `None` keeps the dialog open: a form keeps what
    /// was typed until it is closed on purpose. Only a dialog with nothing to lose - a
    /// shortcut being captured - closes on a press outside.
    pub dismiss: Option<ModalDismiss>,
}

/// The fixed row of actions at the bottom of a [`modal`].
///
/// Keep the primary action last and separate the row from the scrolling body.
pub fn modal_footer(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_end()
        .flex_wrap()
        .gap(metrics.space(spacing::TIGHT))
        .px(metrics.space(spacing::LOOSE))
        .py(metrics.space(spacing::SNUG))
        .border_t_1()
        .border_color(theme::swatch(palette::BORDER))
}

/// The edge of a [`modal_icon`] tile, in logical pixels before zoom.
const MODAL_ICON_TILE: f32 = 32.0;

/// The icon tile at the head of a [`modal`]: the accent tint for an ordinary dialog,
/// the tone's tint for a question about something that cannot be undone.
pub fn modal_icon(icon: Icon, tone: Option<Tone>, metrics: Metrics) -> Div {
    let (fill, ink) = match tone {
        Some(tone) => (theme::swatch(tone.tint()), tone.text()),
        None => (
            theme::swatch(palette::ACCENT_TINT),
            theme::swatch(palette::ACCENT_ON_TINT),
        ),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.scale(MODAL_ICON_TILE))
        .rounded(metrics.radius_medium())
        .bg(fill)
        .child(icons::icon(icon, metrics.icon_size(), ink))
}

/// A centred dialog over the shared window scrim.
///
/// The dialog is the overlay layer at the highest elevation, with the largest panel
/// radius; the body scrolls between a fixed header and footer. The scrim takes every
/// press so nothing behind it can be used, but a press on it does not close the
/// dialog: what was typed is kept until the user closes it on purpose. With motion
/// allowed the dialog settles into place at full opacity.
pub fn modal(
    viewport: gpui::Size<Pixels>,
    id: &'static str,
    width: f32,
    content: ModalContent,
    metrics: Metrics,
) -> Div {
    modal_with(
        viewport,
        id,
        width,
        content,
        ModalBehaviour::default(),
        metrics,
    )
}

/// [`modal`] with its own scroll handle or its own answer to a press outside.
pub fn modal_with(
    viewport: gpui::Size<Pixels>,
    id: &'static str,
    width: f32,
    content: ModalContent,
    behaviour: ModalBehaviour,
    metrics: Metrics,
) -> Div {
    let ModalBehaviour {
        top,
        scroll,
        dismiss,
        entrance,
    } = behaviour;
    let margin = metrics.space(spacing::LOOSE).min(px(spacing::BASE));
    let dialog = ModalPanel {
        id,
        width: metrics.scale(width).min(viewport.width - margin * 2.0),
        max_height: (viewport.height - margin - top.unwrap_or(margin)).into(),
        content,
        scroll,
        // A pinned search field is interactive on the first frame. Keep its
        // hit target still while text arrives and the results change height.
        entrance: entrance.or_else(|| top.is_none().then_some(Enter::Settle)),
    };
    let backdrop = div()
        .id(SharedString::from(format!("{id}.backdrop")))
        .debug_selector(move || format!("{id}.backdrop"))
        .absolute()
        .inset_0()
        .occlude();
    let backdrop = match dismiss {
        Some(dismiss) => backdrop.on_any_mouse_down(move |event, window, cx| {
            cx.stop_propagation();
            dismiss(event, window, cx);
        }),
        None => backdrop.on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation();
        }),
    };
    div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(viewport.width)
        .h(viewport.height)
        .when_some(top, |layer, top| layer.items_start().pt(top))
        .child(backdrop)
        .child(dialog)
}

/// An inline form can use the same fixed header, footer and scroll area as
/// a modal, while leaving the rest of its workspace accessible.
pub fn inline_dialog(
    id: &'static str,
    width: Pixels,
    content: ModalContent,
    scroll: gpui::ScrollHandle,
) -> impl IntoElement {
    ModalPanel {
        id,
        width,
        max_height: gpui::relative(1.0).into(),
        content,
        scroll: Some(scroll),
        entrance: Some(Enter::Rise),
    }
}

/// Keep a handle for the lifetime of this dialog, even when the caller does
/// not need to programmatically scroll the body. A bar only paints when the
/// content overflows. The next opening starts at the top.
#[derive(gpui::IntoElement)]
struct ModalPanel {
    id: &'static str,
    width: Pixels,
    max_height: gpui::Length,
    content: ModalContent,
    scroll: Option<gpui::ScrollHandle>,
    entrance: Option<Enter>,
}

impl gpui::RenderOnce for ModalPanel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self.id;
        let ModalContent {
            header,
            subtitle,
            body,
            footer,
        } = self.content;
        let scroll = self.scroll.unwrap_or_else(|| {
            window
                .use_keyed_state(SharedString::from(format!("{id}.scroll")), cx, |_, _| {
                    gpui::ScrollHandle::new()
                })
                .read(cx)
                .clone()
        });
        let dialog = dialog_surface()
            .id(id)
            .debug_selector(move || id.to_owned())
            .w(self.width)
            .max_w_full()
            .max_h(self.max_height)
            .child(header.flex_none())
            .child(
                div()
                    .id(SharedString::from(format!("{id}.body")))
                    .debug_selector(move || format!("{id}.body"))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(subtitle)
                    .child(body),
            )
            .children(footer.map(|footer| {
                footer
                    .flex_none()
                    .rounded_b(theme::metrics().radius_xlarge() - px(HAIRLINE_WIDTH))
            }))
            .child(crate::app::scrollbar::bar(
                SharedString::from(format!("{id}.scrollbar")),
                scroll,
            ));
        match self.entrance {
            Some(entrance) => {
                theme::enter(dialog, SharedString::from(format!("{id}.enter")), entrance)
            }
            None => dialog.into_any_element(),
        }
    }
}

// ---------------------------------------------------------------------------
// Component library v2 (ADR-2): search, rows, sidebar, toolbar, banner, progress,
// skeleton
// ---------------------------------------------------------------------------

/// The one search box a page has: a magnifier, the caller's text field, an optional
/// clear button and an optional shortcut hint (ADR-2).
///
/// The field is the caller's own [`crate::app::text_field::TextField`]; the clear
/// button is the caller's too, so it can carry its id and its click. The frame is the
/// [`field_surface`] a [`crate::app::text_field::TextField`] with a leading icon draws
/// for itself, so the two kinds of search box cannot be told apart.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn search_field(
    field: AnyElement,
    clear: Option<AnyElement>,
    shortcut: Option<SharedString>,
    state: ControlState,
    metrics: Metrics,
) -> Div {
    field_surface(
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .h(metrics.control_height())
            .gap(metrics.space(spacing::NARROW))
            .pl(field_inset(
                state,
                metrics.space(spacing::TIGHT + spacing::HALF),
            ))
            .pr(field_inset(state, metrics.space(spacing::NARROW))),
        state,
        metrics,
    )
    .child(icons::icon(
        Icon::Search,
        metrics.small_icon_size(),
        theme::swatch(palette::TEXT_MUTED),
    ))
    .child(
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .child(field),
    )
    .children(clear)
    .children(shortcut.map(|shortcut| kbd(shortcut, metrics)))
}

/// Which part of a [`select_trigger`] gives way first when its row is short of room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriggerShrink {
    /// The value and its detail give way together, each in proportion to its width.
    #[default]
    Together,
    /// Keep the primary label readable when space for the secondary text runs out.
    DetailFirst,
}

/// How a [`select_trigger`] is drawn beyond its value and state.
///
/// The default is the plain trigger: not quiet, both parts giving way together, no
/// part names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TriggerShape {
    /// Flat until pointed at or open.
    pub quiet: bool,
    /// Which part gives way first when the row is short.
    pub shrink: TriggerShrink,
    /// Names the value and the detail `<parts>.label` and `<parts>.detail`, for the
    /// tests that read whether either was cut.
    pub parts: Option<&'static str>,
}

/// The face of a drop-down: the chosen value, an optional quieter detail after it
/// (a provider's model, a group's path) and a chevron at the end that turns up while
/// the list is open (ADR-2).
///
/// It is a field's surface one compact control high, so a row of filters or a panel
/// header keeps one line however many values the list holds. An unavailable trigger
/// is drawn in the disabled face and takes no pointer; the caller names it, opens the
/// list on a press and draws the list (see the view's picker).
///
/// Its [`TriggerShape`] says the rest. A `quiet` trigger lies flat like a ghost button - no fill and no edge - until the pointer is on it
/// or its list is open, for a value that sits inside a card of its own (the composer's
/// model). The value and the detail give way together unless the shape asks the detail
/// to give way first ([`TriggerShrink::DetailFirst`]).
pub fn select_trigger(
    label: impl Into<SharedString>,
    sublabel: Option<SharedString>,
    open: bool,
    enabled: bool,
    shape: TriggerShape,
    metrics: Metrics,
) -> Div {
    let TriggerShape {
        quiet,
        shrink,
        parts,
    } = shape;
    let state = if !enabled {
        ControlState::Disabled
    } else if open {
        ControlState::Focused
    } else {
        ControlState::Resting
    };
    let face = if quiet && state == ControlState::Resting {
        button_face(Variant::Ghost, ControlState::Resting)
    } else if quiet && state == ControlState::Disabled {
        ControlFace::new(None, None, palette::DISABLED_TEXT)
    } else {
        field_face(state)
    };
    let hover_fill = theme::swatch(palette::SURFACE_HOVER);
    let hover_border = theme::swatch(palette::BORDER_STRONG);
    let muted = theme::swatch(if enabled {
        palette::TEXT_MUTED
    } else {
        palette::DISABLED_TEXT
    });
    let gap = metrics.space(spacing::NARROW);
    let primary = shrink == TriggerShrink::DetailFirst;
    let label = div().flex_shrink().min_w_0().truncate().child(label.into());
    painted(
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_w_0()
            .max_w_full()
            .h(metrics.compact_control_height())
            .gap(gap)
            .pl(metrics.space(spacing::TIGHT))
            .pr(metrics.space(spacing::NARROW))
            .rounded(metrics.radius_medium())
            .text_size(metrics.label_size()),
        face,
    )
    .when(enabled, |trigger| {
        trigger.cursor_pointer().when(!open, |trigger| {
            trigger.hover(move |style| {
                let style = style.border_color(hover_border);
                if quiet { style.bg(hover_fill) } else { style }
            })
        })
    })
    .child(label.when_some(parts, |label, parts| {
        label.debug_selector(move || format!("{parts}.label"))
    }))
    .children(sublabel.map(|sublabel| {
        let detail = div()
            .flex_shrink()
            .min_w_0()
            .truncate()
            .text_size(metrics.caption_size())
            .text_color(muted)
            .when_some(parts, |detail, parts| {
                detail.debug_selector(move || format!("{parts}.detail"))
            })
            .child(sublabel);
        if primary {
            div()
                .flex()
                .flex_grow()
                .flex_shrink()
                .flex_basis(px(0.0))
                .min_w_0()
                .child(detail)
        } else {
            detail
        }
    }))
    .child(icons::icon(
        if open {
            Icon::ChevronUp
        } else {
            Icon::ChevronDown
        },
        metrics.small_icon_size(),
        muted,
    ))
}

/// The face of a [`list_row`] in one state.
///
/// A list row is flat: it lies on the page with no fill and no edge, and only the
/// pointer, the selection and the keyboard give it a surface. The chosen row also
/// carries the accent bar, so "chosen" is not told by a shade alone.
#[must_use]
pub fn list_row_face(state: ControlState) -> ControlFace {
    let resting = ControlFace::new(None, None, palette::TEXT_PRIMARY);
    match state {
        ControlState::Resting => resting,
        ControlState::Hovered => resting.with_fill(palette::SURFACE_HOVER),
        ControlState::Pressed => resting.with_fill(palette::SURFACE_PRESSED).pressed(),
        ControlState::Selected => resting
            .with_fill(palette::SURFACE_SELECTED)
            .with_mark(palette::ACCENT),
        ControlState::Focused => resting.ringed(palette::FOCUS_RING),
        ControlState::Invalid => resting.ringed(palette::DANGER),
        ControlState::Disabled => ControlFace::new(
            Some(palette::DISABLED_SURFACE),
            None,
            palette::DISABLED_TEXT,
        ),
        ControlState::Loading => resting.busy(),
    }
}

/// The hover group a [`list_row`]'s revealed actions follow.
pub const ROW_GROUP: &str = "list-row";

/// The frame of a [`list_row`] alone, for a row that lays out its own content.
pub fn list_row_frame(state: ControlState, metrics: Metrics) -> Div {
    row_frame(
        state,
        false,
        metrics,
        metrics.list_row_min_height(),
        metrics.space(spacing::NARROW),
        metrics.space(spacing::SNUG),
        metrics.space(spacing::TIGHT + spacing::HALF),
    )
}

/// The frame of a dense row: a [`list_row_frame`] one compact control high (28), for
/// the long lists of a tool - a file listing, a transfer queue (ADR-7).
///
/// `marked` is the batch's own mark: the row is one of the entries a batch action will
/// cover, so it keeps the accent tint under the pointer as well. The keyboard's row is
/// `ControlState::Selected`, the selected fill with the accent bar, as in every list.
pub fn compact_row_frame(state: ControlState, marked: bool, metrics: Metrics) -> Div {
    row_frame(
        state,
        marked,
        metrics,
        metrics.compact_control_height(),
        px(0.0),
        metrics.space(spacing::TIGHT),
        metrics.space(spacing::NARROW),
    )
}

/// The one frame both list rows are drawn in.
fn row_frame(
    state: ControlState,
    marked: bool,
    metrics: Metrics,
    min_height: Pixels,
    padding_y: Pixels,
    gap: Pixels,
    mark_inset: Pixels,
) -> Div {
    let face = list_row_face(state);
    let base = painted(
        div()
            .group(ROW_GROUP)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(gap)
            .w_full()
            .min_w_0()
            .min_h(min_height)
            .px(metrics.space(spacing::SNUG))
            .py(padding_y)
            .rounded(metrics.radius_medium()),
        face,
    );
    let base = match state {
        ControlState::Resting if marked => base.bg(theme::swatch(palette::ACCENT_TINT)),
        ControlState::Resting => base.hover(hover_style(list_row_face(ControlState::Hovered))),
        _ => base,
    };
    match face.mark_token() {
        Some(token) => base.child(chosen_mark(token, mark_inset)),
        None => base,
    }
}

/// The frame of a question or a short form drawn in the flow of the column it is
/// about (ADR-7): the raised fill and the strong hairline of a floating layer, without
/// lifting off the page, so it reads as "answer this here" rather than as a dialog.
///
/// The caller adds the [`form_heading`], the labelled fields and the buttons as its
/// children, in reading order. A dangerous question keeps a danger edge, so it is not
/// told by the colour of its icon alone.
pub fn inline_form(tone: Tone, metrics: Metrics) -> Div {
    let edge = match tone {
        Tone::Danger | Tone::Warning => theme::faded(tone.text(), 0.45),
        _ => theme::swatch(palette::BORDER_STRONG),
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
        .p(metrics.space(spacing::SNUG))
        .rounded(metrics.radius_large())
        .bg(theme::swatch(palette::RAISED))
        .border_1()
        .border_color(edge)
        .elevation(Elevation::Raised)
        .text_size(metrics.label_size())
}

/// The heading of an [`inline_form`]: the action's icon on its tone's tint and the
/// plain words of the question.
pub fn form_heading(
    tone: Tone,
    icon: Icon,
    title: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .min_w_0()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics.hit_target())
                .rounded(metrics.radius_medium())
                .bg(tone.chip_background())
                .child(icons::icon(icon, metrics.small_icon_size(), tone.text())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.body_size())
                .font_weight(metrics.medium_weight())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(title.into()),
        )
}

/// The label above one field of a form: caption size, medium weight, secondary ink.
pub fn form_label(label: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .text_size(metrics.caption_size())
        .font_weight(metrics.medium_weight())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .child(label.into())
}

/// The narrowest a field of a [`form_row`] is drawn before the row puts its fields
/// under each other, in logical pixels before zoom.
pub const FORM_FIELD_MIN_WIDTH: f32 = 200.0;

/// The narrowest a short field - a port, a count - is drawn beside a wide one.
pub const FORM_SHORT_FIELD_MIN_WIDTH: f32 = 96.0;

/// One row of a dialog's form grid. Fields wrap when their minimum widths
/// exceed the available space.
///
/// The fields are [`form_field`]s, which carry their share of the row and their floor.
pub fn form_row(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::SNUG))
}

/// One labelled field of a form: the [`form_label`] above the control, as one cell of a
/// [`form_row`]. `share` is its part of the row's width (0.5 for a half, 1.0 alone) and
/// `min_width` the least it is drawn at before the row wraps
/// ([`FORM_FIELD_MIN_WIDTH`] or [`FORM_SHORT_FIELD_MIN_WIDTH`]).
pub fn form_field(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    share: f32,
    min_width: f32,
    metrics: Metrics,
) -> Div {
    form_cell(share, min_width, metrics)
        .child(form_label(label, metrics))
        .child(control)
}

/// The bare cell of a [`form_row`]: a column with the row's share and floor, for a
/// field whose label the caller draws itself.
pub fn form_cell(share: f32, min_width: f32, metrics: Metrics) -> Div {
    // The cell starts from nothing and grows by its share: the row breaks a line only
    // when the floors themselves do not fit, and the room above the floors is shared
    // out in proportion (three to one for an address and its port).
    let mut cell = div()
        .flex()
        .flex_col()
        .flex_basis(px(0.0))
        .min_w(metrics.scale(min_width))
        .max_w_full()
        .gap(metrics.space(spacing::NARROW));
    cell.style().flex_grow = Some(share.max(f32::EPSILON));
    cell
}

/// The heading of one group of a dialog's form ("Sign in with"): body size, the
/// semibold weight and the primary ink.
pub fn form_section(title: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .text_size(metrics.label_size())
        .font_weight(metrics.title_weight())
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(title.into())
}

/// The quiet sentence under a field or a choice: what it does, what it inherits.
pub fn form_hint(text: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(text.into())
}

/// One titled group of a dialog's form - "Basics", "Sign in with", "X11" - (ADR-7):
/// a hairline card with an icon and a heading at its top and the group's fields under
/// it. No fill of its own, so the fields inside keep their contrast on both themes;
/// the edge alone tells where one group ends and the next begins.
pub fn form_group(icon: Icon, title: impl Into<SharedString>, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(metrics.space(spacing::SNUG))
        .w_full()
        .min_w_0()
        .px(metrics.space(spacing::BASE))
        .py(metrics.space(spacing::SNUG))
        .rounded(metrics.radius_large())
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .min_w_0()
                .child(icons::icon(
                    icon,
                    metrics.small_icon_size(),
                    theme::swatch(palette::TEXT_SECONDARY),
                ))
                .child(form_section(title, metrics).flex_1().min_w_0()),
        )
}

/// The hairline between two groups of a dialog's form.
pub fn form_rule() -> Div {
    div()
        .flex_none()
        .h(px(HAIRLINE_WIDTH))
        .bg(theme::swatch(palette::BORDER))
}

/// The head of a folded part of a form - "Advanced" - (ADR-7): a chevron that says
/// whether it is open, the part's name and a line of what is inside. Flat until
/// pointed at, like a ghost button, so a folded part does not read as a second card.
/// The caller adds its id, its click and any "in use" chip.
pub fn disclosure(
    open: bool,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    let hover = theme::swatch(palette::SURFACE_HOVER);
    div()
        .flex()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .min_h(metrics.control_height())
        .px(metrics.space(spacing::TIGHT))
        .rounded(metrics.radius_medium())
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icons::icon(
            if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            metrics.small_icon_size(),
            theme::swatch(palette::TEXT_SECONDARY),
        ))
        .child(
            div()
                .flex_none()
                .text_size(metrics.label_size())
                .font_weight(metrics.medium_weight())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(title.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(line_text(hint)),
        )
}

/// The narrowest the quiet note at the left of a [`modal_footer_noted`] is drawn
/// before the actions move to a line of their own.
pub const FOOTER_NOTE_MIN_WIDTH: f32 = 160.0;

/// A [`modal_footer`] with a quiet note at its left ("nothing that already ran is
/// undone") and the actions at its right (ADR-7).
///
/// The note takes the room the actions leave and wraps inside it; when even its floor
/// does not fit beside them, the actions take a line of their own and stay on the
/// right, so the primary action is always the last thing at the right edge.
pub fn modal_footer_noted(note: Div, actions: Div, metrics: Metrics) -> Div {
    modal_footer(metrics)
        .justify_between()
        .child(
            note.flex_1()
                .min_w(metrics.scale(FOOTER_NOTE_MIN_WIDTH))
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED)),
        )
        .child(
            actions
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .ml_auto()
                .min_w_0()
                .max_w_full()
                .gap(metrics.space(spacing::TIGHT)),
        )
}

/// One entry of a page's own navigation column - the settings categories and their
/// pages (ADR-7): a [`sidebar_item`]'s size, corner and chosen state, with the
/// keyboard's entry ringed.
///
/// `icon` is the category's icon; a page under a category has none and is indented to
/// the category's words instead, so the two levels read as one outline.
pub fn nav_item(
    icon: Option<Icon>,
    label: impl Into<SharedString>,
    selected: bool,
    ringed: bool,
    metrics: Metrics,
) -> Div {
    let ink = theme::swatch(if selected {
        palette::TEXT_PRIMARY
    } else {
        palette::TEXT_SECONDARY
    });
    let indented = icon.is_none();
    navigation_entry(div(), selected, metrics)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .min_h(if indented {
            metrics.compact_control_height()
        } else {
            metrics.control_height()
        })
        .px(metrics.space(spacing::TIGHT))
        .rounded(metrics.radius_medium())
        // The edge is always there, clear until it rings, so the ring never moves the
        // words by a pixel.
        .border_1()
        .border_color(if ringed {
            theme::swatch(palette::FOCUS_RING)
        } else {
            theme::clear()
        })
        .when(selected, |item| item.font_weight(metrics.medium_weight()))
        .text_size(metrics.label_size())
        .map(|item| match icon {
            Some(icon) => item.child(icons::icon(icon, metrics.icon_size(), ink)),
            // A page sits under its category's words: the icon's width and its gap.
            None => item.child(div().flex_none().w(metrics.icon_size())),
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_normal()
                .child(label.into()),
        )
}

/// The width of a hairline: a divider, a frame's edge.
pub const HAIRLINE_WIDTH: f32 = 1.0;

/// A hairline from the top of a row of columns to its bottom, between two of them.
pub fn column_divider() -> Div {
    div()
        .flex_none()
        .w(px(HAIRLINE_WIDTH))
        .h_full()
        .bg(theme::swatch(palette::BORDER))
}

/// One segment of a breadcrumb path (ADR-7): quiet words that light under the pointer,
/// the current place in the primary ink and the medium weight. The caller adds the
/// words, its id, its tooltip and its click.
pub fn crumb(current: bool, metrics: Metrics) -> Div {
    let hover = theme::swatch(palette::SURFACE_HOVER);
    let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_w_0()
        .px(metrics.space(spacing::NARROW))
        .py(metrics.space(spacing::HALF))
        .rounded(metrics.radius_small())
        .text_size(metrics.label_size())
        .text_color(theme::swatch(if current {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_SECONDARY
        }))
        .when(current, |crumb| crumb.font_weight(metrics.medium_weight()))
        .cursor_pointer()
        .hover(move |style| style.bg(hover).text_color(hover_ink))
}

/// The mark between two [`crumb`]s.
pub fn crumb_separator(metrics: Metrics) -> gpui::Svg {
    icons::icon(
        Icon::ChevronRight,
        metrics.caption_size(),
        theme::swatch(palette::TEXT_MUTED),
    )
}

/// What one [`list_row`] shows, left to right.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub struct ListRow {
    /// An avatar or an icon tile ([`leading_icon`]).
    pub leading: Option<AnyElement>,
    /// The first line: the object's name.
    pub title: SharedString,
    /// The second line: an address, a path or a short status. It is words rather than
    /// an element so it ends in an ellipsis where the row is too narrow.
    pub subtitle: Option<SharedString>,
    /// Whether the second line is an endpoint, set in the terminal's monospace face.
    pub monospace_subtitle: bool,
    /// Quiet information at the right end: a tag, a time, a status dot.
    pub meta: Option<AnyElement>,
    /// The row's own commands.
    pub actions: Option<AnyElement>,
    /// The name the commands are revealed under, as [`RevealedActions`]; `None` keeps
    /// them in view.
    pub reveal_actions: Option<SharedString>,
}

/// A row of a list of saved things: a leading avatar or icon, two lines of words, quiet
/// metadata on the right and the row's commands after it (ADR-2).
///
/// The words give way before anything else: the title and the second line end in an
/// ellipsis, never in a cut letter, and the metadata and the commands keep their size.
/// With `reveal_actions` the commands follow the rule of [`RevealedActions`], so a long
/// list stays quiet.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn list_row(row: ListRow, state: ControlState, metrics: Metrics) -> Div {
    let ListRow {
        leading,
        title,
        subtitle,
        monospace_subtitle,
        meta,
        actions,
        reveal_actions,
    } = row;
    let attention = Attention {
        selected: state == ControlState::Selected,
        cursor: state == ControlState::Focused,
        menu_open: false,
    };
    let text = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(metrics.space(spacing::HALF))
        // Each line is the one item of a row of its own: a line that ends in an
        // ellipsis is shaped at the width a row gives it, where a column's item was
        // shaped at a narrower pass and drew only the ellipsis.
        .child(
            div().flex().min_w_0().child(
                div()
                    .debug_selector(|| "list.row.title".to_owned())
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.body_size())
                    .font_weight(metrics.medium_weight())
                    .child(line_text(title)),
            ),
        )
        .children(subtitle.map(|subtitle| {
            div().flex().min_w_0().child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(monospace_subtitle, |line| {
                        line.font_family(crate::app::terminal::monospace_family())
                    })
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(line_text(subtitle)),
            )
        }));
    list_row_frame(state, metrics)
        .children(leading)
        .child(text)
        .children(meta.map(|meta| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(meta)
        }))
        .children(actions.map(|actions| {
            let actions = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.space(spacing::HALF))
                .child(actions);
            match reveal_actions {
                Some(name) => {
                    RevealedActions::new(name, ROW_GROUP, attention, actions).into_any_element()
                }
                None => actions.into_any_element(),
            }
        }))
}

/// Why a row's secondary commands are in view although the pointer is elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attention {
    /// The row is chosen, or one of the rows a batch covers.
    pub selected: bool,
    /// The keyboard's cursor is on the row.
    pub cursor: bool,
    /// A menu opened from the row is still open.
    pub menu_open: bool,
}

#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
impl Attention {
    /// Whether any of the reasons holds.
    #[must_use]
    pub fn holds(self) -> bool {
        self.selected || self.cursor || self.menu_open
    }
}

/// A row's secondary commands, quiet until the row matters (R1, ADR-2).
///
/// This is the one rule for hiding a command: it shows under the pointer, for any
/// [`Attention`] the row has, and while the keyboard is on one of the commands. Hidden
/// commands are transparent rather than absent: they keep their width, so nothing moves
/// when they appear, and their tab stops, so Tab reaches and thereby shows them (an
/// `invisible` element registers no tab stop). Whatever is hidden here must also be in
/// the row's context menu or its "⋯".
///
/// `name` must be unique among the rows on screen, and `group` is the hover group of the
/// row, [`ROW_GROUP`] for the shared frames. The drawn state can be read in a test as
/// `<name>.shown` or `<name>.hidden`.
#[derive(IntoElement)]
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub struct RevealedActions {
    name: SharedString,
    group: SharedString,
    attention: Attention,
    actions: Div,
}

#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
impl RevealedActions {
    /// Puts `actions` under the rule.
    pub fn new(
        name: impl Into<SharedString>,
        group: impl Into<SharedString>,
        attention: Attention,
        actions: Div,
    ) -> Self {
        Self {
            name: name.into(),
            group: group.into(),
            attention,
            actions,
        }
    }
}

impl gpui::RenderOnce for RevealedActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            name,
            group,
            attention,
            actions,
        } = self;
        let within = window
            .use_keyed_state(ElementId::from(name.clone()), cx, |_window, cx| {
                cx.focus_handle()
            })
            .read(cx)
            .clone();
        let shown = attention.holds() || within.contains_focused(window, cx);
        div()
            .flex_none()
            .debug_selector(move || format!("{name}.{}", if shown { "shown" } else { "hidden" }))
            // The handle only names this place in the focus tree. `track_focus` would
            // also take the keyboard from the list whenever a command is pressed.
            .on_children_prepainted(move |_bounds, window, cx| {
                window.set_focus_handle(&within, cx);
            })
            .when(!shown, |slot| {
                slot.opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
            })
            .child(actions)
    }
}

/// A square tile holding an icon in a tone's tint, at the head of a [`list_row`].
pub fn leading_icon(icon: Icon, tone: Tone, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.control_height())
        .rounded(metrics.radius_medium())
        .bg(tone.chip_background())
        .child(icons::icon(icon, metrics.icon_size(), tone.text()))
}

/// One entry of a sidebar: an icon, a label, an optional count, and the chosen state
/// (ADR-2).
///
/// The chosen entry takes the selected fill, the accent bar and the primary ink; the
/// others are secondary until pointed at. The count is quiet and right-aligned, and the label gives
/// way to it with an ellipsis.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn sidebar_item(
    icon: Icon,
    label: impl Into<SharedString>,
    count: Option<usize>,
    selected: bool,
    metrics: Metrics,
) -> Div {
    sidebar_item_in(icon, label, count, selected, None, metrics)
}

/// The ink of what trails a sidebar entry's label: its count or its status word.
///
/// On the chosen entry it is the primary ink. The secondary one would read worse there
/// than the accent pair it replaced in Tokyo Night and Catppuccin Latte.
fn sidebar_trailing_ink(selected: bool) -> Token {
    if selected {
        palette::TEXT_PRIMARY
    } else {
        palette::TEXT_MUTED
    }
}

/// A sidebar entry with a short trailing status word (such as "Locked") instead of a numeric count.
pub fn sidebar_item_status(
    icon: Icon,
    label: impl Into<SharedString>,
    status: impl Into<SharedString>,
    selected: bool,
    metrics: Metrics,
) -> Div {
    sidebar_item_in(icon, label, None, selected, None, metrics).child(
        div()
            .flex_none()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(sidebar_trailing_ink(selected)))
            .child(line_text(status)),
    )
}

/// A sidebar entry whose count gives way while the named group is pointed at.
///
/// A row with an action of its own (a group's "more") floats that action over the
/// count instead of reserving a column for it, so every count in the sidebar stays on
/// one edge whether or not its row has an action.
pub fn sidebar_item_in(
    icon: Icon,
    label: impl Into<SharedString>,
    count: Option<usize>,
    selected: bool,
    yields_to: Option<&'static str>,
    metrics: Metrics,
) -> Div {
    sidebar_item_with(icon, line_text(label), count, selected, yields_to, metrics)
}

/// [`sidebar_item_in`] with words the caller has shaped, such as a label whose search
/// matches are marked ([`highlighted_text`]).
pub fn sidebar_item_with(
    icon: Icon,
    words: StyledText,
    count: Option<usize>,
    selected: bool,
    yields_to: Option<&'static str>,
    metrics: Metrics,
) -> Div {
    let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
    let icon_ink = if selected {
        hover_ink
    } else {
        theme::swatch(palette::TEXT_MUTED)
    };
    navigation_entry(div(), selected, metrics)
        .group(ICON_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .h(metrics.control_height())
        .px(metrics.space(spacing::TIGHT))
        .rounded(metrics.radius_medium())
        .text_size(metrics.label_size())
        .when(selected, |item| item.font_weight(metrics.medium_weight()))
        .child(
            icons::icon(icon, metrics.icon_size(), icon_ink).when(!selected, |icon| {
                icon.group_hover(ICON_GROUP, move |style| style.text_color(hover_ink))
            }),
        )
        .child(div().flex_1().min_w_0().truncate().child(words))
        .children(count.map(|count| {
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(sidebar_trailing_ink(selected)))
                .when_some(yields_to, |count, group| {
                    count.group_hover(group, |style| style.invisible())
                })
                .child(SharedString::from(count.to_string()))
        }))
}

/// A sidebar entry folded to its icon, for the collapsed sidebar: a square target with
/// the chosen fill when it is the current one. Its label is the caller's tooltip.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn sidebar_icon_item(icon: Icon, selected: bool, metrics: Metrics) -> Div {
    let ink = theme::swatch(if selected {
        palette::TEXT_PRIMARY
    } else {
        palette::TEXT_SECONDARY
    });
    navigation_entry(div(), selected, metrics)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.control_height())
        .rounded(metrics.radius_medium())
        .child(icons::icon(icon, metrics.icon_size(), ink))
}

/// The width of the left global activity rail in non-terminal workspaces, before zoom.
pub const ACTIVITY_RAIL_WIDTH: f32 = 48.0;

/// The edge of one icon target inside the left global activity rail, before zoom.
pub const RAIL_ITEM_SIZE: f32 = 34.0;

/// The width of the subtle rule separating primary workspaces from utility entries in the rail.
pub const RAIL_DIVIDER_WIDTH: f32 = 20.0;

/// One icon target inside the left global activity rail (R1).
///
/// Selected entries receive the selected fill and the primary ink; resting entries sit
/// quietly on the chrome surface and brighten under the pointer. The fill alone also says
/// "switched on" (a locked vault); the current page adds the bar of its slot. The caller attaches id, selector,
/// tooltip, badges, and click handler, then wraps it in [`activity_rail_slot`].
pub fn activity_rail_button(icon: Icon, selected: bool, metrics: Metrics) -> Div {
    let size = metrics.scale(RAIL_ITEM_SIZE).max(metrics.hit_target());
    let hover_fill = theme::swatch(palette::SURFACE_HOVER);
    let hover_ink = theme::swatch(palette::TEXT_PRIMARY);
    let ink = if selected {
        hover_ink
    } else {
        theme::swatch(palette::TEXT_SECONDARY)
    };
    div()
        .group(ICON_GROUP)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(metrics.radius_medium())
        .cursor_pointer()
        .text_color(ink)
        .when(selected, |item| {
            item.bg(theme::swatch(palette::SURFACE_SELECTED))
        })
        .when(!selected, |item| {
            item.hover(move |style| style.bg(hover_fill).text_color(hover_ink))
        })
        .child(
            icons::icon(icon, metrics.icon_size(), ink).when(!selected, |svg| {
                svg.group_hover(ICON_GROUP, move |style| style.text_color(hover_ink))
            }),
        )
}

/// Full-width slot in the left activity rail that centres one [`activity_rail_button`] and
/// marks its tile with the accent bar of every chosen entry when `active` is true (R1).
pub fn activity_rail_slot(active: bool, button: impl IntoElement, metrics: Metrics) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w_full()
        .child(
            div()
                .relative()
                .flex_none()
                .child(button)
                .when(active, |tile| {
                    tile.child(chosen_mark(palette::ACCENT, metrics.space(spacing::TIGHT)))
                }),
        )
}

/// The bar of controls at the head of a page or a column (ADR-2): one line, items
/// centred, a hairline under it. The caller adds the title, the search field and the
/// commands; a child with `flex_1` takes the room between them.
pub fn toolbar(metrics: Metrics) -> Div {
    toolbar_row(metrics)
        .border_b_1()
        .border_color(theme::swatch(palette::BORDER))
}

/// A [`toolbar`] without its hairline, for a page that draws the line across its full
/// width and keeps the controls in a narrower column above it.
pub fn toolbar_row(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .min_h(metrics.toolbar_min_height())
        .px(metrics.space(spacing::SNUG))
        .py(metrics.space(spacing::NARROW))
}

/// The bar a state is stated in above the content it is about, without covering it
/// (ADR-2, ADR-6): a tone icon, one sentence, and the caller's commands after it.
///
/// It is one line high at rest; the sentence ends in an ellipsis rather than pushing the
/// commands off the bar, and the caller keeps the whole sentence in a tooltip or in a
/// detail it unfolds under the bar. The tone's tint is the fill and a hairline closes it
/// off from what is under it.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn inline_banner(
    tone: Tone,
    icon: Icon,
    message: impl Into<SharedString>,
    metrics: Metrics,
) -> Div {
    inline_banner_frame(tone, icon, metrics).child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(line_text(message)),
    )
}

/// The [`inline_banner`] without its sentence: the tint, the hairline and the tone's
/// icon, for a caller that draws its own sentence - one with a tooltip and a selector
/// of its own - and its commands after it.
pub fn inline_banner_frame(tone: Tone, icon: Icon, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .w_full()
        .min_w_0()
        .min_h(metrics.large_control_height())
        .pl(metrics.space(spacing::SNUG))
        .pr(metrics.space(spacing::NARROW))
        .py(metrics.space(spacing::HALF))
        .bg(tone.chip_background())
        .border_b_1()
        .border_color(theme::faded(tone.text(), 0.24))
        .text_size(metrics.label_size())
        .child(icons::icon(icon, metrics.small_icon_size(), tone.text()))
}

/// How far a piece of work has come, for a [`progress_bar`].
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// A known fraction, from 0 to 1.
    Determinate(f32),
    /// Work whose length is not known: a segment that travels the track.
    Indeterminate,
}

/// How long the travelling segment of an indeterminate [`progress_bar`] takes to cross.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub const PROGRESS_SWEEP: Duration = Duration::from_millis(1200);

/// A thin progress bar: the groove and the part that is done (ADR-2).
///
/// A determinate bar fills to its fraction. An indeterminate one sends a segment along
/// the groove while motion is allowed, and holds it still in the middle when motion is
/// reduced, so the bar still says "working" without moving. `id` keys the sweep.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn progress_bar(id: impl Into<ElementId>, progress: Progress, metrics: Metrics) -> AnyElement {
    let track = div()
        .relative()
        .flex_none()
        .w_full()
        .h(metrics.space(spacing::HAIRLINE))
        .rounded_full()
        .overflow_hidden()
        .bg(theme::swatch(palette::LOADING_TRACK));
    let fill = div()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .rounded_full()
        .bg(theme::swatch(palette::LOADING_FILL));
    match progress {
        Progress::Determinate(fraction) => track
            .debug_selector(|| "progress.determinate".to_owned())
            .child(
                fill.left(px(0.0))
                    .w(gpui::relative(fraction.clamp(0.0, 1.0))),
            )
            .into_any_element(),
        Progress::Indeterminate if theme::motion_allowed() => track
            .debug_selector(|| "progress.indeterminate".to_owned())
            .child(
                fill.w(gpui::relative(0.3)).with_animation(
                    id,
                    Animation::new(PROGRESS_SWEEP)
                        .repeat()
                        .with_easing(gpui::ease_in_out),
                    |fill, delta| fill.left(gpui::relative(delta * 1.3 - 0.3)),
                ),
            )
            .into_any_element(),
        Progress::Indeterminate => track
            .debug_selector(|| "progress.still".to_owned())
            .child(fill.left(gpui::relative(0.35)).w(gpui::relative(0.3)))
            .into_any_element(),
    }
}

/// The start page's progress line (R3): a 2 px determinate bar, fully rounded, filled in
/// the accent, whose fill grows from `from` to `to` over `duration` with the entrance
/// curve, so a bar that steps forward eases into its new value instead of jumping.
///
/// `id` keys the growth: a new `id` plays it again, the same one draws the bar at `to`.
/// With motion reduced, or `still`, the bar is drawn at `to` at once.
pub fn progress_line(
    id: impl Into<ElementId>,
    from: f32,
    to: f32,
    duration: Duration,
    still: bool,
    metrics: Metrics,
) -> AnyElement {
    let to = to.clamp(0.0, 1.0);
    let from = from.clamp(0.0, 1.0);
    let fill = div()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(px(0.0))
        .rounded_full()
        .bg(theme::swatch(palette::ACCENT));
    let fill = if still || !theme::motion_allowed() || (to - from).abs() < f32::EPSILON {
        fill.w(gpui::relative(to)).into_any_element()
    } else {
        fill.w(gpui::relative(from))
            .with_animation(
                id,
                Animation::new(duration).with_easing(theme::ease_out()),
                move |fill, delta| fill.w(gpui::relative(from + (to - from) * delta)),
            )
            .into_any_element()
    };
    div()
        .relative()
        .flex_none()
        .w_full()
        .h(metrics.space(spacing::HALF))
        .rounded_full()
        .overflow_hidden()
        .bg(theme::swatch(palette::LOADING_TRACK))
        .debug_selector(|| "progress.line".to_owned())
        .child(fill)
        .into_any_element()
}

/// The height of a [`skeleton_text`] line, in logical pixels before zoom.
const SKELETON_LINE_HEIGHT: f32 = 10.0;

/// A placeholder line of text while the words load: a rounded block at `fraction` of
/// the width it is given (ADR-2).
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn skeleton_text(fraction: f32, metrics: Metrics) -> Div {
    div()
        .flex_none()
        .w(gpui::relative(fraction.clamp(0.05, 1.0)))
        .h(metrics.scale(SKELETON_LINE_HEIGHT))
        .rounded(metrics.radius_small())
        .bg(theme::swatch(palette::SURFACE_SELECTED))
}

/// A placeholder [`list_row`] while a list loads: an avatar block and two lines.
///
/// While motion is allowed it breathes once per pulse; reduced motion draws it still.
/// `id` keys the breath.
#[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
pub fn skeleton_row(id: impl Into<ElementId>, metrics: Metrics) -> AnyElement {
    let row = list_row_frame(ControlState::Resting, metrics)
        .debug_selector(|| "skeleton.row".to_owned())
        .child(
            div()
                .flex_none()
                .size(metrics.control_height())
                .rounded(metrics.radius_medium())
                .bg(theme::swatch(palette::SURFACE_SELECTED)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::NARROW))
                .child(skeleton_text(0.4, metrics))
                .child(skeleton_text(0.7, metrics)),
        );
    if theme::motion_allowed() {
        row.with_animation(
            id,
            Animation::new(theme::Motion::PULSE * 2)
                .repeat()
                .with_easing(gpui::pulsating_between(0.55, 1.0)),
            |row, delta| row.opacity(delta),
        )
        .into_any_element()
    } else {
        row.into_any_element()
    }
}

/// A checkbox box in a pointer-sized target: the shared [`checkbox_box`], lit by the
/// pointer anywhere on its target, for the selection column of a list.
pub fn checkbox_target(checked: bool, metrics: Metrics) -> Div {
    div()
        .group(CHECK_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(metrics.hit_target())
        .cursor_pointer()
        .child(checkbox_box(checked, metrics))
}

/// The narrowest a [`labelled_switch`]'s state word becomes, so the switch does not
/// shift sideways when the word changes between "On" and "Off".
const SWITCH_WORD_MIN_WIDTH: f32 = 24.0;

/// A [`switch`] with its state word before it, for a setting that is on or off.
///
/// The word says the state in text as well, so it is not told by the knob's side and
/// colour alone. The caller gives the whole of it an id, a selector and the click; the
/// word carries `<selector>.state`.
pub fn labelled_switch(
    on: bool,
    word: impl Into<SharedString>,
    selector: &'static str,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .min_h(metrics.hit_target())
        .cursor_pointer()
        .child(
            div()
                .min_w(metrics.scale(SWITCH_WORD_MIN_WIDTH))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(if on {
                    palette::TEXT_PRIMARY
                } else {
                    palette::TEXT_SECONDARY
                }))
                .debug_selector(move || format!("{selector}.state"))
                .child(word.into()),
        )
        .child(switch(on, metrics))
}

// The redesign primitives live in their own module so the ones no surface uses yet
// do not each carry an allowance; the surfaces adopt them task by task.
#[allow(unused_imports)]
pub use redesign::*;

mod redesign {
    #![cfg_attr(not(test), allow(dead_code))]

    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::app::copy::Locale;
    use crate::app::markdown::MarkdownSelectionHandle;

    // ---------------------------------------------------------------------------
    // Redesign primitives (UI/UX redesign, ADR-2)
    //
    // The pieces below are drawn the way the rest of this file is: they own appearance,
    // and the caller owns state and events. The two that remember something between frames
    // (a submenu and a drop-down) keep it in a small plain state ([`SubmenuState`],
    // [`DropdownState`]) the owning view holds as a field, so the rules - when a submenu
    // opens, what a key does - are tested without a window and cannot drift between the
    // menus that use them.
    // ---------------------------------------------------------------------------

    /// The width of a [`callout`]'s tone bar, in logical pixels.
    pub const CALLOUT_BAR_WIDTH: f32 = 3.0;

    /// The icon a [`callout`] carries for its tone.
    #[must_use]
    pub fn tone_icon(tone: Tone) -> Icon {
        match tone {
            Tone::Danger => Icon::AlertCircle,
            Tone::Warning => Icon::AlertTriangle,
            Tone::Positive => Icon::Check,
            Tone::Neutral | Tone::Accent | Tone::Info | Tone::Planned => Icon::Info,
        }
    }

    /// The frame of a [`callout`]: a neutral card with the tone as a 3px bar at its leading
    /// edge and the tone's icon, and nothing else.
    ///
    /// It replaces the tint a [`banner`] floods its whole block with: the block stays a
    /// calm card and the tone is said by the bar, the icon and the words. The caller adds
    /// its text and, last, its actions, which then sit at the far end. The frame is named
    /// `selector`, its bar `<selector>.bar` and its icon `<selector>.icon`.
    pub fn callout_frame(tone: Tone, selector: &'static str, metrics: Metrics) -> Div {
        let inset = metrics.space(spacing::NARROW);
        div()
            .debug_selector(move || selector.to_owned())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT + spacing::HALF))
            .pl(inset + px(CALLOUT_BAR_WIDTH) + metrics.space(spacing::TIGHT + spacing::HALF))
            .pr(metrics.space(spacing::TIGHT + spacing::HALF))
            .py(metrics.space(spacing::TIGHT))
            .min_h(metrics.large_control_height())
            .rounded(metrics.radius_large())
            .bg(theme::swatch(palette::CARD))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .text_size(metrics.label_size())
            .child(
                div()
                    .debug_selector(move || format!("{selector}.bar"))
                    .absolute()
                    .left(inset)
                    .top(metrics.space(spacing::TIGHT))
                    .bottom(metrics.space(spacing::TIGHT))
                    .w(px(CALLOUT_BAR_WIDTH))
                    .rounded_full()
                    .bg(tone.text()),
            )
            .child(
                div()
                    .debug_selector(move || format!("{selector}.icon"))
                    .flex_none()
                    .child(icons::icon(
                        tone_icon(tone),
                        metrics.small_icon_size(),
                        tone.text(),
                    )),
            )
    }

    /// A notice in one tone: the [`callout_frame`] with a title and an optional body under
    /// it (ADR-2). The caller appends its actions, which sit at the far end of the row.
    ///
    /// The title is `<selector>.title` and the body `<selector>.body`. Without a body the
    /// callout is one line - the shape a disconnect notice takes.
    pub fn callout(
        tone: Tone,
        selector: &'static str,
        title: impl Into<SharedString>,
        body: Option<SharedString>,
        metrics: Metrics,
    ) -> Div {
        let has_body = body.is_some();
        callout_frame(tone, selector, metrics).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(metrics.space(spacing::HALF))
                .child(
                    div()
                        .debug_selector(move || format!("{selector}.title"))
                        .min_w_0()
                        .when(has_body, |title| title.whitespace_normal())
                        .when(!has_body, Styled::truncate)
                        .font_weight(metrics.medium_weight())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(title.into()),
                )
                .children(body.map(|body| {
                    div()
                        .debug_selector(move || format!("{selector}.body"))
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(body)
                })),
        )
    }

    /// How long the pointer rests on a row with a submenu before the submenu opens, and
    /// how long it may cross other rows on its way into an open submenu before that one
    /// closes.
    pub const SUBMENU_HOVER_DELAY: Duration = Duration::from_millis(150);

    /// What a pending submenu timer will do when it fires.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SubmenuIntent {
        Open(usize),
        Close,
    }

    /// What a key did inside an open submenu.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SubmenuKey {
        /// The keyboard row moved.
        Moved,
        /// Enter or Space on this submenu row: the caller runs it and closes the menus.
        Activate(usize),
        /// Left or Escape closed the submenu; the keyboard is back on its parent row.
        Back,
        /// The key is not the submenu's.
        Ignored,
    }

    /// The state of a menu's submenus: which one is open, where the keyboard is in it and
    /// what the pointer is about to do (ADR-2).
    ///
    /// The owning view keeps one per menu. A row that holds a submenu calls
    /// [`Self::hover_row`] when the pointer comes onto it and, when that returns a token,
    /// waits [`SUBMENU_HOVER_DELAY`] and calls [`Self::fire`] with it. Every other row calls
    /// [`Self::hover_row`] too, which schedules the open submenu to close after the same
    /// delay; the submenu's card calls [`Self::hover_submenu`] when the pointer reaches
    /// it, which cancels that. So a pointer that cuts across a row on its diagonal way into
    /// the submenu does not close it, and one that rests on another row does.
    #[derive(Debug, Default)]
    pub struct SubmenuState {
        open: Option<usize>,
        keyboard: bool,
        highlight: usize,
        pending: Option<(u64, SubmenuIntent)>,
        generation: u64,
        row_width: Rc<Cell<Pixels>>,
    }

    impl SubmenuState {
        /// No submenu open.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// The parent row whose submenu is open.
        #[must_use]
        pub fn open_row(&self) -> Option<usize> {
            self.open
        }

        /// Whether the submenu of parent row `row` is open.
        #[must_use]
        pub fn is_open(&self, row: usize) -> bool {
            self.open == Some(row)
        }

        /// The submenu row the keyboard is on, when the keyboard is in the submenu.
        #[must_use]
        pub fn highlight(&self) -> Option<usize> {
            (self.open.is_some() && self.keyboard).then_some(self.highlight)
        }

        /// Whether the keys go to the open submenu rather than to its parent.
        #[must_use]
        pub fn keyboard_inside(&self) -> bool {
            self.open.is_some() && self.keyboard
        }

        fn schedule(&mut self, intent: SubmenuIntent) -> u64 {
            self.generation = self.generation.wrapping_add(1);
            self.pending = Some((self.generation, intent));
            self.generation
        }

        /// The pointer came onto parent row `row`. Returns the token to [`Self::fire`]
        /// after [`SUBMENU_HOVER_DELAY`], when something is to happen then.
        pub fn hover_row(&mut self, row: usize, has_submenu: bool) -> Option<u64> {
            if self.open == Some(row) {
                self.pending = None;
                return None;
            }
            if has_submenu {
                return Some(self.schedule(SubmenuIntent::Open(row)));
            }
            if self.open.is_some() {
                return Some(self.schedule(SubmenuIntent::Close));
            }
            self.pending = None;
            None
        }

        /// The pointer reached the open submenu's card: whatever was about to happen
        /// because it crossed other rows on its way does not.
        pub fn hover_submenu(&mut self) {
            self.pending = None;
        }

        /// A delay scheduled by [`Self::hover_row`] ran out. Returns whether the menus
        /// changed; a token that was overtaken by a later move does nothing.
        pub fn fire(&mut self, token: u64) -> bool {
            match self.pending {
                Some((pending, intent)) if pending == token => {
                    self.pending = None;
                    match intent {
                        SubmenuIntent::Open(row) => {
                            self.open = Some(row);
                            self.keyboard = false;
                            self.highlight = 0;
                        }
                        SubmenuIntent::Close => self.close(),
                    }
                    true
                }
                _ => false,
            }
        }

        /// Opens the submenu of `row` at once: a press on the row, or Right on it. With
        /// `keyboard` the keys go into it and its first row is marked.
        pub fn open_now(&mut self, row: usize, keyboard: bool) {
            self.pending = None;
            self.open = Some(row);
            self.keyboard = keyboard;
            self.highlight = 0;
        }

        /// Closes the open submenu and drops anything pending.
        pub fn close(&mut self) {
            self.open = None;
            self.keyboard = false;
            self.highlight = 0;
            self.pending = None;
        }

        /// A key on the parent menu while its row `row` is the keyboard's: Right opens
        /// that row's submenu when it has one (`has_submenu`) and moves the keys into it.
        /// Returns whether the key was taken.
        pub fn parent_key(&mut self, key: &str, row: usize, has_submenu: bool) -> bool {
            if key == "right" && has_submenu {
                self.open_now(row, true);
                return true;
            }
            false
        }

        /// A key while the keyboard is in the open submenu of `count` rows.
        pub fn key(&mut self, key: &str, count: usize) -> SubmenuKey {
            self.key_where(key, count, |_| true)
        }

        /// Skip disabled entries without changing indices used by the calling menu.
        pub fn key_where(
            &mut self,
            key: &str,
            count: usize,
            enabled: impl Fn(usize) -> bool,
        ) -> SubmenuKey {
            if !self.keyboard_inside() {
                return SubmenuKey::Ignored;
            }
            let current = self.highlight;
            let target = match key {
                "down" => (current.saturating_add(1)..count).find(|&i| enabled(i)),
                "up" => (0..current.min(count)).rfind(|&i| enabled(i)),
                "home" => (0..count).find(|&i| enabled(i)),
                "end" => (0..count).rfind(|&i| enabled(i)),
                "enter" | "space" if current < count && enabled(current) => {
                    return SubmenuKey::Activate(current);
                }
                "left" | "escape" => {
                    self.close();
                    return SubmenuKey::Back;
                }
                _ => return SubmenuKey::Ignored,
            };
            if let Some(index) = target {
                self.highlight = index;
            }
            SubmenuKey::Moved
        }
    }

    /// The width of a [`menu_card`]'s inner padding and edge, which a submenu clears so it
    /// sits just outside its parent card.
    fn submenu_card_edge(metrics: Metrics) -> Pixels {
        metrics.space(spacing::HAIRLINE) + px(HAIRLINE_WIDTH)
    }

    /// One row of a [`menu_card`] that opens a submenu: [`menu_entry_selected`] with a
    /// chevron at its far end, drawn as hovered while its submenu is open (ADR-2).
    ///
    /// It is parent row `row` of `state`. `panel` is the submenu's card, drawn while the
    /// submenu is open: beside the row on the right, or on the left where the window has
    /// no room. `deferred_parent` says whether the parent menu is already drawn in a
    /// deferred layer; a nested deferral is not allowed, so the submenu then draws in the
    /// parent's layer, and otherwise it defers itself so it is drawn over the page.
    ///
    /// The caller gives the row its pointer: [`SubmenuState::hover_row`] on hover and
    /// [`SubmenuState::open_now`] on a press. The chevron is `<selector>.chevron`.
    #[allow(clippy::too_many_arguments)]
    pub fn menu_submenu_entry(
        label: impl Into<SharedString>,
        selector: &'static str,
        icon: Option<Icon>,
        enabled: bool,
        selected: bool,
        row: usize,
        state: &SubmenuState,
        panel: Option<AnyElement>,
        deferred_parent: bool,
        metrics: Metrics,
    ) -> gpui::Stateful<Div> {
        let open = state.is_open(row);
        let open_fill = theme::swatch_over(palette::SURFACE_HOVER, palette::RAISED);
        let ink = theme::swatch(if enabled {
            palette::TEXT_MUTED
        } else {
            palette::DISABLED_TEXT
        });
        let width = state.row_width.clone();
        let edge = submenu_card_edge(metrics);
        let entry = menu_entry_selected(label, selector, icon, enabled, false, selected, metrics)
            .relative()
            .when(open && !selected, |entry| entry.bg(open_fill))
            .child(
                div()
                    .debug_selector(move || format!("{selector}.chevron"))
                    .flex_none()
                    .child(icons::icon(
                        Icon::ChevronRight,
                        metrics.small_icon_size(),
                        ink,
                    )),
            )
            // The row's width, measured every frame, places the submenu one card edge past
            // the row's right end.
            .child(
                gpui::canvas(
                    move |bounds, _window, _cx| width.set(bounds.size.width),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let Some(panel) = panel.filter(|_| open) else {
            return entry;
        };
        // Anchored at the row's left edge less the card's edge, offset by the row and both
        // edges to the right. When that overflows the window the anchor switches sides and
        // the submenu ends at the parent card's left edge instead.
        let offset = point(
            state.row_width.get() + edge * 2.0,
            -metrics.space(spacing::HAIRLINE) - px(HAIRLINE_WIDTH),
        );
        let floating = gpui::anchored()
            .anchor(gpui::Corner::TopLeft)
            .offset(offset)
            .child(panel);
        let floating = if deferred_parent {
            floating.into_any_element()
        } else {
            gpui::deferred(floating).with_priority(4).into_any_element()
        };
        entry.child(
            div()
                .absolute()
                .top_0()
                .left(-edge)
                .size_0()
                .child(floating),
        )
    }

    /// The card a submenu is drawn in: a [`menu_card`] that takes the presses on it.
    /// The caller names it, gives it an id and calls [`SubmenuState::hover_submenu`] when
    /// the pointer is on it.
    pub fn submenu_card(selector: &'static str, metrics: Metrics) -> Div {
        menu_card(selector, metrics).occlude()
    }

    /// What a key did to a [`DropdownState`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum DropdownKey {
        /// The list opened.
        Opened,
        /// The marked option moved.
        Moved,
        /// This option was taken and the list closed.
        Picked(usize),
        /// The list closed without a choice.
        Closed,
        /// The key is not the drop-down's.
        Ignored,
    }

    /// The state of one drop-down: whether its list is open and which option the keyboard
    /// marks (ADR-2). The owning view keeps it as a field.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct DropdownState {
        open: bool,
        highlight: usize,
    }

    impl DropdownState {
        /// A closed drop-down.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Whether the list is open.
        #[must_use]
        pub fn is_open(&self) -> bool {
            self.open
        }

        /// The option the keyboard marks.
        #[must_use]
        pub fn highlight(&self) -> usize {
            self.highlight
        }

        /// Opens the list with the option in force (`chosen`) marked.
        pub fn open(&mut self, chosen: Option<usize>) {
            self.open = true;
            self.highlight = chosen.unwrap_or(0);
        }

        /// Closes the list.
        pub fn close(&mut self) {
            self.open = false;
        }

        /// Opens the list when it is closed and closes it when it is open.
        pub fn toggle(&mut self, chosen: Option<usize>) {
            if self.open {
                self.close();
            } else {
                self.open(chosen);
            }
        }

        /// A key on the drop-down over `count` options. Closed, Down, Enter or Space opens
        /// it; open, Up and Down move the mark, Enter or Space takes the marked option and
        /// Escape closes it. Tab closes it and goes on to the next stop.
        pub fn key(&mut self, key: &str, count: usize, chosen: Option<usize>) -> DropdownKey {
            if !self.open {
                return match key {
                    "down" | "enter" | "space" if count > 0 => {
                        self.open(chosen);
                        DropdownKey::Opened
                    }
                    _ => DropdownKey::Ignored,
                };
            }
            match key {
                "down" if count > 0 => {
                    self.highlight = (self.highlight + 1).min(count - 1);
                    DropdownKey::Moved
                }
                "up" => {
                    self.highlight = self.highlight.saturating_sub(1);
                    DropdownKey::Moved
                }
                "enter" | "space" if count > 0 => {
                    let picked = self.highlight.min(count - 1);
                    self.close();
                    DropdownKey::Picked(picked)
                }
                "escape" => {
                    self.close();
                    DropdownKey::Closed
                }
                "tab" => {
                    self.close();
                    DropdownKey::Ignored
                }
                _ => DropdownKey::Ignored,
            }
        }
    }

    /// One option of a [`dropdown_menu`].
    #[derive(Clone, Debug)]
    pub struct DropdownOption {
        /// The words of the option.
        pub label: SharedString,
        /// A quieter second part after it.
        pub detail: Option<SharedString>,
    }

    impl DropdownOption {
        /// An option that reads `label`.
        pub fn new(label: impl Into<SharedString>) -> Self {
            Self {
                label: label.into(),
                detail: None,
            }
        }

        /// The same option with a quieter second part.
        #[must_use]
        pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
            self.detail = Some(detail.into());
            self
        }
    }

    /// What a drop-down does with a choice or a dismissal.
    pub type DropdownHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

    /// What closes a drop-down without a choice.
    pub type DismissHandler = Rc<dyn Fn(&mut Window, &mut App)>;

    /// The trigger of a drop-down: a [`select_trigger`] named `selector`, with its value
    /// and detail named `<selector>.label` and `<selector>.detail`. The caller tracks the
    /// keyboard on it and toggles the list on a press.
    pub fn dropdown_trigger(
        selector: &'static str,
        label: impl Into<SharedString>,
        detail: Option<SharedString>,
        open: bool,
        enabled: bool,
        metrics: Metrics,
    ) -> gpui::Stateful<Div> {
        let shape = TriggerShape {
            parts: Some(selector),
            ..TriggerShape::default()
        };
        select_trigger(label, detail, open, enabled, shape, metrics)
            .id(selector)
            .debug_selector(move || selector.to_owned())
    }

    /// The open list of a drop-down, to be placed right after its trigger in a `relative`
    /// container: a [`menu_card`] named `<selector>.list` under the trigger, its options
    /// `<selector>.option.<i>`, the chosen one ticked and the marked one filled, over a
    /// backdrop of `viewport` that closes it on a press anywhere else.
    #[allow(clippy::too_many_arguments)]
    pub fn dropdown_menu(
        selector: &'static str,
        options: &[DropdownOption],
        state: DropdownState,
        chosen: Option<usize>,
        viewport: gpui::Size<Pixels>,
        on_pick: DropdownHandler,
        on_dismiss: DismissHandler,
        metrics: Metrics,
    ) -> Option<AnyElement> {
        if !state.is_open() {
            return None;
        }
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let marked = theme::swatch_over(palette::SURFACE_SELECTED, palette::RAISED);
        let mut list = menu_card("dropdown.list", metrics)
            .debug_selector(move || format!("{selector}.list"))
            .occlude();
        for (index, option) in options.iter().enumerate() {
            let on_pick = on_pick.clone();
            let is_marked = index == state.highlight();
            let is_chosen = chosen == Some(index);
            list = list.child(
                div()
                    .id(SharedString::from(format!("{selector}.option.{index}")))
                    .debug_selector(move || format!("{selector}.option.{index}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_small())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .cursor_pointer()
                    .when(is_marked, |row| row.bg(marked))
                    .when(!is_marked, |row| row.hover(move |style| style.bg(hover)))
                    .child(
                        div()
                            .flex_shrink()
                            .min_w_0()
                            .truncate()
                            .child(option.label.clone()),
                    )
                    .children(option.detail.clone().map(|detail| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(detail)
                    }))
                    .child(div().flex_1())
                    .when(is_chosen, |row| {
                        row.child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                    })
                    .on_click(move |_event, window, cx| {
                        cx.stop_propagation();
                        on_pick(index, window, cx);
                    }),
            );
        }
        let backdrop = gpui::deferred(
            gpui::anchored().position(gpui::Point::default()).child(
                div()
                    .id(SharedString::from(format!("{selector}.backdrop")))
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_any_mouse_down(move |_event, window, cx| on_dismiss(window, cx)),
            ),
        )
        .with_priority(2);
        let floating = gpui::deferred(
            gpui::anchored()
                .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                .child(menu_enter(
                    list,
                    SharedString::from(format!("{selector}.enter")),
                )),
        )
        .with_priority(3);
        Some(
            div()
                .absolute()
                .top_full()
                .left_0()
                .mt(metrics.space(spacing::HALF))
                .child(backdrop)
                .child(floating)
                .into_any_element(),
        )
    }

    /// What a read-only block needs from its window: the shared text selection every
    /// selectable surface draws into, the language its copy button speaks and the flag
    /// that says a read-only block was drawn in the last frame, so the window keeps the
    /// selection and answers Cmd/Ctrl+C for it (R4).
    #[derive(Clone)]
    pub struct ReadonlySurface {
        /// The window's one partial-text selection.
        pub selection: MarkdownSelectionHandle,
        /// The language of the copy button.
        pub locale: Locale,
        /// Set whenever a read-only block is painted; the window clears it each frame.
        pub drawn: Rc<Cell<bool>>,
    }

    impl ReadonlySurface {
        /// The surface of a window with `selection`.
        #[must_use]
        pub fn new(
            selection: MarkdownSelectionHandle,
            locale: Locale,
            drawn: Rc<Cell<bool>>,
        ) -> Self {
            Self {
                selection,
                locale,
                drawn,
            }
        }
    }

    /// The selection id of the read-only block named `selector`.
    #[must_use]
    pub fn readonly_block_id(selector: &str) -> SharedString {
        SharedString::from(format!("readonly.{selector}"))
    }

    /// Read-only monospace text in a sunken well: a configuration preview, a command to
    /// approve, a diagnostic (ADR-2, R4).
    ///
    /// The text can be drag-selected (and a word double-clicked) into the window's shared
    /// selection, so Cmd/Ctrl+C copies the part that is selected; the copy button at the
    /// top right copies all of it, or does `on_copy` instead when given. With `max_height`
    /// the text scrolls inside that height.
    ///
    /// The well is `selector`, its scroller `<selector>.scroll`, its text
    /// `<selector>.text` and the copy button `<selector>.copy`.
    pub fn readonly_code_block(
        selector: &'static str,
        text: &str,
        surface: &ReadonlySurface,
        max_height: Option<Pixels>,
        on_copy: Option<DismissHandler>,
        metrics: Metrics,
    ) -> Div {
        let options = crate::app::markdown::MarkdownOptions::new(selector, surface.locale)
            .with_selection(surface.selection.clone());
        let selectable = crate::app::markdown::selectable_plain_text(
            readonly_block_id(selector),
            text,
            &options,
        );
        let drawn = surface.drawn.clone();
        let strings = crate::app::copy::redesign_ux::redesign_ux_for(surface.locale);
        let whole = text.to_owned();
        let button = icon_only_button(Icon::Copy, metrics)
            .id(SharedString::from(format!("{selector}.copy")))
            .debug_selector(move || format!("{selector}.copy"))
            .tooltip(tooltip(strings.readonly_copy))
            .on_mouse_down(gpui::MouseButton::Left, |_event, window, _cx| {
                window.prevent_default();
            })
            .on_click(move |_event, window, cx| {
                cx.stop_propagation();
                match on_copy.as_ref() {
                    Some(on_copy) => on_copy(window, cx),
                    None => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(whole.clone()));
                        window.dispatch_action(Box::new(crate::app::actions::ShowCopied), cx);
                    }
                }
            });
        let scroller = div()
            .id(SharedString::from(format!("{selector}.scroll")))
            .debug_selector(move || format!("{selector}.scroll"))
            .w_full()
            .min_w_0()
            .when_some(max_height, |scroller, height| {
                scroller.max_h(height).overflow_y_scroll()
            })
            .py(metrics.space(spacing::TIGHT))
            .pl(metrics.space(spacing::SNUG))
            .pr(metrics.hit_target() + metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .debug_selector(move || format!("{selector}.text"))
                    .w_full()
                    .min_w_0()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(selectable),
            );
        div()
            .debug_selector(move || selector.to_owned())
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::SURFACE_SUNKEN))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .child(
                gpui::canvas(
                    move |_bounds, _window, _cx| drawn.set(true),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .child(scroller)
            .child(
                div()
                    .absolute()
                    .top(metrics.space(spacing::HALF))
                    .right(metrics.space(spacing::HALF))
                    .child(button),
            )
    }

    /// A settings section (ADR-2): a quiet title and at most one line of subtitle over
    /// the [`settings_group`]s the caller adds. Longer explanations belong in a tooltip.
    pub fn settings_section(
        selector: &'static str,
        title: impl Into<SharedString>,
        subtitle: Option<&str>,
        metrics: Metrics,
    ) -> Div {
        div()
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                settings_section_heading(title, subtitle, metrics)
                    .debug_selector(move || format!("{selector}.heading")),
            )
    }

    /// A group of settings rows in one flat card (ADR-2): the rows are divided by the
    /// subtle hairline, never boxed again inside it. Row `i` is `<selector>.row.<i>`.
    pub fn settings_group(
        selector: &'static str,
        rows: impl IntoIterator<Item = AnyElement>,
        metrics: Metrics,
    ) -> Div {
        let subtle = theme::swatch(palette::BORDER_SUBTLE);
        let mut group = div()
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .rounded(metrics.radius_large())
            .bg(theme::swatch(palette::CARD))
            .border_1()
            .border_color(theme::swatch(palette::BORDER));
        for (index, row) in rows.into_iter().enumerate() {
            group = group.child(
                div()
                    .debug_selector(move || format!("{selector}.row.{index}"))
                    .w_full()
                    .min_w_0()
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::SNUG))
                    .when(index > 0, |row| row.border_t_1().border_color(subtle))
                    .child(row),
            );
        }
        group
    }

    /// One row of a [`settings_group`]: a label and an optional one-line hint on the left;
    /// the caller appends the control, which sits at the far end.
    pub fn settings_group_row(
        label: impl Into<SharedString>,
        hint: Option<SharedString>,
        metrics: Metrics,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(label.into()),
                    )
                    .children(hint.map(|hint| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(hint)
                    })),
            )
    }

    /// The track of a [`segmented`] choice that stays on one line (ADR-2): where its
    /// options do not fit they scroll sideways inside the track instead of wrapping.
    pub fn segmented_scroll(selector: &'static str, metrics: Metrics) -> gpui::Stateful<Div> {
        div()
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_row()
            .flex_nowrap()
            .flex_shrink()
            .items_center()
            .min_w_0()
            .max_w_full()
            .overflow_x_scroll()
            .gap(metrics.space(spacing::HALF))
            .p(metrics.space(spacing::HALF))
            .rounded(metrics.radius_medium())
            .bg(theme::swatch(palette::SEGMENT_TRACK))
            .border_1()
            .border_color(theme::faded(theme::swatch(palette::BORDER), 0.7))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::theme::contrast;

    /// Minimum contrast for a label or body line (WCAG AA).
    const BODY: f64 = 4.5;
    /// Minimum contrast for an edge, a mark or an inactive control.
    const GRAPHIC: f64 = 3.0;

    const VARIANTS: [Variant; 5] = Variant::ALL;

    /// The layers a control can be drawn on.
    const LAYERS: [Token; 5] = [
        palette::CANVAS,
        palette::CHROME,
        palette::SURFACE,
        palette::RAISED,
        palette::OVERLAY,
    ];

    /// What a face's label is read against: its own opaque fill; its veil over every
    /// layer; or, with no fill, every layer and a chosen row on every layer.
    fn backdrops(face: ControlFace) -> Vec<Token> {
        match face.fill_token() {
            Some(fill) if fill.is_opaque() => vec![fill],
            Some(veil) => LAYERS.iter().map(|layer| veil.over(*layer)).collect(),
            None => LAYERS
                .iter()
                .copied()
                .chain(
                    LAYERS
                        .iter()
                        .map(|layer| palette::SURFACE_SELECTED.over(*layer)),
                )
                .collect(),
        }
    }

    /// Asserts a face's label reaches its floor in both palettes.
    ///
    /// An inactive control is exempt from WCAG AA, but its word is still read: it keeps
    /// the graphic floor instead of disappearing into its own fill.
    fn assert_readable(name: &str, face: ControlFace) {
        let floor = if face.text_token() == palette::DISABLED_TEXT {
            GRAPHIC
        } else {
            BODY
        };
        for background in backdrops(face) {
            let (dark, washed) = contrast::both(face.text_token(), background);
            assert!(
                dark >= floor,
                "{name}: the label on {background:x} is {dark:.2}:1, below {floor:.1}:1"
            );
            assert!(
                washed >= floor,
                "{name}: the label in the light palette is {washed:.2}:1, below {floor:.1}:1"
            );
        }
    }

    /// Everything a face draws, as one comparable key.
    type Key = (
        Option<Token>,
        Option<Token>,
        Token,
        i32,
        Option<Token>,
        bool,
        bool,
    );

    fn key(face: ControlFace) -> Key {
        (
            face.fill_token(),
            face.border_token(),
            face.text_token(),
            (face.border_width_px() * 10.0) as i32,
            face.mark_token(),
            face.is_busy(),
            face.is_pressed(),
        )
    }

    fn assert_states_differ(name: &str, faces: &[(ControlState, ControlFace)]) {
        for (index, (state, face)) in faces.iter().enumerate() {
            for (other_state, other) in faces.iter().skip(index + 1) {
                assert_ne!(
                    key(*face),
                    key(*other),
                    "{name}: {state:?} and {other_state:?} are drawn the same way"
                );
            }
        }
    }

    fn every_state(face: fn(ControlState) -> ControlFace) -> Vec<(ControlState, ControlFace)> {
        ControlState::ALL
            .into_iter()
            .map(|state| (state, face(state)))
            .collect()
    }

    #[test]
    fn every_button_state_keeps_its_label_readable() {
        for variant in VARIANTS {
            for state in ControlState::ALL {
                assert_readable(
                    &format!("{variant:?} {state:?}"),
                    button_face(variant, state),
                );
            }
        }
    }

    #[test]
    fn a_state_is_never_told_by_colour_alone() {
        for variant in VARIANTS {
            let faces: Vec<(ControlState, ControlFace)> = ControlState::ALL
                .into_iter()
                .map(|state| (state, button_face(variant, state)))
                .collect();
            assert_states_differ(&format!("{variant:?}"), &faces);

            let resting = button_face(variant, ControlState::Resting);
            // Focus doubles the edge and leaves the fill where it was.
            let focused = button_face(variant, ControlState::Focused);
            assert!(
                focused.border_width_px() >= 2.0,
                "{variant:?} Focused only tints its edge"
            );
            assert_eq!(
                focused.fill_token(),
                resting.fill_token(),
                "{variant:?} Focused also changes its fill"
            );
            // Rejection doubles the edge as well, in a different colour, and is allowed
            // to take the accent fill away: an action that cannot run must not look
            // runnable.
            let invalid = button_face(variant, ControlState::Invalid);
            assert!(
                invalid.border_width_px() >= 2.0,
                "{variant:?} Invalid only tints its edge"
            );
            assert_ne!(
                invalid.border_token(),
                focused.border_token(),
                "{variant:?} draws focus and rejection in one colour"
            );
            // A chosen control carries a leading bar; a waiting one carries an
            // indicator; a pressed one thickens its bottom edge.
            assert!(
                button_face(variant, ControlState::Selected)
                    .mark_token()
                    .is_some(),
                "{variant:?} Selected has no mark"
            );
            assert!(button_face(variant, ControlState::Loading).is_busy());
            assert!(button_face(variant, ControlState::Pressed).is_pressed());
            for state in [
                ControlState::Resting,
                ControlState::Hovered,
                ControlState::Disabled,
            ] {
                let face = button_face(variant, state);
                assert!(!face.is_busy() && !face.is_pressed() && face.mark_token().is_none());
            }
        }
    }

    #[test]
    fn the_focus_and_rejection_edges_reach_the_graphic_floor() {
        for variant in VARIANTS {
            for state in [ControlState::Focused, ControlState::Invalid] {
                let face = button_face(variant, state);
                let edge = face.border_token().expect("the state draws an edge");
                for background in backdrops(face) {
                    let (dark, washed) = contrast::both(edge, background);
                    assert!(
                        dark >= GRAPHIC,
                        "{variant:?} {state:?}: the edge on {background:x} is {dark:.2}:1"
                    );
                    assert!(
                        washed >= GRAPHIC,
                        "{variant:?} {state:?}: the edge in the light palette is {washed:.2}:1"
                    );
                }
            }
        }
    }

    #[test]
    fn the_field_row_and_menu_faces_cover_every_state() {
        for (name, faces) in [
            ("field", every_state(field_face)),
            ("search box", every_state(search_face)),
            ("row", every_state(row_face)),
            ("menu item", every_state(menu_item_face)),
            ("list row", every_state(list_row_face)),
        ] {
            assert_states_differ(name, &faces);
            for (state, face) in faces {
                assert_readable(&format!("{name} {state:?}"), face);
            }
        }
        assert_readable("dialog", dialog_face());
        for face in [
            field_face(ControlState::Focused),
            row_face(ControlState::Focused),
        ] {
            assert!(
                face.border_width_px() >= 2.0,
                "a focused surface keeps the wide edge"
            );
        }
    }

    #[gpui::test]
    fn every_chosen_entry_is_the_selected_fill_with_the_bar_on_its_edge(
        cx: &mut gpui::TestAppContext,
    ) {
        type Entry = fn(bool, Metrics) -> Div;
        let entries: [(&str, Entry); 5] = [
            ("list row", |on, metrics| {
                let state = if on {
                    ControlState::Selected
                } else {
                    ControlState::Resting
                };
                list_row_frame(state, metrics)
            }),
            ("navigation", |on, metrics| {
                nav_item(Some(Icon::Settings), "General", on, false, metrics)
            }),
            ("sidebar", |on, metrics| {
                sidebar_item(Icon::Server, "All hosts", Some(24), on, metrics)
            }),
            ("folded sidebar", |on, metrics| {
                sidebar_icon_item(Icon::Server, on, metrics)
            }),
            ("activity rail", |on, metrics| {
                activity_rail_button(Icon::Server, on, metrics)
            }),
        ];
        let metrics = Metrics::default();
        let fill = Some(gpui::Fill::from(theme::swatch(palette::SURFACE_SELECTED)));
        for (name, entry) in entries {
            assert_eq!(entry(true, metrics).style().background, fill, "{name}");
            assert_ne!(entry(false, metrics).style().background, fill, "{name}");
        }

        // The bar is the part of the state that is not a colour: it is drawn on the
        // leading edge of a chosen entry, and only there.
        let chosen: [fn(Metrics) -> AnyElement; 5] = [
            |metrics| list_row_frame(ControlState::Selected, metrics).into_any_element(),
            |metrics| {
                nav_item(Some(Icon::Settings), "General", true, false, metrics).into_any_element()
            },
            |metrics| {
                sidebar_item(Icon::Server, "All hosts", None, true, metrics).into_any_element()
            },
            |metrics| sidebar_icon_item(Icon::Server, true, metrics).into_any_element(),
            |metrics| {
                let button = activity_rail_button(Icon::Server, true, metrics);
                activity_rail_slot(true, button, metrics).into_any_element()
            },
        ];
        for piece in chosen {
            let cx = lay_out(cx, 240.0, piece);
            let mark = cx.debug_bounds("chosen.mark").expect("the bar is drawn");
            assert_eq!(mark.size.width, px(MARK_BAR_WIDTH));
            assert!(mark.size.height > px(MARK_BAR_WIDTH), "{mark:?}");
        }
        let cx = lay_out(cx, 240.0, |metrics| {
            let button = activity_rail_button(Icon::Server, false, metrics);
            div()
                .w_full()
                .child(list_row_frame(ControlState::Resting, metrics))
                .child(nav_item(None, "General", false, true, metrics))
                .child(sidebar_item(Icon::Server, "Hosts", None, false, metrics))
                .child(sidebar_icon_item(Icon::Server, false, metrics))
                .child(activity_rail_slot(false, button, metrics))
                .into_any_element()
        });
        assert!(cx.debug_bounds("chosen.mark").is_none());
    }

    /// Runs `check` in each of the seven palettes a window can be drawn in.
    fn in_every_palette(check: impl Fn(&str)) {
        use crate::app::theme::{Appearance, UiThemePreset};

        for preset in UiThemePreset::ALL {
            for appearance in [Appearance::Dark, Appearance::Light] {
                if preset
                    .fixed_appearance()
                    .is_some_and(|fixed| fixed != appearance)
                {
                    continue;
                }
                theme::set_ui_theme_preset(preset);
                theme::set_appearance(appearance);
                check(&format!("{} {appearance:?}", preset.id()));
            }
        }
        theme::set_ui_theme_preset(UiThemePreset::Default);
        theme::set_appearance(Appearance::Dark);
    }

    /// The contrast of two opaque colours as they are drawn.
    fn drawn_ratio(ink: Rgba, fill: Rgba) -> f64 {
        let hex = |color: Rgba| {
            assert!((color.a - 1.0).abs() < f32::EPSILON, "{color:?} is a veil");
            [color.r, color.g, color.b]
                .into_iter()
                .fold(0, |hex, channel| {
                    (hex << 8) | (channel * 255.0).round() as u32
                })
        };
        contrast::ratio(hex(ink), hex(fill))
    }

    #[test]
    fn a_chosen_sidebar_entry_reads_no_worse_than_the_accent_pair_it_replaced() {
        in_every_palette(|name| {
            let before = drawn_ratio(
                theme::swatch(palette::ACCENT_ON_TINT),
                theme::swatch(palette::ACCENT_TINT),
            );
            // The sidebars stand on the chrome, which is the panel layer.
            for layer in [palette::CHROME, palette::SURFACE] {
                let after = drawn_ratio(
                    theme::swatch(sidebar_trailing_ink(true)),
                    theme::swatch_over(palette::SURFACE_SELECTED, layer),
                );
                assert!(after >= before, "{name}: {after:.2}:1, was {before:.2}:1");
            }
        });
        assert_eq!(sidebar_trailing_ink(false), palette::TEXT_MUTED);
    }

    #[test]
    fn a_search_box_reads_no_worse_than_either_box_it_replaced() {
        in_every_palette(|name| {
            // One kind of box stood on the canvas and the other on the card.
            let [canvas, card] = [palette::CANVAS, palette::CARD].map(theme::swatch);
            let fill = match theme::appearance() {
                theme::Appearance::Dark => canvas,
                theme::Appearance::Light => card,
            };
            for state in [
                ControlState::Resting,
                ControlState::Focused,
                ControlState::Invalid,
            ] {
                let field = div().into_any_element();
                let mut drawn = search_field(field, None, None, state, Metrics::default());
                assert_eq!(
                    drawn.style().background,
                    Some(gpui::Fill::from(fill)),
                    "{name} {state:?}"
                );
            }
            for ink in [palette::TEXT_PLACEHOLDER, palette::TEXT_PRIMARY].map(theme::swatch) {
                let after = drawn_ratio(ink, fill);
                assert!(after >= GRAPHIC, "{name}: {after:.2}:1");
                for before in [canvas, card].map(|fill| drawn_ratio(ink, fill)) {
                    assert!(after >= before, "{name}: {after:.2}:1, was {before:.2}:1");
                }
            }
        });
    }

    /// One row whose command follows [`RevealedActions`], between two other tab stops.
    struct RevealRow {
        attention: Attention,
        pressed: std::rc::Rc<std::cell::Cell<bool>>,
    }

    impl Render for RevealRow {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let metrics = Metrics::default();
            let pressed = std::rc::Rc::clone(&self.pressed);
            let command = tab_button(
                icon_only_button(Icon::Copy, metrics)
                    .id("reveal.command")
                    .debug_selector(|| "reveal.command".to_owned()),
            )
            .on_click(move |_event, _window, _cx| pressed.set(true));
            div()
                .flex()
                .flex_col()
                .w(px(300.0))
                .child(tab_button(div().id("reveal.before").child("before")))
                .child(
                    list_row_frame(ControlState::Resting, metrics)
                        .child(div().flex_1().child("row"))
                        .child(RevealedActions::new(
                            "reveal",
                            ROW_GROUP,
                            self.attention,
                            div().flex().child(command),
                        )),
                )
                .child(tab_button(div().id("reveal.after").child("after")))
        }
    }

    #[gpui::test]
    fn a_hidden_command_keeps_its_place_and_shows_when_the_keyboard_reaches_it(
        cx: &mut gpui::TestAppContext,
    ) {
        let pressed = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = std::rc::Rc::clone(&pressed);
        let (view, cx) = cx.add_window_view(move |_window, _cx| RevealRow {
            attention: Attention::default(),
            pressed: flag,
        });
        cx.run_until_parked();
        let resting = cx.debug_bounds("reveal.hidden").expect("hidden at rest");
        assert!(cx.debug_bounds("reveal.shown").is_none());
        assert!(resting.size.width >= Metrics::default().hit_target());

        // Tab: the stop before the row, the hidden command, the stop after it.
        cx.update(|window, _cx| window.focus_next());
        cx.run_until_parked();
        assert!(cx.debug_bounds("reveal.hidden").is_some());
        cx.update(|window, _cx| window.focus_next());
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("reveal.shown"),
            Some(resting),
            "the command shows where its place was kept"
        );
        // GPUI runs a focused button's click when the key is released.
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").expect("a key"),
        });
        cx.run_until_parked();
        assert!(pressed.get(), "the command the keyboard reached runs");
        cx.update(|window, _cx| window.focus_next());
        cx.run_until_parked();
        assert!(cx.debug_bounds("reveal.hidden").is_some());

        for attention in [
            Attention {
                selected: true,
                ..Attention::default()
            },
            Attention {
                cursor: true,
                ..Attention::default()
            },
            Attention {
                menu_open: true,
                ..Attention::default()
            },
        ] {
            view.update(cx, |view, cx| {
                view.attention = attention;
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("reveal.shown"),
                Some(resting),
                "{attention:?}"
            );
        }
    }

    #[gpui::test]
    fn a_plain_section_lines_its_rows_up_with_the_page(cx: &mut gpui::TestAppContext) {
        let section = |metrics| {
            plain_section(
                "plain",
                Some(SharedString::from("Title")),
                None,
                [
                    div().child("one").into_any_element(),
                    div().child("two").into_any_element(),
                ],
                metrics,
            )
        };
        let mut drawn = section(Metrics::default());
        assert!(drawn.style().background.is_none());
        assert!(drawn.style().border_color.is_none());
        let cx = lay_out(cx, 300.0, |metrics| {
            plain_section(
                "plain",
                Some(SharedString::from("Title")),
                None,
                [
                    div().child("one").into_any_element(),
                    div().child("two").into_any_element(),
                ],
                metrics,
            )
            .into_any_element()
        });
        let column = cx.debug_bounds("column").expect("the column is drawn");
        let first = cx.debug_bounds("plain.row.0").expect("the first row");
        let second = cx.debug_bounds("plain.row.1").expect("the second row");
        for row in [first, second] {
            assert_eq!(row.left(), column.left());
            assert_eq!(row.size.width, column.size.width);
        }
        assert!(second.top() >= first.bottom());
    }

    #[test]
    fn a_switch_and_a_checkbox_say_their_state_by_shape_as_well_as_colour() {
        // The knob says the state by where it sits, so it must be seen on every track,
        // hovered or not, in both palettes.
        for track in [
            palette::TRACK_OFF,
            palette::TRACK_OFF_HOVER,
            palette::TRACK_ON,
            palette::TRACK_ON_HOVER,
        ] {
            let (dark, light) = contrast::both(palette::KNOB, track);
            assert!(
                dark >= GRAPHIC && light >= GRAPHIC,
                "the knob fades into {track:x}: {dark:.2}/{light:.2}"
            );
        }
        // The on track also says "on" by colour against whatever the switch sits on;
        // the off track is at least told apart from it.
        for surface in [
            palette::SURFACE,
            palette::CHROME,
            palette::RAISED,
            palette::OVERLAY,
        ] {
            let (dark, light) = contrast::both(palette::TRACK_ON, surface);
            assert!(
                dark >= GRAPHIC && light >= GRAPHIC,
                "the on track fades into {surface:x}: {dark:.2}/{light:.2}"
            );
            let (dark, light) = contrast::both(palette::TRACK_OFF, surface);
            assert!(
                dark >= 1.3 && light >= 1.3,
                "the off track disappears into {surface:x}"
            );
        }
        // The tick on a checked box keeps the body floor on the accent fill.
        let (dark, light) = contrast::both(palette::ON_ACCENT, palette::ACCENT);
        assert!(dark >= BODY && light >= BODY);
    }

    #[test]
    fn the_floating_layers_are_drawn_above_the_page() {
        // A menu, a toast and a dialog stand on their own layer and carry a strong edge,
        // so they read as over the page in both palettes even before their shadow.
        let dialog = dialog_face();
        assert_eq!(dialog.fill_token(), Some(palette::OVERLAY));
        assert_eq!(dialog.border_token(), Some(palette::BORDER_STRONG));
        for (name, layer) in [("raised", palette::RAISED), ("overlay", palette::OVERLAY)] {
            let (dark, light) = contrast::both(palette::BORDER_STRONG, layer);
            assert!(
                dark > 1.2 && light > 1.2,
                "the {name} edge is not seen: {dark:.2}/{light:.2}"
            );
        }
    }

    #[test]
    fn menus_tooltips_toasts_and_the_palette_share_one_floating_surface() {
        // ADR-7: every floating layer that is not a dialog is the raised layer, the
        // strong edge and the card radius (8). Each one is built here and its own style
        // read back, so a menu drawn with a radius or a fill of its own fails.
        theme::set_motion(theme::Motion::Reduced);
        theme::set_zoom(theme::Zoom::Regular);
        theme::set_density(theme::EffectiveDensity::Regular);
        let metrics = Metrics::default();
        let radius_8 = Some(gpui::AbsoluteLength::Pixels(metrics.radius_large()));
        let raised = Some(gpui::Fill::from(theme::swatch(palette::RAISED)));
        let edge = Some(gpui::Hsla::from(theme::swatch(palette::BORDER_STRONG)));
        for (name, mut layer) in [
            ("popover", popover_surface()),
            ("menu", menu_panel(metrics)),
            ("floating bar", floating_bar(metrics)),
            (
                "toast",
                toast(Tone::Positive, Icon::Check, div(), None, metrics),
            ),
        ] {
            let style = layer.style();
            assert_eq!(style.corner_radii.top_left, radius_8, "{name} radius");
            assert_eq!(style.background, raised, "{name} fill");
            assert_eq!(style.border_color, edge, "{name} edge");
            assert!(
                style
                    .box_shadow
                    .as_ref()
                    .is_some_and(|shadows| !shadows.is_empty()),
                "{name} is not lifted"
            );
        }
        // The main action drawn as an icon keeps the primary fill and ink; a plain icon
        // button rests without a fill, so the two are told apart (T9, ADR-6).
        let primary = button_face(Variant::Primary, ControlState::Resting);
        let mut main = primary_icon_button(Icon::Refresh, metrics);
        assert_eq!(
            main.style().background,
            Some(gpui::Fill::from(primary.fill_color())),
            "the main icon action sits on the primary fill"
        );
        assert_eq!(
            main.style().text.as_ref().and_then(|text| text.color),
            Some(gpui::Hsla::from(primary.text_color()))
        );
        let mut plain = icon_only_button(Icon::Refresh, metrics);
        assert_ne!(plain.style().background, main.style().background);
        // A menu entry and a value of a choice menu are one compact control high (28).
        let mut entry = menu_entry("Copy", "test.entry", None, true, false, metrics);
        assert_eq!(
            entry.style().size.height,
            Some(metrics.compact_control_height().into()),
            "a menu entry is 28 high"
        );
        let mut value = menu_item("Dark", true, metrics);
        assert_eq!(
            value.style().size.height,
            Some(metrics.compact_control_height().into())
        );
    }

    #[test]
    fn a_form_cell_shares_its_row_from_a_floor() {
        // ADR-7: two fields of a dialog's form share a row in proportion and keep a
        // floor, so the row wraps them under each other instead of squeezing them.
        let metrics = Metrics::default();
        let mut wide = form_cell(0.75, FORM_FIELD_MIN_WIDTH, metrics);
        let style = wide.style();
        assert_eq!(style.flex_grow, Some(0.75));
        assert_eq!(
            style.min_size.width,
            Some(metrics.scale(FORM_FIELD_MIN_WIDTH).into())
        );
        let mut short = form_cell(0.25, FORM_SHORT_FIELD_MIN_WIDTH, metrics);
        assert_eq!(short.style().flex_grow, Some(0.25));
        let mut row = form_row(metrics);
        assert_eq!(row.style().flex_wrap, Some(gpui::FlexWrap::Wrap));
    }

    /// A column of a given width that holds one piece, for the layout tests below.
    struct Column {
        width: f32,
        piece: fn(Metrics) -> AnyElement,
    }

    impl Render for Column {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .flex()
                .flex_col()
                .items_center()
                .w(px(self.width))
                .debug_selector(|| "column".to_owned())
                .child((self.piece)(Metrics::default()))
        }
    }

    fn lay_out(
        cx: &mut gpui::TestAppContext,
        width: f32,
        piece: fn(Metrics) -> AnyElement,
    ) -> &mut gpui::VisualTestContext {
        theme::set_motion(theme::Motion::Reduced);
        let (_view, cx) = cx.add_window_view(move |_window, _cx| Column { width, piece });
        cx.simulate_resize(gpui::size(px(800.0), px(900.0)));
        cx.run_until_parked();
        cx
    }

    /// A diagnostic as long as a real one: one unbroken path, then a sentence.
    const LONG_DIAGNOSTIC: &str = concat!(
        "ssh: connect to host build-01.internal.example port 22: Connection timed out ",
        "after 3 keepalives; C:\\Users\\someone\\AppData\\Local\\Temp\\",
        "shellune-pty-0123456789abcdef was closed while the session was still reading ",
        "from it, and the reconnect budget of five attempts is spent"
    );

    #[gpui::test]
    fn a_status_card_is_as_tall_as_the_diagnostic_it_paints(cx: &mut gpui::TestAppContext) {
        // The card is centred in a column wider than its cap. Measured at the column's
        // width and painted at the cap, the diagnostic used to run out of the card's
        // bottom edge (R5); placed through the slot it is laid out where it is painted.
        let cx = lay_out(cx, 760.0, |metrics| {
            status_card_slot(
                status_card(
                    Tone::Danger,
                    icons::icon(Icon::Plug, metrics.icon_size(), Tone::Danger.text())
                        .into_any_element(),
                    div().child("Connection lost"),
                    Some(div().child("The server stopped answering.")),
                    metrics,
                )
                .debug_selector(|| "card".to_owned())
                .child(
                    div()
                        .debug_selector(|| "diagnostic".to_owned())
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .child(LONG_DIAGNOSTIC),
                ),
                metrics,
            )
            .into_any_element()
        });
        let card = cx.debug_bounds("card").expect("the card is drawn");
        let diagnostic = cx
            .debug_bounds("diagnostic")
            .expect("the diagnostic is drawn");
        assert!(
            card.size.width <= px(STATUS_CARD_WIDTH) + px(0.5),
            "the card keeps its cap: {card:?}"
        );
        assert!(
            diagnostic.bottom() <= card.bottom() + px(0.5)
                && diagnostic.right() <= card.right() + px(0.5),
            "the diagnostic runs out of its card: {diagnostic:?} in {card:?}"
        );
        // The wrapped diagnostic is several lines tall, not the one line a full-width
        // measurement would give it.
        assert!(diagnostic.size.height > Metrics::default().caption_size() * 2.0);
        theme::set_motion(theme::Motion::Full);
    }

    /// Asserts `words` were drawn cut, ending in "…", and not cut down to nothing.
    fn assert_cut(words: &str) {
        let shown = drawn::shown(words).unwrap_or_else(|| panic!("{words:?} is not drawn"));
        let kept = shown
            .strip_suffix('…')
            .unwrap_or_else(|| panic!("{words:?} is drawn as {shown:?}, with no ellipsis"));
        assert!(
            !kept.is_empty() && words.starts_with(kept),
            "{words:?} is drawn as {shown:?}"
        );
    }

    #[gpui::test]
    fn cut_words_in_rows_banners_and_sidebars_end_in_a_drawn_ellipsis(
        cx: &mut gpui::TestAppContext,
    ) {
        // A cut line ends in "…", never in a cut letter (R1); a line that fits is drawn
        // whole. The words are read back from the shaped line, not from the box around
        // it, which kept its width while the letters ran under the next element.
        drawn::clear();
        let _cx = lay_out(cx, 280.0, |metrics| {
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(list_row(
                    ListRow {
                        leading: Some(
                            leading_icon(Icon::Server, Tone::Accent, metrics).into_any_element(),
                        ),
                        title: "a-host-name-that-is-much-longer-than-the-row".into(),
                        subtitle: Some("deploy@a-very-long-address.internal.example:2222".into()),
                        monospace_subtitle: true,
                        meta: Some(tag("Prod", metrics).into_any_element()),
                        actions: None,
                        reveal_actions: None,
                    },
                    ControlState::Selected,
                    metrics,
                ))
                .child(list_row(
                    ListRow {
                        leading: None,
                        title: "api-02".into(),
                        subtitle: Some("ops@192.0.2.12".into()),
                        monospace_subtitle: true,
                        meta: None,
                        actions: None,
                        reveal_actions: None,
                    },
                    ControlState::Resting,
                    metrics,
                ))
                .child(
                    inline_banner(
                        Tone::Danger,
                        Icon::Plug,
                        "Connection lost · the server stopped answering keepalives",
                        metrics,
                    )
                    .child(compact_button(
                        "Reconnect",
                        Variant::Primary,
                        metrics,
                    )),
                )
                .child(sidebar_item(
                    Icon::Folder,
                    "Production servers in the Frankfurt data centre",
                    Some(24),
                    true,
                    metrics,
                ))
                .into_any_element()
        });
        for words in [
            "a-host-name-that-is-much-longer-than-the-row",
            "deploy@a-very-long-address.internal.example:2222",
            "Connection lost · the server stopped answering keepalives",
            "Production servers in the Frankfurt data centre",
        ] {
            assert_cut(words);
        }
        for words in ["api-02", "ops@192.0.2.12"] {
            assert_eq!(drawn::shown(words).as_deref(), Some(words), "{words} fits");
        }
        theme::set_motion(theme::Motion::Full);
    }

    #[gpui::test]
    fn a_list_row_and_a_banner_keep_long_words_on_one_line(cx: &mut gpui::TestAppContext) {
        let cx = lay_out(cx, 280.0, |metrics| {
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(
                    list_row(
                        ListRow {
                            leading: Some(
                                leading_icon(Icon::Server, Tone::Accent, metrics)
                                    .into_any_element(),
                            ),
                            title: "a-host-name-that-is-much-longer-than-the-row".into(),
                            subtitle: Some(
                                "deploy@a-very-long-address.internal.example:2222".into(),
                            ),
                            monospace_subtitle: true,
                            meta: Some(tag("Prod", metrics).into_any_element()),
                            actions: None,
                            reveal_actions: None,
                        },
                        ControlState::Resting,
                        metrics,
                    )
                    .debug_selector(|| "row".to_owned()),
                )
                .child(
                    inline_banner(
                        Tone::Danger,
                        Icon::Plug,
                        "Connection lost · the server stopped answering keepalives",
                        metrics,
                    )
                    .debug_selector(|| "banner".to_owned())
                    .child(compact_button(
                        "Reconnect",
                        Variant::Primary,
                        metrics,
                    )),
                )
                .into_any_element()
        });
        let column = cx.debug_bounds("column").expect("the column is drawn");
        let title = cx
            .debug_bounds("list.row.title")
            .expect("the title is drawn");
        assert!(
            title.size.width > px(60.0),
            "the title is shaped at a width it is not drawn at: {title:?}"
        );
        // Two lines for the row and one for the banner: a wrapped word would add a
        // line to either.
        let line = |size: Pixels| size * 1.7;
        let metrics = Metrics::default();
        for (selector, most) in [
            (
                "row",
                line(metrics.body_size())
                    + line(metrics.caption_size())
                    + metrics.space(spacing::NARROW + spacing::HALF) * 2.0,
            ),
            ("banner", metrics.scale(36.0) + px(1.0)),
        ] {
            let piece = cx.debug_bounds(selector).expect("the piece is drawn");
            assert!(
                piece.right() <= column.right() + px(0.5),
                "{selector} runs past its column: {piece:?} in {column:?}"
            );
            assert!(
                piece.size.height <= most,
                "{selector} wrapped instead of ending in an ellipsis: {piece:?}, most {most:?}"
            );
        }
        theme::set_motion(theme::Motion::Full);
    }

    #[gpui::test]
    fn a_truncated_dialog_endpoint_copies_the_full_address(cx: &mut gpui::TestAppContext) {
        const ADDRESS: &str = "deploy@build-01.production.internal.eu-west.example.com:2222";
        let cx = lay_out(cx, 320.0, |metrics| {
            dialog_panel(metrics)
                .child(dialog_header("Host", "SSH", metrics))
                .child(endpoint(ADDRESS, metrics).debug_selector(|| "dialog.endpoint".into()))
                .child(notice(
                    Tone::Danger,
                    "Connection failed",
                    "Check the address",
                    metrics,
                ))
                .into_any_element()
        });
        let column = cx.debug_bounds("column").unwrap();
        let address = cx.debug_bounds("dialog.endpoint").unwrap();
        assert!(address.left() >= column.left() && address.right() <= column.right());
        assert!(address.size.height <= Metrics::default().label_size() * 1.7);
        cx.simulate_click(address.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(ADDRESS)
        );
        theme::set_motion(theme::Motion::Full);
    }

    #[gpui::test]
    fn reduced_motion_keeps_loading_rows_and_progress_visible_without_animation(
        cx: &mut gpui::TestAppContext,
    ) {
        let cx = lay_out(cx, 400.0, |metrics| {
            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(8.0))
                .child(row_with_state(ControlState::Loading, metrics))
                .child(skeleton_row("skeleton", metrics))
                .child(progress_bar(
                    "progress",
                    Progress::Determinate(0.25),
                    metrics,
                ))
                .child(progress_bar("sweep", Progress::Indeterminate, metrics))
                .into_any_element()
        });
        assert!(cx.debug_bounds("state.loading.motion").is_none());
        assert!(cx.debug_bounds("state.loading.still").is_some());
        assert!(cx.debug_bounds("skeleton.row").is_some());
        let bar = cx
            .debug_bounds("progress.determinate")
            .expect("the bar is drawn");
        assert_eq!(bar.size.width, px(400.0));
        assert_eq!(bar.size.height, Metrics::default().scale(spacing::HAIRLINE));
        // Under reduced motion an unknown length is still drawn, and still.
        assert!(cx.debug_bounds("progress.still").is_some());
        assert!(cx.debug_bounds("progress.indeterminate").is_none());
        theme::set_motion(theme::Motion::Full);
    }

    #[gpui::test]
    fn progress_bar_sweeps_only_when_motion_is_allowed(cx: &mut gpui::TestAppContext) {
        theme::set_motion(theme::Motion::Full);
        let (_view, cx) = cx.add_window_view(|_window, _cx| Column {
            width: 300.0,
            piece: |metrics| progress_bar("sweep.full", Progress::Indeterminate, metrics),
        });
        cx.simulate_resize(gpui::size(px(800.0), px(900.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("progress.indeterminate").is_some());
        assert!(cx.debug_bounds("progress.still").is_none());
    }

    #[gpui::test]
    fn empty_state_with_cta_renders_action_button_and_invokes_callback(
        cx: &mut gpui::TestAppContext,
    ) {
        struct CtaView {
            clicked: std::rc::Rc<std::cell::Cell<bool>>,
        }
        impl gpui::Render for CtaView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                let flag = std::rc::Rc::clone(&self.clicked);
                div().w(px(500.0)).child(empty_state_with_cta(
                    Icon::Search,
                    "No matches",
                    Some(SharedString::from("Try clearing the search filter.")),
                    "empty.cta.clear",
                    "Clear filter",
                    Variant::Secondary,
                    move |_event, _window, _cx| {
                        flag.set(true);
                    },
                    Metrics::default(),
                ))
            }
        }
        let clicked = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = std::rc::Rc::clone(&clicked);
        let (_view, cx) = cx.add_window_view(move |_window, _cx| CtaView { clicked: flag });
        cx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("empty.state").is_some());
        assert!(cx.debug_bounds("empty.state.action").is_some());
        let cta = cx
            .debug_bounds("empty.cta.clear")
            .expect("CTA button is drawn");
        cx.simulate_click(cta.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(clicked.get(), "clicking the CTA invokes its callback");
    }
}
