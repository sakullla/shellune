//! Colour resolution for the terminal grid (R8).
//!
//! The terminal state keeps colours in the three forms a program can ask for —
//! named ANSI slots, 256-colour indices and direct RGB — and leaves resolution to
//! the renderer. This module turns every one of those into concrete RGB values so
//! the view never has to know how a colour was requested.
//!
//! Two sources are consulted in order: overrides the program itself set with OSC
//! 4/10/11/12, then the palette below. That order matters — an application that
//! redefines a slot expects its own colour, not ours.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// Default text colour, a cool off-white a step below white, for low glare on
/// [`BACKGROUND`].
pub const FOREGROUND: Rgb = Rgb {
    r: 0xdd,
    g: 0xe0,
    b: 0xe5,
};

/// Default terminal background, a deep ink slate; the dark shell's canvas is the same
/// colour, so a terminal reads as the window and not as a box inside it.
pub const BACKGROUND: Rgb = Rgb {
    r: 0x0e,
    g: 0x10,
    b: 0x14,
};

/// Default cursor colour, a calm sky blue matching the dark accent family.
pub const CURSOR: Rgb = Rgb {
    r: 0x8e,
    g: 0xb8,
    b: 0xfe,
};

/// The sixteen ANSI colours.
///
/// They are built in OKLCH rather than picked in sRGB, so the eye reads them as one
/// family: the six hues share one lightness band (yellow a little higher, which is
/// where it reads as yellow rather than olive) and one restrained chroma, so no
/// colour shouts over the others. Each bright slot is the same hue a clear step
/// lighter, not a paler copy. The tests check that every colour a program can use
/// as text stays readable on `BACKGROUND` and that the bright variants are lighter.
///
/// Readable is measured with APCA, which judges light-on-dark text fairly where WCAG
/// overstates it: every colour reaches Lc 60 (APCA's floor for content text) on the
/// background, and bright black - the grey of hints, comments and autosuggestions -
/// reaches Lc 45, so it reads as quieter than text without vanishing.
pub const ANSI: [Rgb; 16] = [
    Rgb {
        r: 0x35,
        g: 0x39,
        b: 0x41,
    },
    Rgb {
        r: 0xf8,
        g: 0x98,
        b: 0x92,
    },
    Rgb {
        r: 0x6b,
        g: 0xc9,
        b: 0x87,
    },
    Rgb {
        r: 0xe1,
        g: 0xb8,
        b: 0x56,
    },
    Rgb {
        r: 0x86,
        g: 0xb4,
        b: 0xf8,
    },
    Rgb {
        r: 0xd8,
        g: 0xa0,
        b: 0xe4,
    },
    Rgb {
        r: 0x59,
        g: 0xc4,
        b: 0xd4,
    },
    Rgb {
        r: 0xba,
        g: 0xbe,
        b: 0xc4,
    },
    Rgb {
        r: 0x94,
        g: 0x99,
        b: 0xa3,
    },
    Rgb {
        r: 0xfe,
        g: 0xa6,
        b: 0xa0,
    },
    Rgb {
        r: 0x71,
        g: 0xe1,
        b: 0x94,
    },
    Rgb {
        r: 0xfb,
        g: 0xcc,
        b: 0x5a,
    },
    Rgb {
        r: 0x96,
        g: 0xc0,
        b: 0xfe,
    },
    Rgb {
        r: 0xe7,
        g: 0xa1,
        b: 0xf7,
    },
    Rgb {
        r: 0x52,
        g: 0xdd,
        b: 0xf0,
    },
    Rgb {
        r: 0xf0,
        g: 0xf2,
        b: 0xf5,
    },
];

/// Resolves any cell colour against the current overrides.
#[must_use]
pub fn resolve(color: Color, colors: &Colors) -> Rgb {
    resolve_in(color, colors, FOREGROUND, BACKGROUND, CURSOR, &ANSI)
}

/// Resolves any cell colour against program overrides first, then a custom
/// foreground, background, cursor, and 16-colour ANSI palette while keeping the
/// xterm 16-255 indexed colours and explicit RGB values untouched.
#[must_use]
pub fn resolve_in(
    color: Color,
    colors: &Colors,
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
    ansi: &[Rgb; 16],
) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(index) => colors[index as usize].unwrap_or_else(|| indexed_in(index, ansi)),
        Color::Named(named) => colors[named]
            .unwrap_or_else(|| named_color_in(named, foreground, background, cursor, ansi)),
    }
}

/// The palette entry for a named colour.
///
/// The variants are matched by name rather than by discriminant: the numbering is
/// an implementation detail of the terminal model, and a colour that silently
/// resolved to the wrong slot would be a rendering bug nobody notices until a
/// program uses it.
#[must_use]
pub fn named_color(color: NamedColor) -> Rgb {
    named_color_in(color, FOREGROUND, BACKGROUND, CURSOR, &ANSI)
}

/// The palette entry for a named colour using custom theme slots.
#[must_use]
pub fn named_color_in(
    color: NamedColor,
    foreground: Rgb,
    background: Rgb,
    cursor: Rgb,
    ansi: &[Rgb; 16],
) -> Rgb {
    match color {
        NamedColor::Black => ansi[0],
        NamedColor::Red => ansi[1],
        NamedColor::Green => ansi[2],
        NamedColor::Yellow => ansi[3],
        NamedColor::Blue => ansi[4],
        NamedColor::Magenta => ansi[5],
        NamedColor::Cyan => ansi[6],
        NamedColor::White => ansi[7],
        NamedColor::BrightBlack => ansi[8],
        NamedColor::BrightRed => ansi[9],
        NamedColor::BrightGreen => ansi[10],
        NamedColor::BrightYellow => ansi[11],
        NamedColor::BrightBlue => ansi[12],
        NamedColor::BrightMagenta => ansi[13],
        NamedColor::BrightCyan => ansi[14],
        NamedColor::BrightWhite => ansi[15],
        NamedColor::Background => background,
        NamedColor::Cursor => cursor,
        // The dim variants exist so a program can ask for "regular but dimmer"
        // without knowing the palette; halving the regular colour is what the
        // reference terminals do.
        NamedColor::DimBlack => dim(ansi[0]),
        NamedColor::DimRed => dim(ansi[1]),
        NamedColor::DimGreen => dim(ansi[2]),
        NamedColor::DimYellow => dim(ansi[3]),
        NamedColor::DimBlue => dim(ansi[4]),
        NamedColor::DimMagenta => dim(ansi[5]),
        NamedColor::DimCyan => dim(ansi[6]),
        NamedColor::DimWhite => dim(ansi[7]),
        NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
            foreground
        }
    }
}

/// The colour for a 256-colour index.
///
/// Indices 0-15 are the ANSI palette, 16-231 the 6×6×6 cube and 232-255 the
/// grey ramp; this is the layout xterm defines, so a program that picks index 196
/// gets the same red strip everywhere.
#[must_use]
pub fn indexed(index: u8) -> Rgb {
    indexed_in(index, &ANSI)
}

/// The colour for a 256-colour index using a custom 16-colour ANSI palette for
/// slots `0..=15` and the standard xterm cube and grey ramp for `16..=255`.
#[must_use]
pub fn indexed_in(index: u8, ansi: &[Rgb; 16]) -> Rgb {
    match index {
        0..=15 => ansi[index as usize],
        16..=231 => {
            let index = index - 16;
            let steps = [0u8, 95, 135, 175, 215, 255];
            Rgb {
                r: steps[(index / 36) as usize],
                g: steps[((index % 36) / 6) as usize],
                b: steps[(index % 6) as usize],
            }
        }
        _ => {
            let level = 8 + (index - 232) * 10;
            Rgb {
                r: level,
                g: level,
                b: level,
            }
        }
    }
}

/// The same hue at roughly half the luminance.
#[must_use]
pub const fn dim(color: Rgb) -> Rgb {
    Rgb {
        r: color.r / 2,
        g: color.g / 2,
        b: color.b / 2,
    }
}

/// Converts a packed `0xRRGGBB` integer into an [`Rgb`] colour.
#[must_use]
pub const fn from_rgb_u32(value: u32) -> Rgb {
    Rgb {
        r: ((value >> 16) & 0xff) as u8,
        g: ((value >> 8) & 0xff) as u8,
        b: (value & 0xff) as u8,
    }
}

/// Packs an [`Rgb`] colour into a `0xRRGGBB` integer.
#[must_use]
pub const fn to_rgb_u32(color: Rgb) -> u32 {
    ((color.r as u32) << 16) | ((color.g as u32) << 8) | (color.b as u32)
}

/// The CSS style value for a colour, used when a view needs a string.
#[must_use]
pub fn to_hex(color: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Rgb) -> f64 {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
    }

    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        let (lighter, darker) = if a > b { (a, b) } else { (b, a) };
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn every_ansi_colour_is_readable_on_the_terminal_background() {
        for (index, color) in ANSI.iter().enumerate() {
            let ratio = contrast(*color, BACKGROUND);
            // Slot 0 is the "black" a program paints backgrounds with; it is not
            // expected to be readable as text, so it is checked separately.
            if index == 0 {
                assert!(ratio < 4.5, "slot 0 must stay a dark background colour");
                continue;
            }
            assert!(
                ratio >= 4.5,
                "ANSI colour {index} is {ratio:.2}:1 on the terminal background"
            );
        }
    }

    fn apca(text: Rgb, background: Rgb) -> f64 {
        let screen = |c: Rgb| {
            let ch = |v: u8| (f64::from(v) / 255.0).powf(2.4);
            let y = 0.212_672_9 * ch(c.r) + 0.715_152_2 * ch(c.g) + 0.072_175 * ch(c.b);
            if y > 0.022 {
                y
            } else {
                y + (0.022 - y).powf(1.414)
            }
        };
        let (text, background) = (screen(text), screen(background));
        if background > text {
            let s = (background.powf(0.56) - text.powf(0.57)) * 1.14;
            if s < 0.1 { 0.0 } else { (s - 0.027) * 100.0 }
        } else {
            let s = (background.powf(0.65) - text.powf(0.62)) * 1.14;
            if s > -0.1 { 0.0 } else { (s + 0.027) * 100.0 }
        }
    }

    #[test]
    fn every_ansi_colour_meets_the_apca_content_floor() {
        for slot in (1..=7).chain(9..=15) {
            let lc = apca(ANSI[slot], BACKGROUND).abs();
            assert!(
                lc >= 60.0,
                "ANSI colour {slot} is Lc {lc:.1} on the background"
            );
        }
        let quiet = apca(ANSI[8], BACKGROUND).abs();
        assert!(
            quiet >= 45.0,
            "bright black is Lc {quiet:.1} on the background"
        );
        let text = apca(FOREGROUND, BACKGROUND).abs();
        assert!(text >= 75.0, "the default text is Lc {text:.1}");
    }

    #[test]
    fn bright_slots_are_lighter_than_the_regular_ones() {
        for slot in 0..8 {
            let regular = luminance(ANSI[slot]);
            let bright = luminance(ANSI[slot + 8]);
            assert!(
                bright > regular,
                "bright slot {slot} is not lighter than its regular counterpart"
            );
        }
    }

    #[test]
    fn direct_rgb_wins_over_the_palette() {
        let colors = Colors::default();
        let rgb = Rgb { r: 1, g: 2, b: 3 };
        assert_eq!(resolve(Color::Spec(rgb), &colors), rgb);
    }

    #[test]
    fn an_override_set_by_the_program_takes_precedence() {
        let mut colors = Colors::default();
        let override_colour = Rgb {
            r: 0x10,
            g: 0x20,
            b: 0x30,
        };
        colors[NamedColor::Red] = Some(override_colour);
        colors[4usize] = Some(override_colour);

        assert_eq!(
            resolve(Color::Named(NamedColor::Red), &colors),
            override_colour
        );
        assert_eq!(resolve(Color::Indexed(4), &colors), override_colour);
        // A slot the program did not touch still comes from our palette.
        assert_eq!(resolve(Color::Named(NamedColor::Green), &colors), ANSI[2]);
    }

    #[test]
    fn the_256_colour_cube_follows_the_xterm_layout() {
        assert_eq!(indexed(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(indexed(196), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(indexed(21), Rgb { r: 0, g: 0, b: 255 });
        // The grey ramp starts at 8 and steps by 10.
        assert_eq!(indexed(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(
            indexed(255),
            Rgb {
                r: 238,
                g: 238,
                b: 238
            }
        );
        // Indices below 16 are the named palette, not cube entries.
        assert_eq!(indexed(2), ANSI[2]);
        assert_eq!(indexed(11), ANSI[11]);
    }

    #[test]
    fn foreground_background_and_cursor_have_distinct_defaults() {
        assert_eq!(named_color(NamedColor::Foreground), FOREGROUND);
        assert_eq!(named_color(NamedColor::Background), BACKGROUND);
        assert_eq!(named_color(NamedColor::Cursor), CURSOR);
        assert_ne!(FOREGROUND, BACKGROUND);
        assert_ne!(CURSOR, BACKGROUND);
        assert_eq!(named_color(NamedColor::BrightForeground), FOREGROUND);
        assert_eq!(named_color(NamedColor::DimForeground), FOREGROUND);
    }

    #[test]
    fn dim_colours_are_darker_than_their_regular_counterparts() {
        let pairs = [
            (NamedColor::Black, NamedColor::DimBlack),
            (NamedColor::Red, NamedColor::DimRed),
            (NamedColor::Green, NamedColor::DimGreen),
            (NamedColor::Yellow, NamedColor::DimYellow),
            (NamedColor::Blue, NamedColor::DimBlue),
            (NamedColor::Magenta, NamedColor::DimMagenta),
            (NamedColor::Cyan, NamedColor::DimCyan),
            (NamedColor::White, NamedColor::DimWhite),
        ];
        for (regular, dimmed) in pairs {
            assert!(
                luminance(named_color(dimmed)) < luminance(named_color(regular)),
                "{dimmed:?} is not darker than {regular:?}"
            );
        }
    }

    #[test]
    fn hex_output_matches_the_colour() {
        assert_eq!(
            to_hex(Rgb {
                r: 0x0b,
                g: 0x0d,
                b: 0x12
            }),
            "#0b0d12"
        );
    }

    #[test]
    fn rgb_u32_conversions_round_trip() {
        let color = from_rgb_u32(0x1a_2b_3c);
        assert_eq!(
            color,
            Rgb {
                r: 0x1a,
                g: 0x2b,
                b: 0x3c
            }
        );
        assert_eq!(to_rgb_u32(color), 0x1a_2b_3c);
    }

    #[test]
    fn custom_palette_resolution_preserves_overrides_and_explicit_rgb() {
        let fg = from_rgb_u32(0xc0caf5);
        let bg = from_rgb_u32(0x1a1b26);
        let cursor = from_rgb_u32(0x7aa2f7);
        let mut ansi = ANSI;
        ansi[1] = from_rgb_u32(0xf7768e);

        let mut colors = Colors::default();
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::Foreground),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            fg
        );
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::Background),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            bg
        );
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::Cursor),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            cursor
        );
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::Red),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            ansi[1]
        );
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::DimRed),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            dim(ansi[1])
        );
        assert_eq!(
            resolve_in(Color::Indexed(1), &colors, fg, bg, cursor, &ansi),
            ansi[1]
        );
        assert_eq!(
            resolve_in(Color::Indexed(196), &colors, fg, bg, cursor, &ansi),
            indexed(196)
        );
        let explicit = from_rgb_u32(0x112233);
        assert_eq!(
            resolve_in(Color::Spec(explicit), &colors, fg, bg, cursor, &ansi),
            explicit
        );

        let program_override = from_rgb_u32(0x445566);
        colors[NamedColor::Red] = Some(program_override);
        assert_eq!(
            resolve_in(
                Color::Named(NamedColor::Red),
                &colors,
                fg,
                bg,
                cursor,
                &ansi
            ),
            program_override
        );
    }

    #[test]
    fn default_palette_slots_are_pairwise_distinct() {
        let mut seen = std::collections::HashSet::new();
        for color in [FOREGROUND, BACKGROUND, CURSOR]
            .into_iter()
            .chain(ANSI)
            .chain(ANSI[..8].iter().copied().map(dim))
        {
            assert!(
                seen.insert(to_rgb_u32(color)),
                "duplicate default palette colour: {}",
                to_hex(color)
            );
        }
    }
}
