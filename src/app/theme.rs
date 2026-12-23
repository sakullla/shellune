//! Design tokens for the Shellune shell (R1, R12, R13).
//!
//! The values here are the single source of truth for the palette, the surface layers,
//! elevation, motion, spacing, corner radii, the type scale and zoom behaviour described
//! in `docs/design/02-shell-and-design-system.md`. Views name tokens instead of literal
//! colours, shadows, durations or sizes, so a visual review only has to change this
//! module.
//!
//! The two palettes are two tables, [`dark`] and [`light`], written side by side; a
//! [`Token`] carries one value from each. Neither is derived from the other, so a light
//! colour is chosen for a light window and not looked up from a dark one.
//!
//! Four properties are checked by tests rather than trusted:
//!
//! * every text and status colour reaches the WCAG contrast floor against every surface
//!   it is drawn on ([`contrast`]), in both palettes;
//! * the five surface layers step in one direction, so a raised object is told apart
//!   from what it floats over even before its shadow is drawn;
//! * the chrome stays neutral and the accent is the only identity hue in regular use,
//!   which is what keeps two themes looking like one product;
//! * layout metrics shrink and grow with [`Zoom`] instead of being hard-coded per view.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, ElementId, FontWeight, IntoElement, Pixels,
    Rgba, Styled, point, px, rgb,
};
use shellune_core::{SessionFailure, SessionKind, SessionState, TabAccent, TransferState};

/// One colour of the interface: its value in the dark palette and in the light one.
///
/// Views hold tokens, never resolved colours; [`swatch`] resolves one in the palette the
/// window is being drawn in.
///
/// Most tokens are opaque. The interaction fills ([`palette::SURFACE_HOVER`],
/// [`palette::SURFACE_SELECTED`], [`palette::SURFACE_PRESSED`]) are a veil: white or
/// black at a few percent, laid over whatever layer the element is on, so a hovered
/// row lifts off a panel, a menu and a dialog alike, and a tag on a chosen row is one
/// step lighter again instead of vanishing into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token {
    dark: u32,
    light: u32,
    /// The opacity in each palette, in percent; 100 for an opaque token.
    dark_alpha: u8,
    light_alpha: u8,
}

impl Token {
    /// A token from its dark and its light value.
    #[must_use]
    pub const fn new(dark: u32, light: u32) -> Self {
        Self {
            dark,
            light,
            dark_alpha: 100,
            light_alpha: 100,
        }
    }

    /// A see-through token: an ink and its opacity in percent, in each palette.
    #[must_use]
    pub const fn veil(dark: (u32, u8), light: (u32, u8)) -> Self {
        Self {
            dark: dark.0,
            light: light.0,
            dark_alpha: dark.1,
            light_alpha: light.1,
        }
    }

    /// The 24-bit sRGB value in the dark palette (a veil's ink, without its opacity).
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn dark(self) -> u32 {
        self.dark
    }

    /// The 24-bit sRGB value in the light palette (a veil's ink, without its opacity).
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn light(self) -> u32 {
        self.light
    }

    /// The value in one palette (a veil's ink, without its opacity).
    #[must_use]
    pub const fn value(self, appearance: Appearance) -> u32 {
        match appearance {
            Appearance::Dark => self.dark,
            Appearance::Light => self.light,
        }
    }

    /// The opacity in one palette, from 0 to 1.
    #[must_use]
    pub fn alpha(self, appearance: Appearance) -> f32 {
        f32::from(match appearance {
            Appearance::Dark => self.dark_alpha,
            Appearance::Light => self.light_alpha,
        }) / 100.0
    }

    /// Whether the token hides what is under it in both palettes.
    #[must_use]
    pub const fn is_opaque(self) -> bool {
        self.dark_alpha == 100 && self.light_alpha == 100
    }

    /// The opaque colour this token gives laid over `under`, in each palette: what a
    /// veil looks like on a given layer. An opaque token is itself; a veil under it is
    /// first laid on the window's floor.
    #[must_use]
    pub fn over(self, under: Token) -> Token {
        fn blend(top: u32, alpha: u8, under: u32) -> u32 {
            let alpha = f64::from(alpha) / 100.0;
            let channel = |shift: u32| {
                let top = f64::from((top >> shift) & 0xff);
                let under = f64::from((under >> shift) & 0xff);
                // A rounded blend of two bytes is a byte.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let mixed = (top * alpha + under * (1.0 - alpha)).round() as u32;
                mixed
            };
            (channel(16) << 16) | (channel(8) << 8) | channel(0)
        }
        let under = if under.is_opaque() {
            under
        } else {
            under.over(palette::CANVAS)
        };
        Token::new(
            blend(self.dark, self.dark_alpha, under.dark),
            blend(self.light, self.light_alpha, under.light),
        )
    }
}

impl std::fmt::LowerHex for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_opaque() {
            write!(f, "{:06x}/{:06x}", self.dark, self.light)
        } else {
            write!(
                f,
                "{:06x}@{}%/{:06x}@{}%",
                self.dark, self.dark_alpha, self.light, self.light_alpha
            )
        }
    }
}

/// The dark palette: near-black graphite with one fresh azure accent.
///
/// The surfaces are a neutral graphite ramp - canvas, panel, raised, dialog - a step
/// deeper than a grey slate, so text and the accent stand out and the layers still read
/// apart. The floor stays off pitch black to reduce halation during long sessions. The
/// interaction fills are white veils (hover 5%, selected 8%, pressed 10%) that lie over
/// whichever layer they are drawn on; the hairlines are white over the panel (border 7%,
/// strong border 12%), written here as the opaque colour that blend gives. A dark
/// palette tells its layers apart by lightness and edge; the shadows are soft.
pub mod dark {
    /// The window's floor: behind the content area and around the terminal. It is the
    /// terminal's own background, a step deeper than the panels, so the sidebar and the
    /// title bar read as a layer above the list and the terminal.
    pub const CANVAS: u32 = 0x0e1014;
    /// The title bar, the tab strip, the sidebar and the status bar: the panel layer.
    pub const CHROME: u32 = 0x16181d;
    /// Panels, inputs, rows and cards.
    pub const SURFACE: u32 = 0x16181d;
    /// A card or a resting control laid on the page: the panel layer in the dark.
    pub const CARD: u32 = 0x16181d;
    /// Things that float over content: menus, popovers, tooltips and toasts.
    pub const RAISED: u32 = 0x1d2026;
    /// Dialogs, the front-most layer.
    pub const OVERLAY: u32 = 0x22252c;
    /// White at 5%, over whatever layer it is on.
    pub const SURFACE_HOVER: (u32, u8) = (0xffffff, 5);
    /// White at 8%.
    pub const SURFACE_SELECTED: (u32, u8) = (0xffffff, 8);
    /// White at 10%.
    pub const SURFACE_PRESSED: (u32, u8) = (0xffffff, 10);
    /// White 7% over the panel.
    pub const BORDER: u32 = 0x26282d;
    /// White 12% over the panel.
    pub const BORDER_STRONG: u32 = 0x323438;
    /// The faintest hairline: white at about 3% over the panel.
    pub const BORDER_SUBTLE: u32 = 0x1e2025;
    /// Below the panel, above the floor: code and read-only previews.
    pub const SURFACE_SUNKEN: u32 = 0x121418;
    pub const SEGMENT_TRACK: u32 = 0x0f1115;
    pub const SEGMENT_THUMB: u32 = 0x2b2e36;
    pub const TEXT_PRIMARY: u32 = 0xeff1f5;
    pub const TEXT_SECONDARY: u32 = 0xcfd3da;
    pub const TEXT_MUTED: u32 = 0xb3b8c1;
    /// The hint inside an empty field: a step below muted, so a hint is never read as
    /// a value that was typed.
    pub const TEXT_PLACEHOLDER: u32 = 0x777c85;
    pub const ACCENT: u32 = 0x7aa7ff;
    pub const ACCENT_HOVER: u32 = 0x8fb5ff;
    pub const ACCENT_PRESSED: u32 = 0x6a9af5;
    pub const ON_ACCENT: u32 = 0x0b0d12;
    /// The accent 20% over the panel.
    pub const ACCENT_TINT: u32 = 0x2a354a;
    pub const ACCENT_ON_TINT: u32 = 0xc7d9ff;
    pub const POSITIVE: u32 = 0x6fd3a0;
    pub const WARNING: u32 = 0xe6bb69;
    pub const DANGER: u32 = 0xfaa59f;
    pub const INFO: u32 = 0x86bdf8;
    pub const PLANNED: u32 = 0xb3b8c1;
    /// Each status colour 14% over the panel.
    pub const POSITIVE_TINT: u32 = 0x22322f;
    pub const WARNING_TINT: u32 = 0x332f28;
    pub const DANGER_TINT: u32 = 0x362a2d;
    pub const INFO_TINT: u32 = 0x252f3c;
    pub const DANGER_SOLID: u32 = 0xc42b1c;
    pub const ON_DANGER: u32 = 0xf7f8fa;
    pub const TRACK_OFF: u32 = 0x555b66;
    pub const TRACK_OFF_HOVER: u32 = 0x626873;
    pub const TRACK_ON: u32 = 0x3f73e0;
    pub const TRACK_ON_HOVER: u32 = 0x4b7fea;
    pub const KNOB: u32 = 0xf2f4f8;
    pub const FOCUS_RING: u32 = 0x8fb5ff;
    pub const DISABLED_SURFACE: u32 = 0x1b1d23;
    pub const DISABLED_TEXT: u32 = 0x878c95;
    pub const LOADING_TRACK: u32 = 0x2a2d35;
    pub const LOADING_FILL: u32 = 0x7aa7ff;
    pub const SCRIM: u32 = 0x000000;
    pub const SHADOW: u32 = 0x000000;
    /// The terminal's selection: the accent 32% over the terminal's background.
    pub const SELECTION: u32 = 0x31405f;
    /// Syntax highlighting tokens for Markdown code blocks (WCAG AA >= 4.5 on canvas/surface).
    pub const SYNTAX_KEYWORD: u32 = 0xc5a8fa;
    pub const SYNTAX_STRING: u32 = 0x6fd3a0;
    pub const SYNTAX_COMMENT: u32 = 0xb3b8c1;
    pub const SYNTAX_NUMBER: u32 = 0xe6bb69;
    pub const SYNTAX_VARIABLE: u32 = 0x7aa7ff;
    pub const SYNTAX_KEY: u32 = 0x67d4dc;
    pub const SYNTAX_FLAG: u32 = 0xf5a97f;
    /// The ink of a host tile's letters or system mark, one hue every 30 degrees,
    /// built in OKLCH at one lightness and a low chroma (L 0.80, C 0.085). The tile
    /// itself stays neutral; only the mark carries the hue, so a list is told apart
    /// at a glance without a column of coloured blocks.
    pub const HOST_INKS: [u32; 12] = [
        0x9ebff5, 0x82c8ea, 0x77cfd3, 0x80d0bb, 0x96cea1, 0xb1c88b, 0xcfbe7e, 0xe1b581, 0xedad90,
        0xf0a8a7, 0xe8a8c5, 0xd3aee4,
    ];
    /// The tab identity colours, built in OKLCH at one lightness and chroma (L 0.78,
    /// C 0.12) six hues apart, so each is told from the others at a glance and none
    /// is louder than the rest.
    pub const TAB_ACCENTS: [u32; 6] = [0x87b9ff, 0xc3a5f9, 0x3bcfcf, 0xa1c670, 0xee97c9, 0xf4a16d];
}

/// The light palette: bright cool-neutral paper with graphite text and a clear azure accent.
///
/// The floor is near-white paper, the panels one step quieter cool grey and anything that
/// floats is crisp white; the interaction fills are black veils (hover 4%, selected 6%,
/// pressed 8%) over whichever layer they are on, and the hairlines are black over the
/// panel (border 8%, strong border 14%).
pub mod light {
    pub const CANVAS: u32 = 0xfdfdfe;
    pub const CHROME: u32 = 0xf3f4f6;
    pub const SURFACE: u32 = 0xf3f4f6;
    /// Cards and resting controls are white sheets on light paper, not grey slabs.
    pub const CARD: u32 = 0xffffff;
    pub const RAISED: u32 = 0xffffff;
    pub const OVERLAY: u32 = 0xffffff;
    pub const SURFACE_HOVER: (u32, u8) = (0x000000, 4);
    pub const SURFACE_SELECTED: (u32, u8) = (0x000000, 6);
    pub const SURFACE_PRESSED: (u32, u8) = (0x000000, 8);
    pub const BORDER: u32 = 0xe0e0e2;
    pub const BORDER_STRONG: u32 = 0xd1d2d4;
    pub const BORDER_SUBTLE: u32 = 0xebecee;
    pub const SURFACE_SUNKEN: u32 = 0xf5f6f8;
    pub const SEGMENT_TRACK: u32 = 0xe7e8eb;
    pub const SEGMENT_THUMB: u32 = 0xffffff;
    pub const TEXT_PRIMARY: u32 = 0x14171c;
    pub const TEXT_SECONDARY: u32 = 0x3d424b;
    pub const TEXT_MUTED: u32 = 0x5c606a;
    pub const TEXT_PLACEHOLDER: u32 = 0x81868f;
    pub const ACCENT: u32 = 0x1e5ad9;
    pub const ACCENT_HOVER: u32 = 0x1a51c8;
    pub const ACCENT_PRESSED: u32 = 0x1747b0;
    pub const ON_ACCENT: u32 = 0xffffff;
    /// The accent 12% over white.
    pub const ACCENT_TINT: u32 = 0xe4ebfa;
    pub const ACCENT_ON_TINT: u32 = 0x1747b0;
    pub const POSITIVE: u32 = 0x136c41;
    pub const WARNING: u32 = 0x7f5200;
    pub const DANGER: u32 = 0xb42a34;
    pub const INFO: u32 = 0x1c5dac;
    pub const PLANNED: u32 = 0x555b64;
    /// Each status colour 10% over white.
    pub const POSITIVE_TINT: u32 = 0xe7f0ec;
    // ADR-1 (UI/UX redesign): the light warning and danger tints are cool, nearly
    // neutral washes. A whole block in a warm beige or pink read as an alarm; the tone
    // is carried by its bar, icon and text, and the tint only lifts the block off.
    pub const WARNING_TINT: u32 = 0xf1f2f5;
    pub const DANGER_TINT: u32 = 0xf4f2f5;
    pub const INFO_TINT: u32 = 0xe8eff7;
    pub const DANGER_SOLID: u32 = 0xc42b1c;
    pub const ON_DANGER: u32 = 0xffffff;
    pub const TRACK_OFF: u32 = 0x848a93;
    pub const TRACK_OFF_HOVER: u32 = 0x757b84;
    pub const TRACK_ON: u32 = 0x1e5ad9;
    pub const TRACK_ON_HOVER: u32 = 0x1a51c8;
    pub const KNOB: u32 = 0xffffff;
    pub const FOCUS_RING: u32 = 0x1a51c8;
    pub const DISABLED_SURFACE: u32 = 0xeceef1;
    pub const DISABLED_TEXT: u32 = 0x747982;
    pub const LOADING_TRACK: u32 = 0xe1e4e9;
    pub const LOADING_FILL: u32 = 0x1e5ad9;
    pub const SCRIM: u32 = 0x111318;
    pub const SHADOW: u32 = 0x000000;
    /// The terminal's selection: the accent 22% over the light terminal's background.
    pub const SELECTION: u32 = 0xccd9f6;
    /// Syntax highlighting tokens for Markdown code blocks (WCAG AA >= 4.5 on canvas/surface).
    pub const SYNTAX_KEYWORD: u32 = 0x6d28d9;
    pub const SYNTAX_STRING: u32 = 0x136c41;
    pub const SYNTAX_COMMENT: u32 = 0x5c606a;
    pub const SYNTAX_NUMBER: u32 = 0x7f5200;
    pub const SYNTAX_VARIABLE: u32 = 0x1e5ad9;
    pub const SYNTAX_KEY: u32 = 0x0e6471;
    pub const SYNTAX_FLAG: u32 = 0x9f2c3f;
    /// The same twelve hues as the dark inks, deep enough for light paper
    /// (L 0.47, C 0.11).
    pub const HOST_INKS: [u32; 12] = [
        0x345a98, 0x00658c, 0x006c73, 0x006e57, 0x206b38, 0x4d6510, 0x6e5900, 0x814d00, 0x8c431f,
        0x8e3d40, 0x873e63, 0x724685,
    ];
    /// The same six hues, deep enough for light paper (L 0.56, C 0.15).
    pub const TAB_ACCENTS: [u32; 6] = [0x3673cb, 0x835cbe, 0x008d90, 0x5a8400, 0xaf4a88, 0xb65500];

    /// The terminal's default colours and its 16 ANSI colours on light paper.
    ///
    /// The same hues as the dark table, built in OKLCH at one lightness band dark enough
    /// to read at 4.5:1 on the paper; on light paper "bright" is the same hue a step
    /// deeper, the emphasis a light theme can give. The background is the window's
    /// canvas, as it is in the dark palette.
    ///
    /// Keyed by the dark values of `shellune_terminal::palette`; a colour a program
    /// set itself (256-colour or true colour) is drawn as it asked.
    pub const TERMINAL: &[(u32, u32)] = &[
        (0xdde0e5, 0x272b34), // foreground
        (0x0e1014, 0xfdfdfe), // background
        (0x8eb8fe, 0x1e5ad9), // cursor
        (0x353941, 0x393d46), // black
        (0xf89892, 0xba3538), // red
        (0x6bc987, 0x137d41), // green
        (0xe1b856, 0x996103), // yellow
        (0x86b4f8, 0x1c65c8), // blue
        (0xd8a0e4, 0x9240a4), // magenta
        (0x59c4d4, 0x067a87), // cyan
        (0xbabec4, 0xd3d6db), // white
        (0x9499a3, 0x737882), // bright black
        (0xfea6a0, 0x9b1c24), // bright red
        (0x71e194, 0x016430), // bright green
        (0xfbcc5a, 0x7a4d04), // bright yellow
        (0x96c0fe, 0x024da9), // bright blue
        (0xe7a1f7, 0x772a88), // bright magenta
        (0x52ddf0, 0x01616b), // bright cyan
        (0xf0f2f5, 0xeef0f3), // bright white
    ];
}

/// The colour tokens views paint with.
///
/// Token v2 (ADR-1): a neutral grey ramp in both palettes and exactly one chromatic
/// identity colour, the periwinkle accent, for the current object, the one primary
/// action and focus. Nothing else in the regular interface is saturated; the status
/// colours are low-chroma and only appear where a state is being stated.
pub mod palette {
    use super::{Token, dark, light};

    macro_rules! tokens {
        ($($(#[$doc:meta])* $name:ident;)*) => {
            $($(#[$doc])* pub const $name: Token = Token::new(dark::$name, light::$name);)*
        };
    }

    tokens! {
        /// The window's floor: the content area and the frame around the terminal.
        CANVAS;
        /// The chrome: the title bar, the tab strip, the sidebar and the status bar.
        /// It is the panel layer, the same value as [`SURFACE`].
        CHROME;
        /// The panel layer: sidebars, inputs, rows and cards.
        SURFACE;
        /// A card, a settings group, a list panel or a resting secondary control laid
        /// on the page: the panel layer in the dark, a white sheet in the light.
        CARD;
        /// Things that float over content: menus, popovers, tooltips, toasts.
        RAISED;
        /// Dialogs: the front-most surface, drawn over the scrim.
        OVERLAY;
        /// The weak hairline between regions and around cards.
        BORDER;
        /// The strong edge of controls, floating layers and an element under the pointer.
        BORDER_STRONG;
        /// The faintest hairline: between the rows of one settings group or the parts of
        /// one card, where [`BORDER`] would draw a box inside a box.
        BORDER_SUBTLE;
        /// The sunken well read-only text sits in: code, a configuration preview, a
        /// diagnostic. A step below the panel, so it reads as content, not a control.
        SURFACE_SUNKEN;
        /// The sunken track a segmented control's options sit in.
        SEGMENT_TRACK;
        /// The raised thumb under the chosen option of a segmented control.
        SEGMENT_THUMB;
        /// Primary text: titles and the current object.
        TEXT_PRIMARY;
        /// Secondary text: body copy and list metadata.
        TEXT_SECONDARY;
        /// Muted text: hints, counts and the status bar. It keeps the body floor on the
        /// pressed surface too, not just on the resting ones.
        TEXT_MUTED;
        /// The hint an empty field shows in place of its value. It is deliberately a
        /// step below [`TEXT_MUTED`] so a hint ("root", "22") is never mistaken for a
        /// value the user typed; it keeps the graphic floor on every resting layer.
        TEXT_PLACEHOLDER;
        /// The selected destination and the primary action.
        ACCENT;
        /// A solid primary button under the pointer.
        ACCENT_HOVER;
        /// A pressed primary button: one step down, so a press sinks.
        ACCENT_PRESSED;
        /// Text on a solid [`ACCENT`] fill.
        ON_ACCENT;
        /// A soft accent fill.
        ACCENT_TINT;
        /// Text and icons on [`ACCENT_TINT`].
        ACCENT_ON_TINT;
        /// Live and completed status; also its text on [`POSITIVE_TINT`].
        POSITIVE;
        /// Waiting, verifying or in-progress status.
        WARNING;
        /// Failed, rejected or unavailable status.
        DANGER;
        /// Neutral information that still wants attention.
        INFO;
        /// Planned-but-not-shipped status; deliberately desaturated.
        PLANNED;
        /// The tint behind a positive chip or banner.
        POSITIVE_TINT;
        /// The tint behind a warning chip or banner.
        WARNING_TINT;
        /// The tint behind a danger chip, banner or destructive button.
        DANGER_TINT;
        /// The tint behind an information banner.
        INFO_TINT;
        /// A solid destructive fill, such as the window's close button under the
        /// pointer.
        DANGER_SOLID;
        /// Text and icons on [`DANGER_SOLID`].
        ON_DANGER;
        /// The track of a switch that is off. The knob keeps the graphic floor on it.
        TRACK_OFF;
        /// [`TRACK_OFF`] under the pointer.
        TRACK_OFF_HOVER;
        /// The track of a switch that is on: the accent's hue, deep enough in the dark
        /// that the light knob keeps the graphic floor on it.
        TRACK_ON;
        /// [`TRACK_ON`] under the pointer.
        TRACK_ON_HOVER;
        /// The knob of a switch, in either state.
        KNOB;
        /// The ring around the control the keyboard is on. Always drawn together with a
        /// thicker edge, never instead of one.
        FOCUS_RING;
        /// A control that cannot be used right now.
        DISABLED_SURFACE;
        /// Text on [`DISABLED_SURFACE`]; it keeps the graphic floor.
        DISABLED_TEXT;
        /// The groove a progress bar or an in-flight indicator travels in.
        LOADING_TRACK;
        /// The progress itself.
        LOADING_FILL;
        /// What a dialog lays over the page beneath it, at [`super::scrim_alpha`].
        SCRIM;
        /// The ink of an elevation shadow.
        SHADOW;
        /// The terminal's selected cells, derived from the accent. It is resolved in the
        /// terminal's own palette, which may differ from the window's.
        SELECTION;
        /// Markdown code-block syntax token: keywords.
        SYNTAX_KEYWORD;
        /// Markdown code-block syntax token: string literals.
        SYNTAX_STRING;
        /// Markdown code-block syntax token: comments.
        SYNTAX_COMMENT;
        /// Markdown code-block syntax token: numeric literals.
        SYNTAX_NUMBER;
        /// Markdown code-block syntax token: variables and template placeholders.
        SYNTAX_VARIABLE;
        /// Markdown code-block syntax token: config/object keys and directives.
        SYNTAX_KEY;
        /// Markdown code-block syntax token: CLI flags and options.
        SYNTAX_FLAG;
    }

    /// A surface under the pointer: a veil over whatever layer it is on.
    pub const SURFACE_HOVER: Token = Token::veil(dark::SURFACE_HOVER, light::SURFACE_HOVER);
    /// The selected navigation entry, tab, row or choice; also the quiet fill of a tag
    /// or a neutral chip. A veil, so a tag on a chosen row still stands out.
    pub const SURFACE_SELECTED: Token =
        Token::veil(dark::SURFACE_SELECTED, light::SURFACE_SELECTED);
    /// A control under the pressed pointer, one step past selected. A veil.
    pub const SURFACE_PRESSED: Token = Token::veil(dark::SURFACE_PRESSED, light::SURFACE_PRESSED);

    /// The inks of host tiles' marks: one per hue, chosen by the record's name.
    pub const HOST_INKS: [Token; 12] = {
        let mut inks = [CANVAS; 12];
        let mut index = 0;
        while index < 12 {
            inks[index] = Token::new(dark::HOST_INKS[index], light::HOST_INKS[index]);
            index += 1;
        }
        inks
    };

    /// Tab identity colours, in `TabAccent::ALL` order: iris, violet, teal, lime,
    /// orchid, clay.
    ///
    /// They are deliberately not the status hues: green, amber and red keep meaning
    /// "connected", "waiting" and "failed", and a tab colour must never be read as one
    /// of those.
    pub const TAB_ACCENTS: [Token; 6] = {
        let mut accents = [CANVAS; 6];
        let mut index = 0;
        while index < 6 {
            accents[index] = Token::new(dark::TAB_ACCENTS[index], light::TAB_ACCENTS[index]);
            index += 1;
        }
        accents
    };
}

/// The token a tab's distinguishing colour is drawn with.
///
/// The colour is an identity aid, never a status: a tab keeps its status dot, its
/// state word and its target whatever colour the user gives it.
#[must_use]
pub fn tab_accent_token(accent: TabAccent) -> Token {
    let index = TabAccent::ALL
        .iter()
        .position(|candidate| *candidate == accent)
        .unwrap_or(0);
    palette::TAB_ACCENTS[index]
}

/// The colour a tab's distinguishing mark is drawn in, in the current palette.
#[must_use]
pub fn tab_accent_color(accent: TabAccent) -> Rgba {
    swatch(tab_accent_token(accent))
}

/// What the pointer is doing to a control, for the states that answer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwatchState {
    /// Nothing points at the control.
    Resting,
    /// The pointer is on it.
    Hovered,
    /// It is being pressed.
    Pressed,
}

/// The two surfaces one colour swatch draws, as palette tokens.
///
/// The values are tokens rather than resolved colours, so the same face is checked
/// in both palettes without a window in the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwatchFace {
    /// The fill behind the colour, when this state paints one.
    pub fill: Option<Token>,
    /// The ring around the colour, when this state draws one.
    pub ring: Option<Token>,
}

impl SwatchFace {
    /// The fill in the palette being drawn.
    #[must_use]
    pub fn fill_color(self) -> Rgba {
        self.fill.map_or_else(clear, swatch)
    }

    /// The ring in the palette being drawn.
    #[must_use]
    pub fn ring_color(self) -> Rgba {
        self.ring.map_or_else(clear, swatch)
    }
}

/// The face of a tab-colour swatch.
///
/// A swatch answers the pointer the way the buttons beside it do: a `SURFACE_HOVER`
/// fill with a `BORDER_STRONG` ring under the pointer, and one step further to
/// `SURFACE_SELECTED` with the accent ring while it is pressed. The chosen colour
/// keeps its `TEXT_PRIMARY` ring in every state, so the row still says which colour
/// is set while the pointer rests on another one. Neither value is a status: the ring
/// marks a choice and the fill marks the pointer, never the session.
#[must_use]
pub fn accent_swatch_face(chosen: bool, state: SwatchState) -> SwatchFace {
    let ring_when_chosen = chosen.then_some(palette::TEXT_PRIMARY);
    match state {
        SwatchState::Resting => SwatchFace {
            fill: None,
            ring: ring_when_chosen,
        },
        SwatchState::Hovered => SwatchFace {
            fill: Some(palette::SURFACE_HOVER),
            ring: Some(ring_when_chosen.unwrap_or(palette::BORDER_STRONG)),
        },
        SwatchState::Pressed => SwatchFace {
            fill: Some(palette::SURFACE_SELECTED),
            ring: Some(ring_when_chosen.unwrap_or(palette::ACCENT)),
        },
    }
}

/// Spacing scale in logical pixels before zoom is applied: 2, 4, 6, 8, 12, 16, 20, 24
/// and 32, a 4px grid with two half steps for the tightest gaps.
pub mod spacing {
    /// 2px — between stacked lines of one item, a mark and its edge.
    pub const HALF: f32 = 2.0;
    /// 4px — icon to label.
    pub const HAIRLINE: f32 = 4.0;
    /// 6px — inside a chip or a compact control.
    pub const NARROW: f32 = 6.0;
    /// 8px — between controls of one group.
    pub const TIGHT: f32 = 8.0;
    /// 12px — inside a row.
    pub const SNUG: f32 = 12.0;
    /// 16px — panel padding.
    pub const BASE: f32 = 16.0;
    /// 20px — inside a dialog or a status card.
    pub const WIDE: f32 = 20.0;
    /// 24px — between panels.
    pub const LOOSE: f32 = 24.0;
    /// 32px — around a page's content and an empty state.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const SPACIOUS: f32 = 32.0;
}

/// Corner radii in logical pixels: 6, 10, 14 and 18.
///
/// The radius grows with the object: the smaller a thing is, the tighter its corner, so
/// a chip inside a card does not look rounder than the card. The redesign (ADR-1)
/// raised controls, cards and dialogs one step for a softer, more current edge.
pub mod radius {
    /// Tags, badges, keycaps and checkboxes.
    pub const SMALL: f32 = 6.0;
    /// Buttons, inputs, rows and menu entries.
    pub const MEDIUM: f32 = 10.0;
    /// Cards, menus, toasts, tooltips and the terminal frame.
    pub const LARGE: f32 = 14.0;
    /// Dialogs, the command palette and the splash mark.
    pub const XLARGE: f32 = 18.0;
}

/// Type scale in logical pixels: 12, 14, 15, 17, 24 and 32.
///
/// Body copy is 14: at 13 the Chinese interface read cramped next to its own Latin
/// addresses, and the step from body to a page title was too small to give a page a
/// head. The titles step clearly away from the body so a page has a hierarchy.
pub mod type_scale {
    /// Captions: hints, metadata, the status bar and shortcut hints.
    pub const CAPTION: f32 = 12.0;
    /// Body copy, list rows and every control's label.
    pub const BODY: f32 = 14.0;
    /// Emphasised body: a card's or a banner's headline.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub const EMPHASIS: f32 = 15.0;
    /// A small heading: a panel or a dialog title.
    pub const TITLE: f32 = 17.0;
    /// A page title.
    pub const HEADING: f32 = 24.0;
    /// The brand: the welcome and the splash.
    pub const HERO: f32 = 32.0;
}

/// The three weights the interface uses.
///
/// Regular for reading, medium for labels and controls, semibold for titles. Bold is not
/// used: at interface sizes it smears more than it stresses.
pub mod weight {
    use gpui::FontWeight;

    /// Body copy.
    pub const NORMAL: FontWeight = FontWeight::NORMAL;
    /// Button labels, chips, list names and the current tab.
    pub const MEDIUM: FontWeight = FontWeight::MEDIUM;
    /// Titles and headings.
    pub const SEMIBOLD: FontWeight = FontWeight::SEMIBOLD;
}

/// Resolves a token in the palette the window is being drawn in.
///
/// Views never call `rgb` with a literal; this is the one place a token turns into a
/// colour.
pub fn swatch(token: Token) -> Rgba {
    let appearance = appearance();
    Rgba {
        a: token.alpha(appearance),
        ..rgb(token.value(appearance))
    }
}

/// Resolves a veil laid over `under` as one opaque colour, for an element that must
/// hide what is beneath it (an input method's composition over terminal text) and
/// still wear an interaction fill.
pub fn swatch_over(token: Token, under: Token) -> Rgba {
    swatch(token.over(under))
}

/// Which palette the window is drawn in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    /// The dark palette: the tokens' own values.
    #[default]
    Dark,
    /// The light palette: the tokens' light values, chosen for a light window.
    Light,
}

/// What the user chose for the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Follow the operating system's light or dark setting.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// Whether short interface motion is played.
///
/// The user's preference is one input; the operating system's "reduce motion"
/// setting is the other. GPUI 0.2.2 does not report the system setting, so the shell
/// reads it itself ([`system_reduces_motion`]) and draws with
/// [`Motion::with_system`]: motion is reduced when either one asks for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Motion {
    /// Play short, skippable feedback such as a loading dot fading in.
    #[default]
    Full,
    /// Skip that motion. Status text, colour and available actions stay.
    Reduced,
}

impl Motion {
    /// A small state change: a dot fading in, a chip appearing. 120 ms.
    pub const FAST: Duration = Duration::from_millis(120);
    /// An object entering: a menu, a toast, a card. 200 ms.
    pub const BASE: Duration = Duration::from_millis(200);
    /// A large surface entering: a dialog, the splash. 300 ms.
    pub const SLOW: Duration = Duration::from_millis(300);
    /// One beat of an in-flight indicator that keeps pulsing while work runs. 900 ms.
    pub const PULSE: Duration = Duration::from_millis(900);

    /// The motion a window draws with, given whether the system asks for less.
    ///
    /// Reduced wins: the system setting can only take motion away, never add it back
    /// against the user's own choice.
    #[must_use]
    pub fn with_system(self, system_reduces: bool) -> Self {
        if system_reduces { Self::Reduced } else { self }
    }

    /// Whether a short animation may run.
    #[must_use]
    pub fn allows_animation(self) -> bool {
        matches!(self, Self::Full)
    }

    /// The other setting.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Full => Self::Reduced,
            Self::Reduced => Self::Full,
        }
    }
}

impl ThemeChoice {
    /// The order the theme control steps through.
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// The next choice in [`ThemeChoice::ALL`].
    #[must_use]
    pub fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|choice| *choice == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    /// The palette to draw in, given whether the system is in dark mode.
    #[must_use]
    pub fn appearance(self, system_dark: bool) -> Appearance {
        match self {
            Self::System if system_dark => Appearance::Dark,
            Self::System | Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }
}

/// The terminal's own palette, which may differ from the window's: many programs
/// are written for a dark terminal, and some people want one in a light window or a
/// dedicated colour theme (R7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalScheme {
    /// The same palette as the window.
    #[default]
    FollowApp,
    /// Always the Shellune dark terminal palette.
    Dark,
    /// Always the Shellune light terminal palette.
    Light,
    /// Catppuccin Mocha (dark).
    CatppuccinMocha,
    /// Catppuccin Latte (light).
    CatppuccinLatte,
    /// Tokyo Night (dark).
    TokyoNight,
    /// Dracula (dark).
    Dracula,
    /// Nord (dark).
    Nord,
    /// Solarized Dark.
    SolarizedDark,
    /// Solarized Light.
    SolarizedLight,
    /// Gruvbox Dark.
    GruvboxDark,
}

/// Concrete RGB slots for a terminal theme palette (24-bit `0xRRGGBB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalThemePalette {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub selection: u32,
    pub ansi: [u32; 16],
}

impl TerminalScheme {
    /// Every choice, in the order the settings show them.
    pub const ALL: [Self; 11] = [
        Self::FollowApp,
        Self::Dark,
        Self::Light,
        Self::CatppuccinMocha,
        Self::CatppuccinLatte,
        Self::TokyoNight,
        Self::Dracula,
        Self::Nord,
        Self::SolarizedDark,
        Self::SolarizedLight,
        Self::GruvboxDark,
    ];

    /// Stable preference identifier stored in `preferences.json` and portable sync.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::FollowApp => "app",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::CatppuccinMocha => "catppuccin_mocha",
            Self::CatppuccinLatte => "catppuccin_latte",
            Self::TokyoNight => "tokyo_night",
            Self::Dracula => "dracula",
            Self::Nord => "nord",
            Self::SolarizedDark => "solarized_dark",
            Self::SolarizedLight => "solarized_light",
            Self::GruvboxDark => "gruvbox_dark",
        }
    }

    /// Parses a stored preference identifier into a [`TerminalScheme`].
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value {
            "app" => Some(Self::FollowApp),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "catppuccin_mocha" => Some(Self::CatppuccinMocha),
            "catppuccin_latte" => Some(Self::CatppuccinLatte),
            "tokyo_night" => Some(Self::TokyoNight),
            "dracula" => Some(Self::Dracula),
            "nord" => Some(Self::Nord),
            "solarized_dark" => Some(Self::SolarizedDark),
            "solarized_light" => Some(Self::SolarizedLight),
            "gruvbox_dark" => Some(Self::GruvboxDark),
            _ => None,
        }
    }

    /// Display name for named built-in themes (theme names are proper nouns across locales).
    #[must_use]
    pub const fn theme_name(self) -> Option<&'static str> {
        match self {
            Self::FollowApp | Self::Dark | Self::Light => None,
            Self::CatppuccinMocha => Some("Catppuccin Mocha"),
            Self::CatppuccinLatte => Some("Catppuccin Latte"),
            Self::TokyoNight => Some("Tokyo Night"),
            Self::Dracula => Some("Dracula"),
            Self::Nord => Some("Nord"),
            Self::SolarizedDark => Some("Solarized Dark"),
            Self::SolarizedLight => Some("Solarized Light"),
            Self::GruvboxDark => Some("Gruvbox Dark"),
        }
    }

    /// The light/dark polarity the terminal chrome uses for this scheme.
    #[must_use]
    pub fn appearance(self, window: Appearance) -> Appearance {
        match self {
            Self::FollowApp => window,
            Self::Light | Self::CatppuccinLatte | Self::SolarizedLight => Appearance::Light,
            Self::Dark
            | Self::CatppuccinMocha
            | Self::TokyoNight
            | Self::Dracula
            | Self::Nord
            | Self::SolarizedDark
            | Self::GruvboxDark => Appearance::Dark,
        }
    }

    /// Concrete terminal RGB palette for this scheme under `window` appearance.
    #[must_use]
    pub fn palette(self, window: Appearance) -> TerminalThemePalette {
        match self {
            Self::FollowApp => match window {
                Appearance::Dark => Self::Dark.palette(window),
                Appearance::Light => Self::Light.palette(window),
            },
            Self::Dark => TerminalThemePalette {
                foreground: 0xdd_e0_e5,
                background: 0x0e_10_14,
                cursor: 0x8e_b8_fe,
                selection: palette::SELECTION.value(Appearance::Dark),
                ansi: [
                    0x35_39_41, 0xf8_98_92, 0x6b_c9_87, 0xe1_b8_56, 0x86_b4_f8, 0xd8_a0_e4,
                    0x59_c4_d4, 0xba_be_c4, 0x94_99_a3, 0xfe_a6_a0, 0x71_e1_94, 0xfb_cc_5a,
                    0x96_c0_fe, 0xe7_a1_f7, 0x52_dd_f0, 0xf0_f2_f5,
                ],
            },
            Self::Light => TerminalThemePalette {
                foreground: 0x27_2b_34,
                background: 0xfd_fd_fe,
                cursor: 0x1e_5a_d9,
                selection: palette::SELECTION.value(Appearance::Light),
                ansi: [
                    0x39_3d_46, 0xba_35_38, 0x13_7d_41, 0x99_61_03, 0x1c_65_c8, 0x92_40_a4,
                    0x06_7a_87, 0xd3_d6_db, 0x73_78_82, 0x9b_1c_24, 0x01_64_30, 0x7a_4d_04,
                    0x02_4d_a9, 0x77_2a_88, 0x01_61_6b, 0xee_f0_f3,
                ],
            },
            Self::CatppuccinMocha => TerminalThemePalette {
                foreground: 0xcd_d6_f4,
                background: 0x1e_1e_2e,
                cursor: 0xf5_e0_dc,
                selection: 0x45_47_5a,
                ansi: [
                    0x45_47_5a, 0xf3_8b_a8, 0xa6_e3_a1, 0xf9_e2_af, 0x89_b4_fa, 0xf5_c2_e7,
                    0x94_e2_d5, 0xba_c2_de, 0x58_5b_70, 0xf3_8b_a8, 0xa6_e3_a1, 0xf9_e2_af,
                    0x89_b4_fa, 0xf5_c2_e7, 0x94_e2_d5, 0xa6_ad_c8,
                ],
            },
            Self::CatppuccinLatte => TerminalThemePalette {
                foreground: 0x4c_4f_69,
                background: 0xef_f1_f5,
                cursor: 0xdc_8a_78,
                selection: 0xcc_d0_da,
                ansi: [
                    0x5c_5f_77, 0xd2_0f_39, 0x40_a0_2b, 0xdf_8e_1d, 0x1e_66_f5, 0xea_76_cb,
                    0x17_92_99, 0xac_b0_be, 0x6c_6f_85, 0xd2_0f_39, 0x40_a0_2b, 0xdf_8e_1d,
                    0x1e_66_f5, 0xea_76_cb, 0x17_92_99, 0xbc_c0_cc,
                ],
            },
            Self::TokyoNight => TerminalThemePalette {
                foreground: 0xc0_ca_f5,
                background: 0x1a_1b_26,
                cursor: 0xc0_ca_f5,
                selection: 0x33_46_7c,
                ansi: [
                    0x15_16_1e, 0xf7_76_8e, 0x9e_ce_6a, 0xe0_af_68, 0x7a_a2_f7, 0xbb_9a_f7,
                    0x7d_cf_ff, 0xa9_b1_d6, 0x41_48_68, 0xf7_76_8e, 0x9e_ce_6a, 0xe0_af_68,
                    0x7a_a2_f7, 0xbb_9a_f7, 0x7d_cf_ff, 0xc0_ca_f5,
                ],
            },
            Self::Dracula => TerminalThemePalette {
                foreground: 0xf8_f8_f2,
                background: 0x28_2a_36,
                cursor: 0xf8_f8_f2,
                selection: 0x44_47_5a,
                ansi: [
                    0x21_22_2c, 0xff_55_55, 0x50_fa_7b, 0xf1_fa_8c, 0xbd_93_f9, 0xff_79_c6,
                    0x8b_e9_fd, 0xf8_f8_f2, 0x62_72_a4, 0xff_6e_6e, 0x69_ff_94, 0xff_ff_a5,
                    0xd6_ac_ff, 0xff_92_df, 0xa4_ff_ff, 0xff_ff_ff,
                ],
            },
            Self::Nord => TerminalThemePalette {
                foreground: 0xd8_de_e9,
                background: 0x2e_34_40,
                cursor: 0xd8_de_e9,
                selection: 0x43_4c_5e,
                ansi: [
                    0x3b_42_52, 0xbf_61_6a, 0xa3_be_8c, 0xeb_cb_8b, 0x81_a1_c1, 0xb4_8e_ad,
                    0x88_c0_d0, 0xe5_e9_f0, 0x4c_56_6a, 0xbf_61_6a, 0xa3_be_8c, 0xeb_cb_8b,
                    0x81_a1_c1, 0xb4_8e_ad, 0x8f_bc_bb, 0xec_ef_f4,
                ],
            },
            Self::SolarizedDark => TerminalThemePalette {
                foreground: 0x83_94_96,
                background: 0x00_2b_36,
                cursor: 0x93_a1_a1,
                selection: 0x07_36_42,
                ansi: [
                    0x07_36_42, 0xdc_32_2f, 0x85_99_00, 0xb5_89_00, 0x26_8b_d2, 0xd3_36_82,
                    0x2a_a1_98, 0xee_e8_d5, 0x58_6e_75, 0xcb4b16, 0x58_6e_75, 0x65_7b_83,
                    0x83_94_96, 0x6c_71_c4, 0x93_a1_a1, 0xfd_f6_e3,
                ],
            },
            Self::SolarizedLight => TerminalThemePalette {
                foreground: 0x65_7b_83,
                background: 0xfd_f6_e3,
                cursor: 0x58_6e_75,
                selection: 0xee_e8_d5,
                ansi: [
                    0x07_36_42, 0xdc_32_2f, 0x85_99_00, 0xb5_89_00, 0x26_8b_d2, 0xd3_36_82,
                    0x2a_a1_98, 0xee_e8_d5, 0x58_6e_75, 0xcb4b16, 0x58_6e_75, 0x65_7b_83,
                    0x83_94_96, 0x6c_71_c4, 0x93_a1_a1, 0xfd_f6_e3,
                ],
            },
            Self::GruvboxDark => TerminalThemePalette {
                foreground: 0xeb_db_b2,
                background: 0x28_28_28,
                cursor: 0xeb_db_b2,
                selection: 0x50_49_45,
                ansi: [
                    0x28_28_28, 0xcc_24_1d, 0x98_97_1a, 0xd7_99_21, 0x45_85_88, 0xb1_62_86,
                    0x68_9d_6a, 0xa8_99_84, 0x92_83_74, 0xfb_49_34, 0xb8_bb_26, 0xfa_bd_2f,
                    0x83_a5_98, 0xd3_86_9b, 0x8e_c0_7c, 0xeb_db_b2,
                ],
            },
        }
    }
}

thread_local! {
    /// The palette the window is being drawn in; per thread, so tests that each run a
    /// window on their own thread never see another test's choice.
    static APPEARANCE: std::cell::Cell<Appearance> = const { std::cell::Cell::new(Appearance::Dark) };
    /// The palette the terminal grid is drawn in.
    static TERMINAL_APPEARANCE: std::cell::Cell<Appearance> = const { std::cell::Cell::new(Appearance::Dark) };
    /// The active terminal colour theme (may be a named palette beyond Dark/Light).
    static TERMINAL_SCHEME: std::cell::Cell<TerminalScheme> = const { std::cell::Cell::new(TerminalScheme::FollowApp) };
    /// The motion of the window being drawn: the user's preference combined with the
    /// system's reduce-motion setting.
    static MOTION: std::cell::Cell<Motion> = const { std::cell::Cell::new(Motion::Full) };
    /// The text size of the window being drawn.
    static ZOOM: std::cell::Cell<Zoom> = const { std::cell::Cell::new(Zoom::Regular) };
    /// The effective interface density of the window being drawn.
    static DENSITY: std::cell::Cell<EffectiveDensity> = const { std::cell::Cell::new(EffectiveDensity::Regular) };
}

/// The palette the window is drawn in now.
#[must_use]
pub fn appearance() -> Appearance {
    APPEARANCE.with(std::cell::Cell::get)
}

/// Sets the palette the next draws use; the window calls it before drawing.
pub fn set_appearance(appearance: Appearance) {
    APPEARANCE.with(|current| current.set(appearance));
}

/// The palette the terminal grid is drawn in now.
#[must_use]
pub fn terminal_appearance() -> Appearance {
    TERMINAL_APPEARANCE.with(std::cell::Cell::get)
}

/// The active terminal theme scheme for this thread.
#[must_use]
pub fn terminal_scheme() -> TerminalScheme {
    TERMINAL_SCHEME.with(std::cell::Cell::get)
}

/// Sets both the terminal colour scheme and derived appearance for drawing.
pub fn set_terminal_scheme(scheme: TerminalScheme, window: Appearance) {
    TERMINAL_APPEARANCE.with(|current| current.set(scheme.appearance(window)));
    TERMINAL_SCHEME.with(|current| current.set(scheme));
}

/// Active terminal colour palette for the current draw pass.
#[must_use]
pub fn terminal_palette_now() -> TerminalThemePalette {
    let scheme = terminal_scheme();
    let app_appearance = match scheme {
        TerminalScheme::FollowApp => terminal_appearance(),
        _ => appearance(),
    };
    scheme.palette(app_appearance)
}

/// Whether the window being drawn may play short motion.
#[must_use]
pub fn motion_allowed() -> bool {
    MOTION.with(|current| current.get().allows_animation())
}

/// Sets the motion the next draws use; the window passes its preference already
/// combined with the system setting ([`Motion::with_system`]).
pub fn set_motion(motion: Motion) {
    MOTION.with(|current| current.set(motion));
}

/// Whether reading the system's reduce-motion setting may block for a while.
///
/// On Linux the setting lives in the desktop's settings store, which is read through
/// a helper program; the window asks off the main thread there. Windows and macOS
/// answer from memory, so the window asks inline and its first frame is already right.
pub const SYSTEM_MOTION_QUERY_BLOCKS: bool = cfg!(all(unix, not(target_os = "macos"), not(test)));

/// Whether the operating system asks applications to reduce motion.
///
/// * Windows: "Animation effects" is off (`SPI_GETCLIENTAREAANIMATION`).
/// * macOS: Accessibility > Display > Reduce motion
///   (`NSWorkspace.accessibilityDisplayShouldReduceMotion`).
/// * Linux and other Unix desktops: GNOME's `enable-animations` is false, or KDE's
///   animation speed is set to instant (`AnimationDurationFactor=0`).
///
/// A setting that cannot be read counts as "not asked": the user's own preference
/// still applies. Tests read a per-thread stand-in instead of the machine they run on,
/// so a developer's system setting never changes what a test sees.
#[must_use]
pub fn system_reduces_motion() -> bool {
    #[cfg(test)]
    {
        FAKE_SYSTEM_REDUCES_MOTION.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        system_motion::reduces_motion()
    }
}

#[cfg(test)]
thread_local! {
    /// What [`system_reduces_motion`] answers in a test on this thread.
    static FAKE_SYSTEM_REDUCES_MOTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes [`system_reduces_motion`] answer `reduces` on this test thread.
#[cfg(test)]
pub fn fake_system_reduces_motion(reduces: bool) {
    FAKE_SYSTEM_REDUCES_MOTION.with(|current| current.set(reduces));
}

/// The platform reads behind [`system_reduces_motion`].
#[cfg(not(test))]
mod system_motion {
    #[cfg(windows)]
    pub fn reduces_motion() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut animate: windows_sys::core::BOOL = 1;
        // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL through the pointer, which
        // points at a live BOOL for the duration of the call.
        let read = unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animate).cast(), 0)
        };
        read != 0 && animate == 0
    }

    #[cfg(target_os = "macos")]
    pub fn reduces_motion() -> bool {
        use std::ffi::{c_char, c_void};

        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" {}
        #[link(name = "objc")]
        unsafe extern "C" {
            fn objc_getClass(name: *const c_char) -> *mut c_void;
            fn sel_registerName(name: *const c_char) -> *mut c_void;
            fn objc_msgSend();
        }

        type SendObject = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type SendBool = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;
        // SAFETY: the messages are sent with the signatures AppKit declares:
        // +[NSWorkspace sharedWorkspace] returns an object and
        // -accessibilityDisplayShouldReduceMotion returns a BOOL (one byte). Both are
        // plain getters that do not autorelease, and a missing class or a nil
        // workspace is checked before the next send.
        unsafe {
            let class = objc_getClass(c"NSWorkspace".as_ptr());
            if class.is_null() {
                return false;
            }
            let send = objc_msgSend as unsafe extern "C" fn();
            let send_object: SendObject = std::mem::transmute(send);
            let send_bool: SendBool = std::mem::transmute(send);
            let workspace = send_object(class, sel_registerName(c"sharedWorkspace".as_ptr()));
            if workspace.is_null() {
                return false;
            }
            send_bool(
                workspace,
                sel_registerName(c"accessibilityDisplayShouldReduceMotion".as_ptr()),
            ) != 0
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn reduces_motion() -> bool {
        gnome_animations_off() || kde_animations_instant()
    }

    /// GNOME, and the desktops that share its settings, turn animations off here.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn gnome_animations_off() -> bool {
        std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok_and(|output| {
                output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "false"
            })
    }

    /// KDE's "animation speed: instant" is a zero duration factor in kdeglobals.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn kde_animations_instant() -> bool {
        let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".config"))
            })
        else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(config.join("kdeglobals")) else {
            return false;
        };
        let mut in_kde = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_kde = line == "[KDE]";
            } else if in_kde
                && let Some((key, value)) = line.split_once('=')
                && key.trim() == "AnimationDurationFactor"
            {
                return value
                    .trim()
                    .parse::<f64>()
                    .is_ok_and(|factor| factor <= 0.0);
            }
        }
        false
    }

    #[cfg(not(any(windows, unix)))]
    pub fn reduces_motion() -> bool {
        false
    }
}

/// The metrics of the window being drawn, for the pieces drawn outside the window's own
/// render pass - the terminal's frame and a tooltip - which would otherwise fall back to
/// 100% and ignore the user's text size and interface density.
#[must_use]
pub fn metrics() -> Metrics {
    Metrics::with_density(
        ZOOM.with(std::cell::Cell::get),
        DENSITY.with(std::cell::Cell::get),
    )
}

/// Sets the zoom the next draws use; the window calls it before drawing.
pub fn set_zoom(zoom: Zoom) {
    ZOOM.with(|current| current.set(zoom));
}

/// The effective interface density of the window being drawn now.
#[must_use]
#[cfg_attr(not(test), allow(dead_code))]
pub fn density() -> EffectiveDensity {
    DENSITY.with(std::cell::Cell::get)
}

/// Sets the effective interface density the next draws use; the window calls it before drawing.
pub fn set_density(density: EffectiveDensity) {
    DENSITY.with(|current| current.set(density));
}

/// How an object arrives on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enter {
    /// Rises a few pixels into place: cards, menus.
    #[cfg_attr(not(test), allow(dead_code))]
    Rise,
    /// Settles from slightly above: dialogs and the command palette. GPUI
    /// cannot scale a box, so the settle stands in for the slight zoom.
    #[cfg_attr(not(test), allow(dead_code))]
    Settle,
}

impl Enter {
    /// How long this entrance takes.
    #[must_use]
    pub fn duration(self) -> Duration {
        match self {
            Self::Rise => Motion::BASE,
            Self::Settle => Motion::SLOW,
        }
    }

    /// How far the object travels, in logical pixels; negative is from above.
    fn travel(self) -> f32 {
        match self {
            Self::Rise => 6.0,
            Self::Settle => -8.0,
        }
    }
}

/// The curve every entrance follows: ease-out-cubic, quick out of the gate and
/// settling softly.
pub fn ease_out() -> impl Fn(f32) -> f32 {
    |progress: f32| {
        let rest = 1.0 - progress.clamp(0.0, 1.0);
        1.0 - rest * rest * rest
    }
}

/// Plays an entrance on `element` when motion is allowed.
///
/// Motion is only ever an entrance: GPUI has no hover transitions, so the pointer
/// changes a face at once, and nothing loops except an in-flight indicator. With motion
/// reduced the element is drawn in its final place at once. The `id` keys the
/// animation, so a re-render with the same id does not play it again.
///
/// The travel never changes how the element is positioned: an element in the flow is
/// offset relatively (its siblings do not move), and an absolutely placed one - a menu
/// anchored to a button - is nudged by a margin on the
/// edge it is anchored to, so it stays out of the flow and in its own place.
pub fn enter<E>(element: E, id: impl Into<ElementId>, kind: Enter) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    if !motion_allowed() {
        return element.into_any_element();
    }
    let travel = kind.travel();
    element
        .with_animation(
            id,
            Animation::new(kind.duration()).with_easing(ease_out()),
            move |mut element, delta| {
                travel_by(element.style(), px(travel * (1.0 - delta)));
                element
            },
        )
        .into_any_element()
}

/// Fades `element` in over `duration` while it travels `travel` logical pixels into
/// place (positive: from below), whatever the motion setting.
///
/// It is for the few arrivals that keep a fade under reduced motion - the start page
/// and the page it hands over to (R3) - where the caller has already chosen the travel
/// for the motion the window draws with: zero for reduced motion, so only the fade is
/// left.
pub fn arrive<E>(
    element: E,
    id: impl Into<ElementId>,
    duration: Duration,
    travel: f32,
) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    arrive_after(element, id, Duration::ZERO, duration, travel)
}

/// [`arrive`] that waits `delay` before it starts, drawn invisible and in its starting
/// place meanwhile: the second of two pieces that arrive one after the other (R3).
pub fn arrive_after<E>(
    element: E,
    id: impl Into<ElementId>,
    delay: Duration,
    duration: Duration,
    travel: f32,
) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    let total = delay + duration;
    let wait = delay.as_secs_f32() / total.as_secs_f32().max(f32::EPSILON);
    element
        .with_animation(
            id,
            Animation::new(total)
                .with_easing(move |progress: f32| delayed_ease_out(progress, wait)),
            move |element, delta| {
                let mut element = element.opacity(delta);
                if travel != 0.0 {
                    travel_by(element.style(), px(travel * (1.0 - delta)));
                }
                element
            },
        )
        .into_any_element()
}

/// The entrance curve over the part of an animation after its first `wait` share:
/// 0 until then, then ease-out-cubic to 1.
#[must_use]
pub fn delayed_ease_out(progress: f32, wait: f32) -> f32 {
    let wait = wait.clamp(0.0, 1.0);
    let local = ((progress - wait) / (1.0 - wait).max(f32::EPSILON)).clamp(0.0, 1.0);
    ease_out()(local)
}

/// Moves a styled element `offset` down (negative: up) without changing its position
/// type. See [`enter`].
fn travel_by(style: &mut gpui::StyleRefinement, offset: Pixels) {
    if style.position == Some(gpui::Position::Absolute) {
        let from_bottom = style.inset.top.is_none() && style.inset.bottom.is_some();
        if from_bottom {
            style.margin.bottom = Some(nudged(style.margin.bottom, -offset));
        } else {
            style.margin.top = Some(nudged(style.margin.top, offset));
        }
    } else {
        style.position = Some(gpui::Position::Relative);
        style.inset.top = Some(nudged(style.inset.top, offset));
    }
}

/// `existing` moved by `offset` when it is a pixel length; otherwise just the offset.
fn nudged(existing: Option<gpui::Length>, offset: Pixels) -> gpui::Length {
    use gpui::{AbsoluteLength, DefiniteLength, Length};
    let base = match existing {
        Some(Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(base)))) => base,
        _ => px(0.0),
    };
    Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(
        base + offset,
    )))
}

/// How far an object floats above what it sits on: three levels (ADR-1).
///
/// Every level keeps its hairline border; the shadow only adds presence. In the dark a
/// shadow on a near-black floor barely shows, so the layers are told apart by fill and
/// edge and the shadows stay faint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevation {
    /// On the page: only a border. Rows, the chrome, inline controls.
    #[cfg_attr(not(test), allow(dead_code))]
    Flat,
    /// Resting on the page: a border and a soft 0 1 2 shadow. Cards, the primary
    /// button, the chosen segment, a switch's knob.
    Raised,
    /// Over the page: a border and a deep, soft 0 16 40 shadow. Menus, popovers, tooltips,
    /// toasts, dialogs and the command palette.
    Overlay,
}

impl Elevation {
    /// The shadows of this level in the palette being drawn.
    #[must_use]
    pub fn shadows(self) -> Vec<BoxShadow> {
        let dark = appearance() == Appearance::Dark;
        // (y offset, blur, spread, alpha) for each shadow of the level.
        let layers: &[(f32, f32, f32, f32)] = match (self, dark) {
            (Self::Flat, _) => &[],
            (Self::Raised, false) => &[(1.0, 2.0, 0.0, 0.07)],
            (Self::Raised, true) => &[(1.0, 2.0, 0.0, 0.24)],
            (Self::Overlay, false) => &[(2.0, 6.0, 0.0, 0.05), (16.0, 40.0, 0.0, 0.14)],
            (Self::Overlay, true) => &[(2.0, 6.0, 0.0, 0.22), (16.0, 40.0, 0.0, 0.40)],
        };
        let ink = swatch(palette::SHADOW);
        layers
            .iter()
            .map(|&(y, blur, spread, alpha)| BoxShadow {
                color: faded(ink, alpha).into(),
                offset: point(px(0.0), px(y)),
                blur_radius: px(blur),
                spread_radius: px(spread),
            })
            .collect()
    }
}

/// Lets any styled element take an [`Elevation`] instead of a GPUI shadow preset.
pub trait Elevated: Styled + Sized {
    /// Draws this element at `level`.
    #[must_use]
    fn elevation(self, level: Elevation) -> Self {
        let shadows = level.shadows();
        if shadows.is_empty() {
            self
        } else {
            self.shadow(shadows)
        }
    }
}

impl<T: Styled + Sized> Elevated for T {}

/// Maps a default dark terminal RGB slot to the matching slot in `palette`, leaving
/// any explicit TrueColor or xterm 16-255 colour untouched.
#[must_use]
pub fn terminal_color_in_palette(color: u32, palette: &TerminalThemePalette) -> u32 {
    match color {
        0xdd_e0_e5 => palette.foreground,
        0x0e_10_14 => palette.background,
        0x8e_b8_fe => palette.cursor,
        0x35_39_41 => palette.ansi[0],
        0xf8_98_92 => palette.ansi[1],
        0x6b_c9_87 => palette.ansi[2],
        0xe1_b8_56 => palette.ansi[3],
        0x86_b4_f8 => palette.ansi[4],
        0xd8_a0_e4 => palette.ansi[5],
        0x59_c4_d4 => palette.ansi[6],
        0xba_be_c4 => palette.ansi[7],
        0x94_99_a3 => palette.ansi[8],
        0xfe_a6_a0 => palette.ansi[9],
        0x71_e1_94 => palette.ansi[10],
        0xfb_cc_5a => palette.ansi[11],
        0x96_c0_fe => palette.ansi[12],
        0xe7_a1_f7 => palette.ansi[13],
        0x52_dd_f0 => palette.ansi[14],
        0xf0_f2_f5 => palette.ansi[15],
        other => other,
    }
}

/// A terminal colour in `appearance`, without reading the window being drawn.
///
/// Keeping this pure lets a pane snapshot its palette when it is created: colour
/// queries then answer for that pane even before its first frame or while another
/// window is being drawn on the same thread.
#[must_use]
pub fn terminal_color_in(color: u32, appearance: Appearance) -> u32 {
    match appearance {
        Appearance::Dark => color,
        Appearance::Light => light::TERMINAL
            .iter()
            .find(|(dark, _)| *dark == color)
            .map_or(color, |(_, light)| *light),
    }
}

/// A terminal colour in the current palette (respecting custom terminal colour themes).
#[must_use]
pub fn terminal_color(color: u32) -> u32 {
    let scheme = terminal_scheme();
    match scheme {
        TerminalScheme::FollowApp => terminal_color_in(color, terminal_appearance()),
        TerminalScheme::Dark => color,
        TerminalScheme::Light => terminal_color_in(color, Appearance::Light),
        custom => terminal_color_in_palette(color, &custom.palette(appearance())),
    }
}

/// Selection background colour for the active terminal palette.
#[must_use]
pub fn terminal_selection_color() -> u32 {
    terminal_palette_now().selection
}

/// The light terminal's colour for a dark default, for the renderer's tests.
#[cfg(test)]
#[must_use]
pub fn terminal_light_for_test(dark: u32) -> u32 {
    light::TERMINAL
        .iter()
        .find(|(from, _)| *from == dark)
        .map_or(dark, |(_, to)| *to)
}

/// A colour at a reduced opacity, for borders and hairlines that should recede.
pub fn faded(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// A fully transparent colour, for a border or fill that only appears in some states.
///
/// Keeping the border in place, invisible, means an element does not shift by a
/// pixel when it becomes selected or focused.
pub fn clear() -> Rgba {
    gpui::rgba(0x0000_0000)
}

/// How much of the page a dialog hides behind itself in the dark palette.
pub const SCRIM_ALPHA_DARK: f32 = 0.48;

/// How much of the page a dialog hides behind itself in the light palette: gentler than
/// dark mode so opening a sheet never slams a bright window to dark grey.
pub const SCRIM_ALPHA_LIGHT: f32 = 0.26;

/// The scrim opacity for the active palette.
#[must_use]
pub fn scrim_alpha() -> f32 {
    match appearance() {
        Appearance::Dark => SCRIM_ALPHA_DARK,
        Appearance::Light => SCRIM_ALPHA_LIGHT,
    }
}

/// The backdrop a dialog draws over the page beneath it.
///
/// It is a translucent [`palette::SCRIM`] rather than a solid fill, so a dialog does
/// not look like a second window and the page keeps its place.
#[must_use]
pub fn scrim() -> Rgba {
    faded(swatch(palette::SCRIM), scrim_alpha())
}

/// Semantic colour role attached to a state label, chip or dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Nothing is running; neutral information.
    Neutral,
    /// The current object or a primary action.
    Accent,
    /// Live, connected or completed.
    Positive,
    /// Waiting, connecting or a recoverable warning.
    Warning,
    /// Failed, rejected, lost or unavailable.
    Danger,
    /// A capability this build does not ship yet.
    Planned,
    /// Neutral information that still wants attention: an inline banner that states a
    /// fact rather than a problem.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    Info,
}

/// The silhouette a status mark is drawn with.
///
/// A state is never told by colour alone (R8): the mark differs in shape, the state
/// word names it, and only then does the tone colour agree with both. The shapes stay
/// inside one small square so a chip's geometry does not change with its state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusMark {
    /// A solid disc: live, connected, completed.
    Disc,
    /// A hollow ring: waiting, verifying, connecting.
    Ring,
    /// A solid square: failed, rejected, unavailable.
    Square,
    /// A hollow square: a capability this build does not ship.
    Box,
    /// A vertical bar: the current object.
    Bar,
    /// A horizontal dash: nothing is running here.
    Dash,
    /// A ring around a dot: information that wants attention.
    Target,
}

impl Tone {
    /// The silhouette this tone is drawn with wherever a mark stands beside a word.
    ///
    /// The mapping is fixed per tone so the same state looks the same in a list row, a
    /// chip, a banner and the status bar.
    #[must_use]
    pub fn mark(self) -> StatusMark {
        match self {
            Self::Positive => StatusMark::Disc,
            Self::Warning => StatusMark::Ring,
            Self::Danger => StatusMark::Square,
            Self::Planned => StatusMark::Box,
            Self::Accent => StatusMark::Bar,
            Self::Neutral => StatusMark::Dash,
            Self::Info => StatusMark::Target,
        }
    }

    /// Text colour for a label in this tone.
    pub fn text(self) -> Rgba {
        swatch(self.token())
    }

    /// The token behind [`Tone::text`], exposed for contrast tests.
    pub fn token(self) -> Token {
        match self {
            Self::Neutral => palette::TEXT_SECONDARY,
            Self::Accent => palette::ACCENT,
            Self::Positive => palette::POSITIVE,
            Self::Warning => palette::WARNING,
            Self::Danger => palette::DANGER,
            Self::Planned => palette::PLANNED,
            Self::Info => palette::INFO,
        }
    }

    /// Surface colour behind a chip or banner in this tone.
    ///
    /// Each status tone gets its own dark tint, so a chip reads by colour before it
    /// is read by word; the tints stay dark enough that the tone's text keeps its
    /// contrast on them.
    pub fn chip_background(self) -> Rgba {
        swatch(self.tint())
    }

    /// The token behind [`Tone::chip_background`].
    pub fn tint(self) -> Token {
        match self {
            Self::Accent => palette::ACCENT_TINT,
            Self::Positive => palette::POSITIVE_TINT,
            Self::Warning => palette::WARNING_TINT,
            Self::Danger => palette::DANGER_TINT,
            Self::Info => palette::INFO_TINT,
            Self::Neutral | Self::Planned => palette::SURFACE_SELECTED,
        }
    }

    /// Maps a session lifecycle state to the only tone it may be drawn in.
    ///
    /// The mapping is exhaustive on purpose: only a state that claims a live
    /// terminal gets the positive tone, and every failure keeps the danger tone
    /// while the session is still listed.
    pub fn for_session_state(state: &SessionState) -> Self {
        match state {
            SessionState::Idle => Self::Neutral,
            SessionState::Connecting
            | SessionState::VerifyingHost
            | SessionState::Authenticating => Self::Warning,
            SessionState::Connected => Self::Positive,
            // A process that ended with status 0 ended as expected; painting that as
            // an error would make a normal exit look like a failure. Whether it was live
            // first is not the question - the reason it ended is.
            SessionState::Disconnected(failure) | SessionState::Failed(failure)
                if failure.ended_as_expected() =>
            {
                Self::Neutral
            }
            SessionState::Disconnected(_) | SessionState::Failed(_) => Self::Danger,
            SessionState::Closed => Self::Planned,
        }
    }

    /// Maps the reason a session ended to the tone it may be drawn in.
    ///
    /// The same rule as [Self::for_session_state], for the places that hold a reason
    /// without a state: a process that ended with status 0 is stated in the neutral tone
    /// and every other reason is a real failure (R12).
    pub fn for_failure(failure: &SessionFailure) -> Self {
        if failure.ended_as_expected() {
            Self::Neutral
        } else {
            Self::Danger
        }
    }

    /// Maps a transfer state to its tone; only `Completed` is positive.
    pub fn for_transfer_state(state: &TransferState) -> Self {
        match state {
            TransferState::Queued
            | TransferState::AwaitingOverwrite { .. }
            | TransferState::Running { .. }
            | TransferState::Paused { .. } => Self::Warning,
            TransferState::Completed { .. } => Self::Positive,
            TransferState::Failed { .. } | TransferState::Cancelled { .. } => Self::Danger,
        }
    }
}

/// The user's text-size preference, applied on top of the platform scale factor.
///
/// Zoom changes metrics, not content: no label is hidden at a larger zoom, so the
/// shell cannot claim a capability is absent just because it did not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Zoom {
    /// 90% — denser lists on small displays.
    Compact,
    /// 100% — the default.
    #[default]
    Regular,
    /// 115% — larger text for high-density displays.
    Comfortable,
}

impl Zoom {
    /// Every zoom level in display order.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Regular, Self::Comfortable];

    /// Multiplier applied to every logical length.
    pub fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.9,
            Self::Regular => 1.0,
            Self::Comfortable => 1.15,
        }
    }

    /// Percent shown in the status bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "90%",
            Self::Regular => "100%",
            Self::Comfortable => "115%",
        }
    }

    /// Next step in [`Zoom::ALL`], wrapping around.
    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|zoom| *zoom == self).unwrap_or(1);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

/// User-selectable interface density preference, decoupled from [`Zoom`] text scale (R1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UiDensity {
    /// Adapts automatically to viewport logical size and display scale factor.
    #[default]
    Auto,
    /// Tighter chrome, row heights, spacing, and crisp corners while keeping body text intact.
    Compact,
    /// Balanced desktop density (e.g. 1920x1080 @ 100%).
    Regular,
    /// Roomier chrome, spacing, and corner radii for large / HiDPI displays.
    Comfortable,
}

impl UiDensity {
    /// Every density preference in display order.
    pub const ALL: [Self; 4] = [Self::Auto, Self::Compact, Self::Regular, Self::Comfortable];

    /// Stable preference identifier stored in `preferences.json`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Compact => "compact",
            Self::Regular => "regular",
            Self::Comfortable => "comfortable",
        }
    }

    /// Parses a stored preference identifier into a [`UiDensity`].
    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim() {
            "auto" => Some(Self::Auto),
            "compact" => Some(Self::Compact),
            "regular" => Some(Self::Regular),
            "comfortable" => Some(Self::Comfortable),
            _ => None,
        }
    }
}

/// Resolved concrete interface density driving chrome heights, spacing, and corner radii (R1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EffectiveDensity {
    /// Tighter chrome, row heights, padding, and crisp corners.
    Compact,
    /// Balanced standard desktop density.
    #[default]
    Regular,
    /// Spacious density for large / HiDPI displays.
    Comfortable,
}

impl EffectiveDensity {
    /// All resolved density levels, tightest first.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const ALL: [Self; 3] = [Self::Compact, Self::Regular, Self::Comfortable];

    /// Multiplier for chrome bars, row heights, and control heights.
    #[must_use]
    pub const fn chrome_factor(self) -> f32 {
        match self {
            Self::Compact => 0.85,
            Self::Regular => 1.0,
            Self::Comfortable => 1.12,
        }
    }

    /// Multiplier for gaps, panel padding, and interior layout spacing.
    #[must_use]
    pub const fn spacing_factor(self) -> f32 {
        match self {
            Self::Compact => 0.80,
            Self::Regular => 1.0,
            Self::Comfortable => 1.15,
        }
    }

    /// Multiplier for corner radii so compact/regular desktops stay crisp.
    #[must_use]
    pub const fn radius_factor(self) -> f32 {
        match self {
            Self::Compact => 0.65,
            Self::Regular => 0.80,
            Self::Comfortable => 1.0,
        }
    }
}

const DEFAULT_AUTO_VIEWPORT_W: f32 = 1280.0;
const DEFAULT_AUTO_VIEWPORT_H: f32 = 800.0;
const AUTO_COMPACT_MAX_W: f32 = 960.0;
const AUTO_COMPACT_MAX_H: f32 = 620.0;
const AUTO_HIDPI_LAPTOP_SCALE: f32 = 1.2;
const AUTO_RETINA_SCALE: f32 = 1.75;
const AUTO_LAPTOP_MAX_W: f32 = 1600.0;
const AUTO_LAPTOP_MAX_H: f32 = 920.0;
const AUTO_COMFORTABLE_MIN_W: f32 = 2200.0;
const AUTO_COMFORTABLE_MIN_H: f32 = 1200.0;
const AUTO_RETINA_COMFORTABLE_MIN_W: f32 = 1680.0;
const AUTO_RETINA_COMFORTABLE_MIN_H: f32 = 1000.0;

/// Resolves the effective layout density from the user's choice, logical viewport size,
/// and display scale factor (R1).
///
/// * Narrow or short viewports (such as 720×480) and 1080p laptops at 125%/150% DPI
///   (e.g. 1536×864 @ 1.25×, 1280×720 @ 1.5×) resolve to [`EffectiveDensity::Compact`].
/// * Standard 1080p desktops (1920×1080 @ 1.0×) and mid-size windows resolve to
///   [`EffectiveDensity::Regular`].
/// * Large QHD/4K displays (2560×1440 or HiDPI ≥ 1.75× with generous logical area)
///   resolve to [`EffectiveDensity::Comfortable`].
#[must_use]
pub fn resolve_effective_density(
    choice: UiDensity,
    viewport_w: f32,
    viewport_h: f32,
    scale_factor: f32,
) -> EffectiveDensity {
    match choice {
        UiDensity::Compact => EffectiveDensity::Compact,
        UiDensity::Regular => EffectiveDensity::Regular,
        UiDensity::Comfortable => EffectiveDensity::Comfortable,
        UiDensity::Auto => {
            let w = if viewport_w.is_finite() && viewport_w > 0.0 {
                viewport_w
            } else {
                DEFAULT_AUTO_VIEWPORT_W
            };
            let h = if viewport_h.is_finite() && viewport_h > 0.0 {
                viewport_h
            } else {
                DEFAULT_AUTO_VIEWPORT_H
            };
            let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
                scale_factor
            } else {
                1.0
            };
            if w <= AUTO_COMPACT_MAX_W
                || h <= AUTO_COMPACT_MAX_H
                || ((AUTO_HIDPI_LAPTOP_SCALE..AUTO_RETINA_SCALE).contains(&scale)
                    && (w <= AUTO_LAPTOP_MAX_W || h <= AUTO_LAPTOP_MAX_H))
            {
                EffectiveDensity::Compact
            } else if (w >= AUTO_COMFORTABLE_MIN_W && h >= AUTO_COMFORTABLE_MIN_H)
                || (scale >= AUTO_RETINA_SCALE
                    && w >= AUTO_RETINA_COMFORTABLE_MIN_W
                    && h >= AUTO_RETINA_COMFORTABLE_MIN_H)
            {
                EffectiveDensity::Comfortable
            } else {
                EffectiveDensity::Regular
            }
        }
    }
}

/// Decoupled text-scale ([`Zoom`]) and interface-density ([`EffectiveDensity`]) length helpers.
///
/// Views ask for a named metric instead of writing `px(...)` so that adaptive density,
/// text scaling, and small windows go through one code path (R1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    zoom: Zoom,
    density: EffectiveDensity,
}

/// Smallest edge a primary pointer target may have, in logical pixels (R4).
///
/// A target is not allowed to shrink below this when the text size or density is
/// reduced: the point of the minimum is the pointer, which does not scale with the
/// interface.
pub const HIT_TARGET: f32 = 24.0;

const RAIL_WIDTH_BASE: f32 = 208.0;
const HEADER_HEIGHT_BASE: f32 = 38.0;
const HEADER_MIN_EXTRA: f32 = 4.0;
const LIST_ROW_HEIGHT_BASE: f32 = 52.0;
const LIST_ROW_MIN_HEIGHT_BASE: f32 = 44.0;
const TOOLBAR_MIN_HEIGHT_BASE: f32 = 44.0;
const ICON_SIZE_BASE: f32 = 16.0;
const SMALL_ICON_SIZE_BASE: f32 = 14.0;
const CONTROL_HEIGHT_BASE: f32 = 32.0;
const COMPACT_CONTROL_HEIGHT_BASE: f32 = 28.0;
const LARGE_CONTROL_HEIGHT_BASE: f32 = 36.0;
const TAB_HEIGHT_BASE: f32 = 28.0;
const TAB_MIN_WIDTH_BASE: f32 = 104.0;
const TAB_COMPACT_MIN_WIDTH_BASE: f32 = 80.0;
const NAME_MIN_WIDTH_BASE: f32 = 96.0;
const TAB_MAX_WIDTH_BASE: f32 = 220.0;
const RADIUS_MIN: f32 = 2.0;

impl Metrics {
    /// Metrics for a zoom level at [`EffectiveDensity::Regular`].
    #[must_use]
    pub fn new(zoom: Zoom) -> Self {
        Self::with_density(zoom, EffectiveDensity::Regular)
    }

    /// Metrics with independent [`Zoom`] text scale and [`EffectiveDensity`] layout density.
    #[must_use]
    pub const fn with_density(zoom: Zoom, density: EffectiveDensity) -> Self {
        Self { zoom, density }
    }

    /// Active text scale preference.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn zoom(self) -> Zoom {
        self.zoom
    }

    /// Active resolved interface density.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn density(self) -> EffectiveDensity {
        self.density
    }

    /// Scales a container or breakpoint length strictly by [`Zoom`], preserving responsive
    /// viewport breakpoints across interface densities.
    #[must_use]
    pub fn scale(self, base: f32) -> Pixels {
        px(base * self.zoom.factor())
    }

    /// Scales a spacing length (padding, margin, gap) by [`EffectiveDensity::spacing_factor`]
    /// and [`Zoom`], tightening interior rhythm in Compact and breathing in Comfortable (R1).
    #[must_use]
    pub fn space(self, base: f32) -> Pixels {
        px(base * self.density.spacing_factor() * self.zoom.factor())
    }

    /// Scales a typography or glyph size strictly by [`Zoom`], unaffected by density.
    #[must_use]
    pub fn text_scale(self, base: f32) -> Pixels {
        px(base * self.zoom.factor())
    }

    /// Scales a chrome or row length by [`EffectiveDensity::chrome_factor`] and [`Zoom`].
    #[must_use]
    fn chrome_scale(self, base: f32) -> Pixels {
        px(base * self.density.chrome_factor() * self.zoom.factor())
    }

    /// Scales a corner radius token by [`EffectiveDensity::radius_factor`], rounded to
    /// crisp logical pixels.
    #[must_use]
    pub fn radius(self, base: f32) -> Pixels {
        px((base * self.density.radius_factor())
            .round()
            .max(RADIUS_MIN))
    }

    /// Scaled corner radius for small elements (tags, badges, keycaps, checkboxes).
    #[must_use]
    pub fn radius_small(self) -> Pixels {
        self.radius(radius::SMALL)
    }

    /// Scaled corner radius for standard controls (buttons, inputs, rows, menu entries).
    #[must_use]
    pub fn radius_medium(self) -> Pixels {
        self.radius(radius::MEDIUM)
    }

    /// Scaled corner radius for cards, floating menus, toasts, and panels.
    #[must_use]
    pub fn radius_large(self) -> Pixels {
        self.radius(radius::LARGE)
    }

    /// Scaled corner radius for dialogs, the command palette, and splash marks.
    #[must_use]
    pub fn radius_xlarge(self) -> Pixels {
        self.radius(radius::XLARGE)
    }

    /// Width of the navigation rail.
    pub fn rail_width(self) -> Pixels {
        self.chrome_scale(RAIL_WIDTH_BASE)
    }

    /// Height of the header that names the current object.
    pub fn header_height(self) -> Pixels {
        self.chrome_scale(HEADER_HEIGHT_BASE)
            .max(px(HIT_TARGET + HEADER_MIN_EXTRA))
    }

    /// Height of one list row.
    pub fn list_row_height(self) -> Pixels {
        self.chrome_scale(LIST_ROW_HEIGHT_BASE)
    }

    /// Least height of a multi-line [`crate::app::components::list_row`], floored at [`HIT_TARGET`].
    pub fn list_row_min_height(self) -> Pixels {
        self.chrome_scale(LIST_ROW_MIN_HEIGHT_BASE)
            .max(px(HIT_TARGET))
    }

    /// Least height of a [`crate::app::components::toolbar_row`], floored at [`HIT_TARGET`].
    pub fn toolbar_min_height(self) -> Pixels {
        self.chrome_scale(TOOLBAR_MIN_HEIGHT_BASE)
            .max(px(HIT_TARGET))
    }

    /// Edge length of a navigation or inline icon (scales with text, not density).
    pub fn icon_size(self) -> Pixels {
        self.text_scale(ICON_SIZE_BASE)
    }

    /// Edge length of a small icon inside a compact control (scales with text, not density).
    pub fn small_icon_size(self) -> Pixels {
        self.text_scale(SMALL_ICON_SIZE_BASE)
    }

    /// Height of a standard button, input or segmented control.
    pub fn control_height(self) -> Pixels {
        self.chrome_scale(CONTROL_HEIGHT_BASE).max(px(HIT_TARGET))
    }

    /// Height of a compact control inside a toolbar: 28 at Regular 100%, floored at [`HIT_TARGET`].
    pub fn compact_control_height(self) -> Pixels {
        self.chrome_scale(COMPACT_CONTROL_HEIGHT_BASE)
            .max(px(HIT_TARGET))
    }

    /// Height of a large control: the one call to action of an empty page. 36 at Regular 100%.
    pub fn large_control_height(self) -> Pixels {
        self.chrome_scale(LARGE_CONTROL_HEIGHT_BASE)
            .max(px(HIT_TARGET))
    }

    /// Edge length of a square icon control.
    ///
    /// It follows the text size upwards but never below [`HIT_TARGET`]: an icon
    /// button is a pointer target before it is a drawing, and 24×24 is the smallest
    /// that stays comfortable to hit (R4).
    pub fn hit_target(self) -> Pixels {
        self.compact_control_height().max(px(HIT_TARGET))
    }

    /// Height of one tab of the strip: 28 at Regular 100%, floored at [`HIT_TARGET`] (ADR-7).
    ///
    /// The tabs stand in the middle of the head, so the head's own height leaves an
    /// even margin above and below the current tab's raised pill.
    pub fn tab_height(self) -> Pixels {
        self.chrome_scale(TAB_HEIGHT_BASE).max(px(HIT_TARGET))
    }

    /// The narrowest a tab of the strip becomes before the strip scrolls instead (R2).
    pub fn tab_min_width(self) -> Pixels {
        self.chrome_scale(TAB_MIN_WIDTH_BASE)
    }

    /// The narrowest the one tab a compact top row shows becomes (R2, R9).
    ///
    /// A compact row - 200% text in a small window - has no room for a tab of
    /// [`Self::tab_min_width`] beside the controls that must stay on it, so it shows
    /// only the current tab and lets it go this narrow: the state dot, a few letters
    /// of the title and the close button still fit.
    pub fn tab_compact_min_width(self) -> Pixels {
        self.chrome_scale(TAB_COMPACT_MIN_WIDTH_BASE)
    }

    /// The narrowest a name beside a group of tools becomes before the tools wrap
    /// onto a line of their own, rather than squeezing the name to nothing (R4).
    pub fn name_min_width(self) -> Pixels {
        self.chrome_scale(NAME_MIN_WIDTH_BASE)
    }

    /// The widest a tab of the strip grows when there is room (R2).
    pub fn tab_max_width(self) -> Pixels {
        self.chrome_scale(TAB_MAX_WIDTH_BASE)
    }

    /// Body text size (governed solely by [`Zoom`]).
    pub fn body_size(self) -> Pixels {
        self.text_scale(type_scale::BODY)
    }

    /// The label of a control - a button, a field, a menu entry - and of a form row:
    /// body size, 14 at 100% text scale.
    pub fn label_size(self) -> Pixels {
        self.text_scale(type_scale::BODY)
    }

    /// Emphasised body size: a banner's or a card's headline.
    #[cfg_attr(not(any(test, feature = "ui-capture")), allow(dead_code))]
    pub fn emphasis_size(self) -> Pixels {
        self.text_scale(type_scale::EMPHASIS)
    }

    /// Caption text size.
    pub fn caption_size(self) -> Pixels {
        self.text_scale(type_scale::CAPTION)
    }

    /// Panel title size.
    pub fn title_size(self) -> Pixels {
        self.text_scale(type_scale::TITLE)
    }

    /// Destination heading size.
    pub fn heading_size(self) -> Pixels {
        self.text_scale(type_scale::HEADING)
    }

    /// Welcome title size.
    pub fn hero_size(self) -> Pixels {
        self.text_scale(type_scale::HERO)
    }

    /// Weight for body copy.
    pub fn body_weight(self) -> FontWeight {
        weight::NORMAL
    }

    /// Weight for labels, controls and names in a list.
    pub fn medium_weight(self) -> FontWeight {
        weight::MEDIUM
    }

    /// Weight for titles.
    pub fn title_weight(self) -> FontWeight {
        weight::SEMIBOLD
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new(Zoom::default())
    }
}

/// Short label for a session kind, used in list rows and confirmations.
pub fn session_kind_label(kind: &SessionKind, shell_fallback: &str) -> String {
    match kind {
        SessionKind::Local { shell } => shell.clone().unwrap_or_else(|| shell_fallback.to_owned()),
        SessionKind::Remote { .. } => "SSH".to_owned(),
        // A desktop or serial tab says its protocol here. None of them can be started
        // by this build yet, so the label never claims a live connection.
        SessionKind::Rdp { .. } => "RDP".to_owned(),
        SessionKind::Vnc { .. } => "VNC".to_owned(),
        SessionKind::Serial { .. } => "Serial".to_owned(),
        SessionKind::Telnet { .. } => "Telnet".to_owned(),
    }
}

/// Minimum contrast for body text (WCAG AA).
#[cfg(test)]
pub const BODY_CONTRAST_FLOOR: f64 = 4.5;

/// Minimum contrast for large text, status dots and focus rings (WCAG AA).
#[cfg(test)]
pub const GRAPHIC_CONTRAST_FLOOR: f64 = 3.0;

/// WCAG 2.1 contrast arithmetic.
///
/// It lives behind `cfg(test)` because nothing in the application needs to
/// measure contrast at runtime; the design review and the tests do. Keeping the
/// maths next to the palette means a token change is checked in the same place.
#[cfg(test)]
pub mod contrast {
    /// Relative luminance of a 24-bit sRGB colour.
    pub fn relative_luminance(hex: u32) -> f64 {
        let [_, r, g, b] = hex.to_be_bytes();
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    }

    /// APCA lightness contrast (SAPC 0.0.98G) of `text` on `background`.
    ///
    /// Positive for dark text on a light background, negative for light on dark;
    /// |Lc| 90 is ideal body text, 75 the floor for body text, 60 for other content
    /// text, 45 for large text and glyph-like icons, 30 for placeholder text.
    #[cfg(test)]
    pub fn apca(text: u32, background: u32) -> f64 {
        let screen = |hex: u32| {
            let [_, r, g, b] = hex.to_be_bytes();
            let c = |v: u8| (f64::from(v) / 255.0).powf(2.4);
            let y = 0.212_672_9 * c(r) + 0.715_152_2 * c(g) + 0.072_175 * c(b);
            if y > 0.022 {
                y
            } else {
                y + (0.022 - y).powf(1.414)
            }
        };
        let (text, background) = (screen(text), screen(background));
        if (background - text).abs() < 0.0005 {
            return 0.0;
        }
        if background > text {
            let s = (background.powf(0.56) - text.powf(0.57)) * 1.14;
            if s < 0.1 { 0.0 } else { (s - 0.027) * 100.0 }
        } else {
            let s = (background.powf(0.65) - text.powf(0.62)) * 1.14;
            if s > -0.1 { 0.0 } else { (s + 0.027) * 100.0 }
        }
    }

    /// Contrast ratio between two colours, from 1.0 to 21.0.
    pub fn ratio(foreground: u32, background: u32) -> f64 {
        let foreground = relative_luminance(foreground);
        let background = relative_luminance(background);
        let (lighter, darker) = if foreground > background {
            (foreground, background)
        } else {
            (background, foreground)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    /// The contrast of a token pair in each palette, dark first.
    ///
    /// A veil has no contrast of its own: lay it over its layer first
    /// ([`super::Token::over`]).
    pub fn both(foreground: super::Token, background: super::Token) -> (f64, f64) {
        assert!(
            foreground.is_opaque() && background.is_opaque(),
            "{foreground:x} on {background:x}: lay a veil over its layer before measuring it"
        );
        (
            ratio(foreground.dark(), background.dark()),
            ratio(foreground.light(), background.light()),
        )
    }

    /// The lower of the pair's two contrasts: the floor holds in both palettes only if
    /// this reaches it.
    pub fn worst(foreground: super::Token, background: super::Token) -> f64 {
        let (dark, light) = both(foreground, background);
        dark.min(light)
    }
}

/// The guard that keeps views on the tokens (ADR-1).
///
/// It reads the non-test source of `src/app` and checks two things:
///
/// * no colour literal - `rgb(<digit>`, `rgba(<digit>`, `hsla(<digit>` or a six-digit
///   hex value - outside this module (the palettes and the terminal's ANSI table live
///   here) and the capture tool's PNG encoder, whose hex values are a CRC, not colours;
/// * the bare lengths - `scale(<number>)` and `px(<number>)` - do not grow. The
///   baselines below only ever go down as screens move onto named metrics; the count
///   before the migration and each lowered baseline are in
///   `docs/design/02-shell-and-design-system.md` (section 2.5). `px(0)` is not
///   counted: a zero is not a size to name, and renaming `min_w(px(0.0))` to
///   `min_w_0()` must not pass for moving a screen onto the metrics.
#[cfg(test)]
mod guard {
    use std::path::{Path, PathBuf};

    /// Bare `scale(<number>)` calls in the non-test source of `src/app`.
    const SCALE_BASELINE: usize = 13;
    /// Bare `px(<number>)` calls with a number other than zero in the non-test source
    /// of `src/app`.
    const PX_BASELINE: usize = 2;

    /// The files a colour literal is allowed in, and why.
    const COLOUR_HOMES: [&str; 2] = [
        // The palettes, the avatar and tab tables and the terminal's ANSI colours.
        "theme.rs",
        // The PNG writer's CRC table, not a colour.
        "capture.rs",
    ];

    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir).expect("the source directory is readable");
        for entry in entries {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                // `tests/` holds the submodules of `tests.rs`: test code, like it.
                if path.file_name().is_some_and(|name| name != "tests") {
                    sources(&path, found);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && path.file_name().is_some_and(|name| name != "tests.rs")
            {
                found.push(path);
            }
        }
    }

    /// One line without its string and char literals and without a line comment.
    fn code_of(line: &str) -> String {
        let chars: Vec<char> = line.chars().collect();
        let mut code = String::new();
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            if ch == '/' && chars.get(index + 1) == Some(&'/') {
                break;
            }
            if ch == '"' {
                index += 1;
                while index < chars.len() && chars[index] != '"' {
                    if chars[index] == '\\' {
                        index += 1;
                    }
                    index += 1;
                }
                index += 1;
                continue;
            }
            if ch == '\'' {
                if chars.get(index + 1).is_some_and(|next| *next != '\\')
                    && chars.get(index + 2) == Some(&'\'')
                {
                    index += 3;
                    continue;
                }
                if chars.get(index + 1) == Some(&'\\')
                    && let Some(end) = chars[index + 2..].iter().position(|c| *c == '\'')
                {
                    index += end + 3;
                    continue;
                }
            }
            code.push(ch);
            index += 1;
        }
        code
    }

    /// The source without the items under `#[cfg(test)]`, as code only.
    fn non_test_code(text: &str) -> String {
        let lines: Vec<&str> = text.lines().collect();
        let mut kept = Vec::new();
        let mut index = 0;
        while index < lines.len() {
            if lines[index].trim() == "#[cfg(test)]" {
                let mut next = index + 1;
                while next < lines.len() && lines[next].trim().starts_with("#[") {
                    next += 1;
                }
                let mut depth = 0_i32;
                let mut opened = false;
                while next < lines.len() {
                    let code = code_of(lines[next]);
                    for ch in code.chars() {
                        match ch {
                            '{' => {
                                depth += 1;
                                opened = true;
                            }
                            '}' => depth -= 1,
                            _ => {}
                        }
                    }
                    next += 1;
                    if (opened && depth <= 0) || (!opened && code.trim_end().ends_with(';')) {
                        break;
                    }
                }
                index = next;
                continue;
            }
            kept.push(code_of(lines[index]));
            index += 1;
        }
        kept.join("\n")
    }

    /// Whether `code` at `at` starts a call `name(` that is not the tail of a longer
    /// identifier.
    fn call_at(code: &[u8], at: usize, name: &str) -> Option<usize> {
        let end = at + name.len();
        if code.get(at..end) != Some(name.as_bytes()) || code.get(end) != Some(&b'(') {
            return None;
        }
        if at > 0 && (code[at - 1].is_ascii_alphanumeric() || code[at - 1] == b'_') {
            return None;
        }
        Some(end + 1)
    }

    /// Whether a bare number - `-?digits[_digits][.digits]` - and the closing
    /// parenthesis follow `from`.
    fn bare_number(code: &[u8], from: usize) -> bool {
        bare_value(code, from).is_some()
    }

    /// Whether a bare number other than zero and the closing parenthesis follow `from`.
    fn bare_length(code: &[u8], from: usize) -> bool {
        bare_value(code, from).is_some_and(|zero| !zero)
    }

    /// The bare number that follows `from` up to the closing parenthesis, if there is
    /// one: whether it is zero.
    fn bare_value(code: &[u8], from: usize) -> Option<bool> {
        let mut at = from;
        while code.get(at) == Some(&b' ') {
            at += 1;
        }
        if code.get(at) == Some(&b'-') {
            at += 1;
        }
        let digits = at;
        while code
            .get(at)
            .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'_')
        {
            at += 1;
        }
        if at == digits || !code[digits].is_ascii_digit() {
            return None;
        }
        let mut zero = code[digits..at]
            .iter()
            .all(|byte| matches!(byte, b'0' | b'_'));
        if code.get(at) == Some(&b'.') {
            at += 1;
            let fraction = at;
            while code.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            if at == fraction {
                return None;
            }
            zero &= code[fraction..at].iter().all(|byte| *byte == b'0');
        }
        while code.get(at) == Some(&b' ') {
            at += 1;
        }
        (code.get(at) == Some(&b')')).then_some(zero)
    }

    /// What one file holds: bare `scale`s, bare `px`es and colour literals.
    fn tally(code: &str) -> (usize, usize, Vec<String>) {
        let bytes = code.as_bytes();
        let (mut scale, mut px) = (0, 0);
        let mut colours = Vec::new();
        for at in 0..bytes.len() {
            if let Some(open) = call_at(bytes, at, "scale")
                && bare_number(bytes, open)
            {
                scale += 1;
            }
            if let Some(open) = call_at(bytes, at, "px")
                && bare_length(bytes, open)
            {
                px += 1;
            }
            for name in ["rgb", "rgba", "hsla"] {
                if let Some(open) = call_at(bytes, at, name) {
                    let mut first = open;
                    while bytes.get(first) == Some(&b' ') {
                        first += 1;
                    }
                    if bytes.get(first).is_some_and(u8::is_ascii_digit) {
                        colours.push(format!(
                            "{name}({}",
                            &code[first..(first + 8).min(code.len())]
                        ));
                    }
                }
            }
            if bytes.get(at..at + 2) == Some(b"0x")
                && (at == 0 || !bytes[at - 1].is_ascii_alphanumeric())
            {
                let digits = bytes[at + 2..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_hexdigit() || **byte == b'_')
                    .filter(|byte| **byte != b'_')
                    .count();
                if digits >= 6 {
                    colours.push(code[at..(at + 12).min(code.len())].to_owned());
                }
            }
        }
        (scale, px, colours)
    }

    /// The bare lengths and the stray colours of the whole of `src/app`.
    fn survey() -> (usize, usize, Vec<String>) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("app");
        let mut files = Vec::new();
        sources(&root, &mut files);
        files.sort();
        let (mut scale, mut px) = (0, 0);
        let mut stray = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).expect("a source file is readable");
            let (file_scale, file_px, colours) = tally(&non_test_code(&text));
            scale += file_scale;
            px += file_px;
            let name = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if !COLOUR_HOMES.contains(&name) {
                stray.extend(
                    colours
                        .into_iter()
                        .map(|colour| format!("{}: {colour}", file.display())),
                );
            }
        }
        (scale, px, stray)
    }

    #[test]
    fn views_use_theme_tokens_for_colours_and_lengths() {
        let (scale, px, stray) = survey();
        assert!(
            stray.is_empty(),
            "colour literals outside the theme: {stray:#?}"
        );
        assert!(
            scale <= SCALE_BASELINE,
            "{scale} bare scale(<number>) calls, above the baseline of {SCALE_BASELINE}: \
             name the length with a metric or a spacing token"
        );
        assert!(
            px <= PX_BASELINE,
            "{px} bare px(<number>) calls, above the baseline of {PX_BASELINE}: name the \
             length with a metric or a spacing token"
        );
    }

    #[test]
    fn the_guard_reads_calls_and_skips_tests_strings_and_comments() {
        let source = "\
            fn view() { div().w(px(4.0)).h(metrics.scale(12.0)).gap(px(spacing::TIGHT)) }\n\
            // px(9.0) in a comment\n\
            fn named() { let _ = \"px(3.0) in a string\"; let _ = rgb(0x123456); }\n\
            #[cfg(test)]\n\
            mod tests {\n\
                fn t() { px(1.0); scale(2.0); }\n\
            }\n\
            fn after() { metrics.scale(-1.5); my_px(2.0); }\n\
            fn zero() { div().min_w(px(0.0)).top(px(0.)).left(px(0)).w(px(0.5)) }\n";
        let (scale, px, colours) = tally(&non_test_code(source));
        assert_eq!(scale, 2, "scale(12.0) and scale(-1.5)");
        assert_eq!(px, 2, "px(4.0) and px(0.5); a zero is not a length");
        assert_eq!(colours.len(), 2, "rgb(0x…) and its hex value: {colours:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Appearance, Elevation, Enter, Motion, StatusMark, Token, Tone, contrast, dark,
        light::{self, TERMINAL},
        palette, radius, spacing, type_scale,
    };
    use contrast::apca;
    use gpui::prelude::*;
    use gpui::px;

    /// Minimum contrast for body text (WCAG AA).
    const BODY: f64 = 4.5;
    /// Minimum contrast for status dots, marks, focus rings and inactive controls.
    const GRAPHIC: f64 = 3.0;

    /// The five layers, floor first.
    const LAYERS: [(&str, Token); 5] = [
        ("canvas", palette::CANVAS),
        ("chrome", palette::CHROME),
        ("surface", palette::SURFACE),
        ("raised", palette::RAISED),
        ("overlay", palette::OVERLAY),
    ];

    /// The interaction fills: veils over whatever layer they are on.
    const VEILS: [(&str, Token); 3] = [
        ("hover", palette::SURFACE_HOVER),
        ("selected", palette::SURFACE_SELECTED),
        ("pressed", palette::SURFACE_PRESSED),
    ];

    /// Every surface a label can be drawn on: the layers, and each interaction fill
    /// laid over each layer - a hovered menu item, a chosen row in a dialog.
    fn surfaces() -> Vec<(String, Token)> {
        let mut surfaces: Vec<(String, Token)> = LAYERS
            .iter()
            .map(|(name, token)| ((*name).to_owned(), *token))
            .collect();
        for (veil, token) in VEILS {
            for (layer, under) in LAYERS {
                surfaces.push((format!("{veil} on {layer}"), token.over(under)));
            }
        }
        surfaces
    }

    fn assert_floor(name: &str, foreground: Token, background: Token, floor: f64) {
        let (dark, light) = contrast::both(foreground, background);
        assert!(dark >= floor, "dark {name} is {dark:.2}:1, below {floor}:1");
        assert!(
            light >= floor,
            "light {name} is {light:.2}:1, below {floor}:1"
        );
    }

    #[test]
    fn body_text_reaches_four_and_a_half_to_one_on_every_surface_in_both_palettes() {
        // Muted is included: hints, counts and the status bar also sit on a pressed
        // row, so "muted" is not an exemption from the body floor. The status tones
        // are words too ("Connected", "Failed"), so they keep the same floor.
        let text = [
            ("primary", palette::TEXT_PRIMARY),
            ("secondary", palette::TEXT_SECONDARY),
            ("muted", palette::TEXT_MUTED),
            ("accent", palette::ACCENT),
            ("positive", palette::POSITIVE),
            ("warning", palette::WARNING),
            ("danger", palette::DANGER),
            ("info", palette::INFO),
            ("planned", palette::PLANNED),
            ("syntax keyword", palette::SYNTAX_KEYWORD),
            ("syntax string", palette::SYNTAX_STRING),
            ("syntax comment", palette::SYNTAX_COMMENT),
            ("syntax number", palette::SYNTAX_NUMBER),
            ("syntax variable", palette::SYNTAX_VARIABLE),
            ("syntax key", palette::SYNTAX_KEY),
            ("syntax flag", palette::SYNTAX_FLAG),
        ];
        for (surface_name, surface) in surfaces() {
            for (text_name, token) in text {
                assert_floor(
                    &format!("{text_name} on {surface_name}"),
                    token,
                    surface,
                    BODY,
                );
            }
            assert_floor(
                &format!("the focus ring on {surface_name}"),
                palette::FOCUS_RING,
                surface,
                GRAPHIC,
            );
        }
    }

    #[test]
    fn a_placeholder_is_legible_yet_never_reads_as_a_typed_value() {
        // A hint sits in an empty field on a resting layer. It keeps the graphic floor
        // there, and it is a clear step below muted text, so "root" or "22" written as
        // a hint cannot be taken for a value the user entered.
        for (layer_name, layer) in LAYERS {
            assert_floor(
                &format!("placeholder on {layer_name}"),
                palette::TEXT_PLACEHOLDER,
                layer,
                GRAPHIC,
            );
            let (muted_dark, muted_light) = contrast::both(palette::TEXT_MUTED, layer);
            let (hint_dark, hint_light) = contrast::both(palette::TEXT_PLACEHOLDER, layer);
            assert!(
                muted_dark / hint_dark >= 1.4 && muted_light / hint_light >= 1.4,
                "the placeholder on {layer_name} is too close to muted text"
            );
        }
    }

    #[test]
    fn every_status_reads_on_its_own_tint_and_every_fill_carries_its_text() {
        for (name, text, fill) in [
            ("positive", palette::POSITIVE, palette::POSITIVE_TINT),
            ("warning", palette::WARNING, palette::WARNING_TINT),
            ("danger", palette::DANGER, palette::DANGER_TINT),
            ("info", palette::INFO, palette::INFO_TINT),
            ("on accent", palette::ON_ACCENT, palette::ACCENT),
            ("on accent hover", palette::ON_ACCENT, palette::ACCENT_HOVER),
            (
                "on accent pressed",
                palette::ON_ACCENT,
                palette::ACCENT_PRESSED,
            ),
            (
                "accent on tint",
                palette::ACCENT_ON_TINT,
                palette::ACCENT_TINT,
            ),
            ("on danger", palette::ON_DANGER, palette::DANGER_SOLID),
        ] {
            assert_floor(name, text, fill, BODY);
        }
        // An inactive control is still read, and an indicator is a graphic.
        assert_floor(
            "disabled text",
            palette::DISABLED_TEXT,
            palette::DISABLED_SURFACE,
            GRAPHIC,
        );
        assert_floor(
            "loading indicator",
            palette::LOADING_FILL,
            palette::LOADING_TRACK,
            GRAPHIC,
        );
    }

    #[test]
    fn the_light_palette_is_its_own_table_not_a_copy_of_the_dark_one() {
        for (name, token) in LAYERS
            .into_iter()
            .chain(VEILS)
            .chain([
                ("border", palette::BORDER),
                ("border strong", palette::BORDER_STRONG),
                ("text primary", palette::TEXT_PRIMARY),
                ("text secondary", palette::TEXT_SECONDARY),
                ("text muted", palette::TEXT_MUTED),
                ("accent", palette::ACCENT),
                ("accent hover", palette::ACCENT_HOVER),
                ("on accent", palette::ON_ACCENT),
                ("accent tint", palette::ACCENT_TINT),
                ("accent on tint", palette::ACCENT_ON_TINT),
                ("positive tint", palette::POSITIVE_TINT),
                ("warning tint", palette::WARNING_TINT),
                ("danger tint", palette::DANGER_TINT),
                ("positive", palette::POSITIVE),
                ("warning", palette::WARNING),
                ("danger", palette::DANGER),
                ("planned", palette::PLANNED),
            ])
            .chain(palette::HOST_INKS.map(|token| ("host ink", token)))
            .chain(palette::TAB_ACCENTS.map(|token| ("tab accent", token)))
        {
            assert_ne!(
                token.dark(),
                token.light(),
                "{name} draws one value in both palettes"
            );
        }
        // Light reads dark on light; dark reads light on dark.
        let floor = palette::CANVAS;
        assert!(
            contrast::relative_luminance(floor.light())
                > contrast::relative_luminance(palette::TEXT_PRIMARY.light())
        );
        assert!(
            contrast::relative_luminance(floor.dark())
                < contrast::relative_luminance(palette::TEXT_PRIMARY.dark())
        );
        assert_eq!(palette::CANVAS.value(Appearance::Dark), dark::CANVAS);
        assert_eq!(palette::CANVAS.value(Appearance::Light), light::CANVAS);
    }

    #[test]
    fn the_dark_layers_climb_from_the_floor_to_the_dialog() {
        // In the dark each layer is at least as light as the one under it - the chrome
        // is the panel layer - and the floor, the panel, the floating layer and the
        // dialog each step up, so a menu or a dialog is told apart even where its
        // shadow does not show.
        for pair in LAYERS.windows(2) {
            let (below_name, below) = pair[0];
            let (above_name, above) = pair[1];
            assert!(
                contrast::relative_luminance(above.dark())
                    >= contrast::relative_luminance(below.dark()),
                "dark {above_name} is below {below_name}"
            );
        }
        for (below, above) in [
            (palette::CANVAS, palette::SURFACE),
            (palette::SURFACE, palette::RAISED),
            (palette::RAISED, palette::OVERLAY),
        ] {
            assert!(
                contrast::relative_luminance(above.dark())
                    > contrast::relative_luminance(below.dark()),
                "dark {above:x} does not step up from {below:x}"
            );
        }
        // In the light the panels are one step greyer than the floor and whatever
        // floats is white, so it stands on both.
        assert_ne!(palette::SURFACE.light(), palette::CANVAS.light());
        for floating in [palette::RAISED, palette::OVERLAY] {
            for under in [palette::CANVAS, palette::SURFACE] {
                assert!(
                    contrast::relative_luminance(floating.light())
                        > contrast::relative_luminance(under.light()),
                    "light {floating:x} does not stand on {under:x}"
                );
            }
        }
    }

    #[test]
    fn the_interaction_fills_and_hairlines_are_the_documented_blends() {
        // Token v2 (ADR-1): hover, selected and pressed are white (dark) or black
        // (light) veils at a few percent, drawn see-through over whatever layer they
        // are on; the two hairlines are the same inks laid over the panel, held as the
        // opaque result. This keeps the tables and the design document in step.
        for (name, token, dark_alpha, light_alpha) in [
            ("hover", palette::SURFACE_HOVER, 0.05, 0.04),
            ("selected", palette::SURFACE_SELECTED, 0.08, 0.06),
            ("pressed", palette::SURFACE_PRESSED, 0.10, 0.08),
        ] {
            assert!(!token.is_opaque(), "{name} is a veil");
            assert_eq!(token.dark(), 0xffffff, "dark {name} is white");
            assert_eq!(token.light(), 0x000000, "light {name} is black");
            assert!((f64::from(token.alpha(Appearance::Dark)) - dark_alpha).abs() < 1e-6);
            assert!((f64::from(token.alpha(Appearance::Light)) - light_alpha).abs() < 1e-6);
            // Over the panel the veil is the documented blend.
            assert_eq!(
                token.over(palette::SURFACE).dark(),
                over(0xffffff, dark_alpha, palette::SURFACE.dark()),
                "dark {name}"
            );
            assert_eq!(
                token.over(palette::SURFACE).light(),
                over(0x000000, light_alpha, palette::SURFACE.light()),
                "light {name}"
            );
        }
        let surface_dark = palette::SURFACE.dark();
        let surface_light = palette::SURFACE.light();
        for (name, token, dark_alpha, light_alpha) in [
            ("border", palette::BORDER, 0.07, 0.08),
            ("border strong", palette::BORDER_STRONG, 0.12, 0.14),
        ] {
            assert_eq!(
                token.dark(),
                over(0xffffff, dark_alpha, surface_dark),
                "dark {name}"
            );
            assert_eq!(
                token.light(),
                over(0x000000, light_alpha, surface_light),
                "light {name}"
            );
        }
        // The terminal's selection is the accent over the terminal's own background.
        let dark_terminal_bg = rgb_u32(shellune_terminal::palette::BACKGROUND);
        let light_terminal_bg = light_terminal_color(dark_terminal_bg);
        assert_eq!(
            palette::SELECTION.dark(),
            over(dark::ACCENT, 0.32, dark_terminal_bg)
        );
        assert_eq!(
            palette::SELECTION.light(),
            over(light::ACCENT, 0.22, light_terminal_bg)
        );
    }

    /// The least lightness step, as a contrast ratio, that reads as "this changed":
    /// a hovered item against its layer, a tag against the row it is on.
    const FILL_STEP: f64 = 1.08;

    #[test]
    fn every_interaction_fill_stands_off_every_layer_it_is_drawn_on() {
        // The fills were once opaque blends over the panel. On a menu or a dialog the
        // dark hover came out at 1.01:1 against the layer, so a hovered menu item or
        // a dialog's ghost button did not change, and a tag (the selected fill) on a
        // chosen row (the same fill) vanished. As veils each one steps off whatever
        // it is on.
        for (layer_name, layer) in LAYERS {
            for (veil_name, veil) in VEILS {
                let (dark, light) = contrast::both(veil.over(layer), layer);
                assert!(
                    dark >= FILL_STEP && light >= FILL_STEP,
                    "{veil_name} on {layer_name} is {dark:.3}:1 dark and {light:.3}:1 \
                     light against the layer"
                );
            }
            // A tag on a chosen row: the selected fill over the selected fill.
            let row = palette::SURFACE_SELECTED.over(layer);
            let tag = palette::SURFACE_SELECTED.over(row);
            let (dark, light) = contrast::both(tag, row);
            assert!(
                dark >= FILL_STEP && light >= FILL_STEP,
                "a tag on a chosen row on {layer_name} is {dark:.3}:1 / {light:.3}:1"
            );
        }
    }

    #[test]
    fn the_light_warning_and_danger_tints_are_cool_near_neutral_washes() {
        // ADR-1: the light tints no longer paint a whole block beige or pink. Each is
        // a near-neutral wash (little spread between channels) whose blue is not below
        // its red, so it reads cool; the tone itself keeps its contrast on it.
        for (name, tint) in [
            ("warning", palette::WARNING_TINT),
            ("danger", palette::DANGER_TINT),
        ] {
            let [_, r, g, b] = tint.light().to_be_bytes();
            let spread = u8::max(u8::max(r, g), b) - u8::min(u8::min(r, g), b);
            assert!(
                spread <= 6,
                "light {name} tint {:06x} is not neutral",
                tint.light()
            );
            assert!(b >= r, "light {name} tint {:06x} is warm", tint.light());
        }
    }

    #[test]
    fn the_sunken_well_and_the_subtle_hairline_sit_between_their_neighbours() {
        // ADR-1: the sunken well read-only text sits in is a step below the panel and
        // keeps every word legible; the subtle hairline is quieter than the border but
        // still steps off the card it divides.
        let text = [
            ("primary", palette::TEXT_PRIMARY),
            ("secondary", palette::TEXT_SECONDARY),
            ("muted", palette::TEXT_MUTED),
            ("accent", palette::ACCENT),
            ("danger", palette::DANGER),
            ("warning", palette::WARNING),
        ];
        for (name, token) in text {
            assert_floor(
                &format!("{name} on the sunken well"),
                token,
                palette::SURFACE_SUNKEN,
                BODY,
            );
        }
        type Value = fn(Token) -> u32;
        let values: [(&str, Value); 2] = [("dark", Token::dark), ("light", Token::light)];
        for (palette_name, value_of) in values {
            let lum = |token: Token| contrast::relative_luminance(value_of(token));
            assert_ne!(
                value_of(palette::SURFACE_SUNKEN),
                value_of(palette::CARD),
                "{palette_name} sunken is the card"
            );
            // The subtle hairline is between the card and the regular border.
            let card = lum(palette::CARD);
            let subtle = lum(palette::BORDER_SUBTLE);
            let border = lum(palette::BORDER);
            assert!(
                (card - subtle).abs() < (card - border).abs(),
                "{palette_name} subtle hairline is not quieter than the border"
            );
            assert!(
                (card - subtle).abs() > 0.0,
                "{palette_name} subtle hairline vanishes on the card"
            );
        }
        // In the dark the well is below the panel; in the light it is a grey step
        // under the white card.
        assert!(
            contrast::relative_luminance(palette::SURFACE_SUNKEN.dark())
                < contrast::relative_luminance(palette::SURFACE.dark())
        );
        assert!(
            contrast::relative_luminance(palette::SURFACE_SUNKEN.light())
                < contrast::relative_luminance(palette::CARD.light())
        );
    }

    #[test]
    fn a_veil_is_drawn_see_through_and_composites_to_an_opaque_colour() {
        super::set_appearance(Appearance::Dark);
        let hover = super::swatch(palette::SURFACE_HOVER);
        assert!((hover.a - 0.05).abs() < 1e-6, "{hover:?}");
        assert!((super::swatch(palette::CANVAS).a - 1.0).abs() < f32::EPSILON);
        let laid = super::swatch_over(palette::SURFACE_SELECTED, palette::SURFACE);
        assert!((laid.a - 1.0).abs() < f32::EPSILON);
        assert!(palette::SURFACE_SELECTED.over(palette::OVERLAY).is_opaque());
        assert_eq!(palette::CANVAS.over(palette::OVERLAY), palette::CANVAS);
    }

    /// What one colour looks like laid over another, per sRGB channel.
    fn over(top: u32, alpha: f64, under: u32) -> u32 {
        let channel = |shift: u32| {
            let top = f64::from((top >> shift) & 0xff);
            let under = f64::from((under >> shift) & 0xff);
            (top * alpha + under * (1.0 - alpha)).round() as u32
        };
        channel(16) << 16 | channel(8) << 8 | channel(0)
    }

    #[test]
    fn the_scrim_dims_the_page_it_covers() {
        for (name, appearance, alpha, scrim, canvas) in [
            (
                "dark",
                Appearance::Dark,
                super::SCRIM_ALPHA_DARK,
                palette::SCRIM.dark(),
                palette::CANVAS.dark(),
            ),
            (
                "light",
                Appearance::Light,
                super::SCRIM_ALPHA_LIGHT,
                palette::SCRIM.light(),
                palette::CANVAS.light(),
            ),
        ] {
            super::set_appearance(appearance);
            let covered = over(scrim, f64::from(alpha), canvas);
            assert!(
                (super::scrim().a - alpha).abs() < f32::EPSILON,
                "the {name} backdrop is drawn at the documented alpha"
            );
            let before = contrast::relative_luminance(canvas);
            let after = contrast::relative_luminance(covered);
            assert!(
                after <= before * 0.85,
                "the {name} scrim leaves the page at {after:.4} of its {before:.4} luminance"
            );
        }
        super::set_appearance(Appearance::Dark);
    }

    #[test]
    fn the_chrome_stays_neutral_and_only_the_accent_carries_hue() {
        let mut neutral = surfaces();
        neutral.extend(
            [
                ("border", palette::BORDER),
                ("border strong", palette::BORDER_STRONG),
                ("border subtle", palette::BORDER_SUBTLE),
                ("surface sunken", palette::SURFACE_SUNKEN),
                ("text primary", palette::TEXT_PRIMARY),
                ("text secondary", palette::TEXT_SECONDARY),
                ("text muted", palette::TEXT_MUTED),
                ("text placeholder", palette::TEXT_PLACEHOLDER),
                ("disabled surface", palette::DISABLED_SURFACE),
                ("disabled text", palette::DISABLED_TEXT),
                ("loading track", palette::LOADING_TRACK),
            ]
            .map(|(name, token)| (name.to_owned(), token)),
        );
        for (name, token) in neutral {
            for (palette_name, value) in [("dark", token.dark()), ("light", token.light())] {
                let [_, r, g, b] = value.to_be_bytes();
                let spread = u8::max(u8::max(r, g), b) - u8::min(u8::min(r, g), b);
                assert!(
                    spread <= 14,
                    "{palette_name} {name} is {value:06x}, a {spread}-step hue in the chrome"
                );
            }
        }
        // The one identity colour is the logo's periwinkle: blue is its strongest channel
        // and green never drops below red, so the accent cannot turn violet or magenta
        // in a regular control.
        for (name, token) in [
            ("accent", palette::ACCENT),
            ("accent hover", palette::ACCENT_HOVER),
            ("accent pressed", palette::ACCENT_PRESSED),
        ] {
            for (palette_name, value) in [("dark", token.dark()), ("light", token.light())] {
                let [_, r, g, b] = value.to_be_bytes();
                assert!(
                    b > g && g >= r,
                    "{palette_name} {name} is {value:06x}, which is not the logo's periwinkle"
                );
                assert!(
                    b - g >= 0x40,
                    "{palette_name} {name} is {value:06x}, which drifts towards cyan"
                );
            }
        }
    }

    #[test]
    fn elevation_rises_level_by_level() {
        let reach = |level: Elevation| {
            level
                .shadows()
                .iter()
                .map(|shadow| f32::from(shadow.blur_radius) + f32::from(shadow.offset.y))
                .fold(0.0_f32, f32::max)
        };
        let ink = |level: Elevation| {
            level
                .shadows()
                .iter()
                .map(|shadow| shadow.color.a)
                .fold(0.0_f32, f32::max)
        };
        for appearance in [Appearance::Dark, Appearance::Light] {
            super::set_appearance(appearance);
            assert!(Elevation::Flat.shadows().is_empty());
            assert!(reach(Elevation::Raised) < reach(Elevation::Overlay));
            assert!(ink(Elevation::Raised) <= ink(Elevation::Overlay));
            // Raised is the soft 0 1 2 and the overlay reaches 0 16 40.
            assert!((reach(Elevation::Raised) - 3.0).abs() < f32::EPSILON);
            assert!((reach(Elevation::Overlay) - 56.0).abs() < f32::EPSILON);
        }
        // A shadow on the dark floor stays faint: the layers are told apart by fill
        // and edge there.
        super::set_appearance(Appearance::Dark);
        assert!(
            ink(Elevation::Overlay) <= 0.4,
            "the dark shadow is not faint"
        );
    }

    #[test]
    fn motion_durations_step_from_fast_to_slow() {
        assert_eq!(Motion::FAST.as_millis(), 120);
        assert_eq!(Motion::BASE.as_millis(), 200);
        assert_eq!(Motion::SLOW.as_millis(), 300);
        assert!(Enter::Rise.duration() < Enter::Settle.duration());
        let ease = super::ease_out();
        assert!(ease(0.0).abs() < f32::EPSILON && (ease(1.0) - 1.0).abs() < f32::EPSILON);
        assert!(ease(0.5) > 0.5, "the entrance decelerates");
        // Ease-out-cubic: 1 - (1 - t)^3.
        assert!((ease(0.5) - 0.875).abs() < 1e-6);
    }

    #[test]
    fn a_delayed_entrance_holds_still_then_follows_the_same_curve() {
        let wait = 40.0 / 340.0;
        assert!(super::delayed_ease_out(0.0, wait).abs() < f32::EPSILON);
        assert!(super::delayed_ease_out(wait, wait).abs() < f32::EPSILON);
        assert!((super::delayed_ease_out(1.0, wait) - 1.0).abs() < f32::EPSILON);
        let halfway = wait + (1.0 - wait) / 2.0;
        assert!((super::delayed_ease_out(halfway, wait) - 0.875).abs() < 1e-5);
        assert!(
            (super::delayed_ease_out(0.5, 0.0) - super::ease_out()(0.5)).abs() < f32::EPSILON,
            "without a wait it is the plain entrance"
        );
    }

    #[test]
    fn the_system_can_only_take_motion_away() {
        assert_eq!(Motion::Full.with_system(false), Motion::Full);
        assert_eq!(Motion::Full.with_system(true), Motion::Reduced);
        assert_eq!(Motion::Reduced.with_system(false), Motion::Reduced);
        assert_eq!(Motion::Reduced.with_system(true), Motion::Reduced);
        assert!(
            Motion::PULSE > Motion::SLOW,
            "a pulse beats slower than an entrance"
        );
        // Tests never read the machine they run on.
        assert!(!super::system_reduces_motion());
        super::fake_system_reduces_motion(true);
        assert!(super::system_reduces_motion());
        super::fake_system_reduces_motion(false);
    }

    /// Check the style that reaches layout on every animation frame.
    #[derive(gpui::IntoElement)]
    struct EnteringSurface(gpui::Div);

    impl gpui::Styled for EnteringSurface {
        fn style(&mut self) -> &mut gpui::StyleRefinement {
            self.0.style()
        }
    }

    impl gpui::RenderOnce for EnteringSurface {
        fn render(mut self, _: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
            assert_eq!(self.style().opacity.unwrap_or(1.0), 1.0);
            self.0
        }
    }

    /// One object entering over a 200 px block, placed by `place`.
    struct Entrance {
        kind: Enter,
        place: fn(gpui::Div) -> gpui::Div,
    }

    impl gpui::Render for Entrance {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let object =
                (self.place)(gpui::div().size(px(50.0))).debug_selector(|| "entering".to_owned());
            gpui::div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .child(gpui::div().h(px(200.0)).w_full().flex_none())
                .child(super::enter(EnteringSurface(object), "entering", self.kind))
                .child(
                    gpui::div()
                        .h(px(20.0))
                        .w_full()
                        .flex_none()
                        .debug_selector(|| "after".to_owned()),
                )
        }
    }

    fn entering_bounds(
        cx: &mut gpui::TestAppContext,
        kind: Enter,
        place: fn(gpui::Div) -> gpui::Div,
    ) -> (gpui::Bounds<gpui::Pixels>, gpui::Bounds<gpui::Pixels>) {
        super::set_motion(Motion::Full);
        let (_view, cx) = cx.add_window_view(move |_window, _cx| Entrance { kind, place });
        cx.simulate_resize(gpui::size(px(400.0), px(400.0)));
        cx.run_until_parked();
        (
            cx.debug_bounds("entering").expect("the object is drawn"),
            cx.debug_bounds("after").expect("its sibling is drawn"),
        )
    }

    #[gpui::test]
    fn an_entrance_keeps_an_anchored_object_out_of_the_flow(cx: &mut gpui::TestAppContext) {
        for kind in [Enter::Rise, Enter::Settle] {
            // Anchored by its top edge, like a menu under a button.
            let (object, _) = entering_bounds(cx, kind, |object| {
                object.absolute().top(px(40.0)).left(px(30.0))
            });
            assert_eq!(
                object.left(),
                px(30.0),
                "{kind:?} moved the object sideways"
            );
            assert!(
                (f32::from(object.top()) - 40.0).abs() <= kind.travel().abs(),
                "{kind:?} dropped the anchored object back into the flow: {object:?}"
            );
            // Anchored by its bottom edge, like a toast stack.
            let (object, _) = entering_bounds(cx, kind, |object| {
                object.absolute().bottom(px(40.0)).right(px(30.0))
            });
            assert_eq!(object.right(), px(370.0));
            assert!(
                (f32::from(object.bottom()) - 360.0).abs() <= kind.travel().abs(),
                "{kind:?} lost the bottom anchor: {object:?}"
            );
        }
        super::set_motion(Motion::Full);
    }

    #[gpui::test]
    fn an_entrance_in_the_flow_does_not_push_its_siblings(cx: &mut gpui::TestAppContext) {
        for kind in [Enter::Rise, Enter::Settle] {
            let (object, after) = entering_bounds(cx, kind, |object| object);
            assert!(
                (f32::from(object.top()) - 200.0).abs() <= kind.travel().abs(),
                "{kind:?}: {object:?}"
            );
            assert_eq!(after.top(), px(250.0), "{kind:?} moved the next sibling");
        }
    }

    #[test]
    fn reduced_motion_draws_an_entrance_in_its_final_place() {
        super::set_motion(Motion::Reduced);
        let _ = super::enter(gpui::div(), "still", Enter::Rise);
        super::set_motion(Motion::Full);
        let _ = super::enter(gpui::div(), "moving", Enter::Settle);
        assert!(super::motion_allowed());
    }

    #[test]
    fn radii_and_type_grow_with_the_object() {
        let radii = [radius::SMALL, radius::MEDIUM, radius::LARGE, radius::XLARGE];
        // The UI/UX redesign (ADR-1) raised controls 8→10, cards 12→14 and dialogs
        // 16→18; tags keep 6 so a chip in a card still has the tighter corner.
        assert_eq!(radii, [6.0, 10.0, 14.0, 18.0]);
        assert!(radii.windows(2).all(|pair| pair[0] < pair[1]));
        let sizes = [
            type_scale::CAPTION,
            type_scale::BODY,
            type_scale::EMPHASIS,
            type_scale::TITLE,
            type_scale::HEADING,
            type_scale::HERO,
        ];
        assert_eq!(sizes, [12.0, 14.0, 15.0, 17.0, 24.0, 32.0]);
        let steps = [
            spacing::HALF,
            spacing::HAIRLINE,
            spacing::NARROW,
            spacing::TIGHT,
            spacing::SNUG,
            spacing::BASE,
            spacing::WIDE,
            spacing::LOOSE,
            spacing::SPACIOUS,
        ];
        assert_eq!(steps, [2.0, 4.0, 6.0, 8.0, 12.0, 16.0, 20.0, 24.0, 32.0]);
        let metrics = super::Metrics::new(super::Zoom::Comfortable);
        assert!(metrics.heading_size() > super::Metrics::default().heading_size());
        assert_eq!(metrics.label_size(), metrics.body_size());
        assert_eq!(metrics.medium_weight(), gpui::FontWeight::MEDIUM);
        let regular = super::Metrics::default();
        assert_eq!(
            [
                regular.compact_control_height(),
                regular.control_height(),
                regular.large_control_height(),
            ],
            [gpui::px(28.0), gpui::px(32.0), gpui::px(36.0)]
        );
    }

    #[test]
    fn every_tone_has_a_mark_of_its_own() {
        let tones = [
            Tone::Neutral,
            Tone::Accent,
            Tone::Positive,
            Tone::Warning,
            Tone::Danger,
            Tone::Planned,
            Tone::Info,
        ];
        let mut marks: Vec<StatusMark> = tones.iter().map(|tone| tone.mark()).collect();
        let count = marks.len();
        marks.sort_by_key(|mark| *mark as u8);
        marks.dedup();
        assert_eq!(count, marks.len(), "two tones are drawn with one mark");
    }

    fn rgb_u32(color: shellune_terminal::Rgb) -> u32 {
        (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
    }

    fn light_terminal_color(dark: u32) -> u32 {
        TERMINAL
            .iter()
            .find(|(from, _)| *from == dark)
            .map(|(_, to)| *to)
            .unwrap_or_else(|| panic!("missing light terminal mapping for {dark:06x}"))
    }

    #[test]
    fn the_light_terminal_maps_every_slot_with_readable_contrast() {
        let dark_bg = rgb_u32(shellune_terminal::palette::BACKGROUND);
        let dark_fg = rgb_u32(shellune_terminal::palette::FOREGROUND);
        let dark_cursor = rgb_u32(shellune_terminal::palette::CURSOR);
        assert_eq!(
            TERMINAL.len(),
            19,
            "light::TERMINAL must map foreground, background, cursor and 16 ANSI slots"
        );
        let light_bg = light_terminal_color(dark_bg);
        let light_fg = light_terminal_color(dark_fg);
        let light_cursor = light_terminal_color(dark_cursor);
        let [_, r, g, b] = light_cursor.to_be_bytes();
        assert!(
            g > r && b > r,
            "light cursor {light_cursor:06x} lost its accent"
        );
        assert!(
            contrast::ratio(light_fg, light_bg) >= BODY,
            "light terminal foreground is {:.2}:1 on background",
            contrast::ratio(light_fg, light_bg)
        );
        assert!(
            contrast::ratio(light_cursor, light_bg) >= BODY,
            "light terminal cursor is {:.2}:1 on background",
            contrast::ratio(light_cursor, light_bg)
        );
        let ansi =
            |slot: usize| light_terminal_color(rgb_u32(shellune_terminal::palette::ANSI[slot]));
        // The colours programs write text in: APCA Lc 60, the floor for content text.
        for slot in (1..=6).chain(9..=14) {
            if slot <= 6 {
                assert!(
                    contrast::ratio(ansi(slot), light_bg) >= BODY,
                    "light ANSI[{slot}] contrast"
                );
            }
            let lc = apca(ansi(slot), light_bg);
            assert!(
                lc >= 60.0,
                "light terminal ANSI[{slot}] ({:06x}) is Lc {lc:.1} on the background",
                ansi(slot)
            );
        }
        // Bright black is the quiet grey of hints and autosuggestions: readable, and
        // clearly quieter than the default text.
        let quiet = apca(ansi(8), light_bg);
        assert!(
            (45.0..apca(light_fg, light_bg) - 15.0).contains(&quiet),
            "bright black is Lc {quiet:.1}"
        );
        // Black stays dark and white stays light, so the pairs a prompt or a status
        // line paints (white on black, black on white) read in the light terminal too.
        for (black, white) in [(0, 7), (0, 15), (8, 15)] {
            let lc = apca(ansi(white), ansi(black)).abs();
            assert!(
                lc >= 60.0,
                "ANSI[{white}] on ANSI[{black}] is Lc {lc:.1} in the light terminal"
            );
        }
    }

    #[test]
    fn resolve_effective_density_adapts_across_viewports_and_overrides() {
        use super::{EffectiveDensity, UiDensity, resolve_effective_density};

        // 1920x1080 @ 100% -> Regular desktop density
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 1920.0, 1080.0, 1.0),
            EffectiveDensity::Regular
        );
        // 1536x864 @ 125% (1080p laptop @125%) -> Compact
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 1536.0, 864.0, 1.25),
            EffectiveDensity::Compact
        );
        // 1280x720 @ 150% (1080p laptop @150%) -> Compact
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 1280.0, 720.0, 1.5),
            EffectiveDensity::Compact
        );
        // 720x480 narrow window -> Compact
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 720.0, 480.0, 1.0),
            EffectiveDensity::Compact
        );
        // 2560x1440 QHD and HiDPI 4K (1920x1080 @ 2.0) -> Comfortable
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 2560.0, 1440.0, 1.0),
            EffectiveDensity::Comfortable
        );
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 2560.0, 1440.0, 2.0),
            EffectiveDensity::Comfortable
        );
        assert_eq!(
            resolve_effective_density(UiDensity::Auto, 1920.0, 1080.0, 2.0),
            EffectiveDensity::Comfortable
        );

        // Manual overrides ignore viewport & scale factor.
        for (choice, expected) in [
            (UiDensity::Compact, EffectiveDensity::Compact),
            (UiDensity::Regular, EffectiveDensity::Regular),
            (UiDensity::Comfortable, EffectiveDensity::Comfortable),
        ] {
            assert_eq!(
                resolve_effective_density(choice, 2560.0, 1440.0, 2.0),
                expected
            );
            assert_eq!(
                resolve_effective_density(choice, 720.0, 480.0, 1.0),
                expected
            );
            assert_eq!(UiDensity::from_id(choice.id()), Some(choice));
        }
        assert_eq!(UiDensity::from_id("auto"), Some(UiDensity::Auto));
        assert_eq!(UiDensity::from_id("unknown"), None);
    }

    #[test]
    fn density_decouples_chrome_and_spacing_from_text_scale() {
        use super::{EffectiveDensity, Metrics, Zoom};

        let compact = Metrics::with_density(Zoom::Regular, EffectiveDensity::Compact);
        let regular = Metrics::with_density(Zoom::Regular, EffectiveDensity::Regular);
        let comfortable = Metrics::with_density(Zoom::Regular, EffectiveDensity::Comfortable);

        // Typography stays identical across densities at the same text scale (100%).
        assert_eq!(compact.body_size(), regular.body_size());
        assert_eq!(regular.body_size(), comfortable.body_size());
        assert_eq!(compact.label_size(), regular.label_size());
        assert_eq!(compact.caption_size(), regular.caption_size());
        assert_eq!(compact.title_size(), regular.title_size());
        assert_eq!(compact.heading_size(), regular.heading_size());
        assert_eq!(compact.icon_size(), regular.icon_size());

        // Chrome, row heights, and spacing visibly tighten in Compact and expand in Comfortable.
        assert!(compact.header_height() < regular.header_height());
        assert!(regular.header_height() < comfortable.header_height());
        assert!(compact.list_row_height() < regular.list_row_height());
        assert!(regular.list_row_height() < comfortable.list_row_height());
        assert!(compact.list_row_min_height() < regular.list_row_min_height());
        assert!(regular.list_row_min_height() < comfortable.list_row_min_height());
        assert!(compact.toolbar_min_height() < regular.toolbar_min_height());
        assert!(regular.toolbar_min_height() < comfortable.toolbar_min_height());
        assert!(compact.control_height() < regular.control_height());
        assert!(regular.control_height() < comfortable.control_height());
        assert!(compact.space(spacing::BASE) < regular.space(spacing::BASE));
        assert!(regular.space(spacing::BASE) < comfortable.space(spacing::BASE));
        assert_eq!(compact.scale(spacing::BASE), regular.scale(spacing::BASE));

        // Thread-local density accessor tracks `set_density`.
        super::set_density(EffectiveDensity::Compact);
        assert_eq!(super::density(), EffectiveDensity::Compact);
        assert_eq!(super::metrics().density(), EffectiveDensity::Compact);
        super::set_density(EffectiveDensity::Regular);

        // Text scale independently scales typography without altering density.
        let small_text = Metrics::with_density(Zoom::Compact, EffectiveDensity::Compact);
        let large_text = Metrics::with_density(Zoom::Comfortable, EffectiveDensity::Compact);
        assert!(small_text.body_size() < compact.body_size());
        assert!(compact.body_size() < large_text.body_size());
        assert_eq!(small_text.zoom(), Zoom::Compact);
        assert_eq!(large_text.zoom(), Zoom::Comfortable);
        assert_eq!(small_text.density(), EffectiveDensity::Compact);
        assert_eq!(large_text.density(), EffectiveDensity::Compact);
    }

    #[test]
    fn hit_target_floor_and_scaled_radii_hold_across_all_density_and_zoom_pairs() {
        use super::{EffectiveDensity, HIT_TARGET, Metrics, Zoom};

        for density in EffectiveDensity::ALL {
            for zoom in Zoom::ALL {
                let m = Metrics::with_density(zoom, density);
                assert!(
                    m.hit_target() >= px(HIT_TARGET),
                    "hit_target below floor for ({zoom:?}, {density:?}): {:?}",
                    m.hit_target()
                );
                assert!(
                    m.compact_control_height() >= px(HIT_TARGET),
                    "compact_control_height below floor for ({zoom:?}, {density:?}): {:?}",
                    m.compact_control_height()
                );
                assert!(
                    m.control_height() >= px(HIT_TARGET),
                    "control_height below floor for ({zoom:?}, {density:?}): {:?}",
                    m.control_height()
                );
                assert!(
                    m.tab_height() >= px(HIT_TARGET),
                    "tab_height below floor for ({zoom:?}, {density:?}): {:?}",
                    m.tab_height()
                );
                assert!(
                    m.list_row_min_height() >= px(HIT_TARGET),
                    "list_row_min_height below floor for ({zoom:?}, {density:?}): {:?}",
                    m.list_row_min_height()
                );
                assert!(
                    m.toolbar_min_height() >= px(HIT_TARGET),
                    "toolbar_min_height below floor for ({zoom:?}, {density:?}): {:?}",
                    m.toolbar_min_height()
                );
                // Scaled radii remain strictly ordered within each density.
                assert!(m.radius_small() < m.radius_medium());
                assert!(m.radius_medium() < m.radius_large());
                assert!(m.radius_large() < m.radius_xlarge());
            }
        }

        let compact = Metrics::with_density(Zoom::Regular, EffectiveDensity::Compact);
        let regular = Metrics::with_density(Zoom::Regular, EffectiveDensity::Regular);
        let comfortable = Metrics::with_density(Zoom::Regular, EffectiveDensity::Comfortable);
        assert!(compact.radius_small() < regular.radius_small());
        assert!(regular.radius_small() < comfortable.radius_small());
        assert!(compact.radius_medium() < regular.radius_medium());
        assert!(regular.radius_medium() < comfortable.radius_medium());
        assert!(compact.radius_large() < regular.radius_large());
        assert!(regular.radius_large() < comfortable.radius_large());
        assert!(compact.radius_xlarge() < regular.radius_xlarge());
        assert!(regular.radius_xlarge() < comfortable.radius_xlarge());
    }
}
