//! The design catalogue: every shared component in every state, on one page (ADR-2).
//!
//! It is the visual baseline of the component library. The capture tool photographs it
//! in both palettes (`design-catalog`), and a test lays it out in a window and checks
//! that nothing in it runs past its column. Nothing here is interactive and nothing is
//! read from the user's data: the page only draws [`crate::app::components`] with fixed
//! words, so a change to a token or a component shows up here before it shows up in a
//! screen.

use gpui::prelude::*;
use gpui::{AnyElement, Div, SharedString, div};

use crate::app::components::{
    self, ButtonSize, ControlState, ListRow, Progress, Variant, button_sized, button_with_state,
};
use crate::app::icons::{self, Icon};
use crate::app::theme::{self, Metrics, Tone, palette, spacing};

/// The four columns of the page, left to right.
const COLUMNS: usize = 4;

/// The share of the page's width each column takes; the rest is the space between
/// them. The lists take the widest column, so a row shows its words, its metadata and
/// its command side by side.
///
/// The widths are fractions of a definite width rather than flex weights: a zero flex
/// basis measured every line of a column at nothing.
const COLUMN_SHARES: [f32; COLUMNS] = [0.21, 0.21, 0.31, 0.21];

/// The narrowest each column becomes, in logical pixels before zoom.
///
/// Keep space for list labels and dialog titles when the component grid wraps.
const COLUMN_MIN_WIDTHS: [f32; COLUMNS] = [220.0, 220.0, 300.0, 220.0];

/// One titled group of the catalogue.
fn section(title: &'static str, metrics: Metrics) -> Div {
    div()
        .debug_selector(move || format!("catalog.section.{title}"))
        .flex()
        .flex_col()
        .min_w_0()
        .gap(metrics.scale(spacing::TIGHT))
        .child(components::section_label(title, metrics))
}

/// A row of samples that wraps when the column is narrower than the row.
fn samples(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .min_w_0()
        .gap(metrics.scale(spacing::NARROW))
}

/// The words a sample field shows in place of a real text field.
fn placeholder(text: &'static str, metrics: Metrics) -> AnyElement {
    div()
        .min_w_0()
        .truncate()
        .text_size(metrics.label_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(components::line_text(text))
        .into_any_element()
}

/// The five button weights in the states a caller sets, and the three sizes.
fn buttons(metrics: Metrics) -> Div {
    let mut section = section("Buttons", metrics);
    for variant in Variant::ALL {
        let name = match variant {
            Variant::Primary => "Primary",
            Variant::Secondary => "Secondary",
            Variant::Ghost => "Ghost",
            Variant::Soft => "Soft",
            Variant::Destructive => "Destructive",
            Variant::Danger => "Danger",
            Variant::Icon => "Icon",
        };
        let mut row = samples(metrics);
        for state in [
            ControlState::Resting,
            ControlState::Hovered,
            ControlState::Focused,
            ControlState::Disabled,
        ] {
            row = row.child(if variant == Variant::Icon {
                let face = components::button_face(variant, state);
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(metrics.hit_target())
                    .rounded(gpui::px(theme::radius::MEDIUM))
                    .bg(face.fill_color())
                    .border_1()
                    .border_color(face.border_color())
                    .child(icons::icon(
                        Icon::Copy,
                        metrics.small_icon_size(),
                        face.text_color(),
                    ))
            } else {
                button_with_state(name, variant, state, metrics).h(metrics.compact_control_height())
            });
        }
        section = section.child(row);
    }
    let mut sizes = samples(metrics);
    for size in ButtonSize::ALL {
        let word = match size {
            ButtonSize::Compact => "Compact 28",
            ButtonSize::Regular => "Regular 32",
            ButtonSize::Large => "Large 36",
        };
        sizes = sizes.child(button_sized(word, Variant::Primary, size, metrics));
    }
    section.child(sizes)
}

/// Fields, the search box and the choices.
fn inputs(metrics: Metrics) -> Div {
    let field = |state: ControlState, text: &'static str| {
        components::field_frame(state, metrics).child(placeholder(text, metrics))
    };
    section("Fields and choices", metrics)
        .child(field(ControlState::Resting, "Resting field"))
        .child(field(ControlState::Focused, "Focused field"))
        .child(field(ControlState::Invalid, "Rejected field"))
        .child(components::search_field(
            placeholder("Search hosts or user@host", metrics),
            Some(components::icon_only_button(Icon::Close, metrics).into_any_element()),
            Some(SharedString::from("Ctrl+F")),
            ControlState::Resting,
            metrics,
        ))
        .child(
            components::segmented(metrics)
                .child(components::segment("All", true, metrics))
                .child(components::segment("Recent", false, metrics))
                .child(components::segment("Groups", false, metrics)),
        )
        .child(
            samples(metrics)
                .child(components::switch(true, metrics))
                .child(components::switch(false, metrics))
                .child(components::labelled_switch(
                    true,
                    "Enabled",
                    "catalog.switch",
                    metrics,
                ))
                .child(components::checkbox(
                    "catalog.check.on",
                    "On",
                    true,
                    metrics,
                ))
                .child(components::checkbox(
                    "catalog.check.off",
                    "Off",
                    false,
                    metrics,
                )),
        )
}

/// Every tone as a chip and a mark, the quiet labels and the keycap.
fn labels(metrics: Metrics) -> Div {
    let tones = [
        (Tone::Positive, "Connected"),
        (Tone::Warning, "Connecting"),
        (Tone::Danger, "Failed"),
        (Tone::Info, "Info"),
        (Tone::Accent, "Current"),
        (Tone::Neutral, "Idle"),
        (Tone::Planned, "Closed"),
    ];
    let mut chips = samples(metrics);
    let mut marks = samples(metrics);
    for (tone, word) in tones {
        chips = chips.child(components::chip(word, tone, metrics));
        marks = marks.child(components::status_mark(
            tone,
            metrics.scale(spacing::TIGHT + spacing::HALF),
        ));
    }
    section("Labels", metrics).child(chips).child(marks).child(
        samples(metrics)
            .child(components::tag("Prod", metrics))
            .child(components::badge(24, Tone::Neutral, metrics))
            .child(components::badge(3, Tone::Accent, metrics))
            .child(components::kind_badge("SSH", true, metrics))
            .child(components::kbd("Ctrl+K", metrics))
            .child(components::kbd("⌘N", metrics)),
    )
}

/// The banners, the progress bars and the skeleton.
fn feedback(metrics: Metrics) -> Div {
    let banner = |tone: Tone, icon: Icon, words: &'static str, action: &'static str| {
        components::inline_banner_frame(tone, icon, metrics)
            .child(div().flex_1().min_w_0().truncate().child(words))
            .rounded(gpui::px(theme::radius::MEDIUM))
            .child(components::compact_button(action, Variant::Ghost, metrics))
            .child(components::icon_only_button(Icon::Close, metrics))
    };
    section("Feedback", metrics)
        .child(banner(
            Tone::Danger,
            Icon::AlertCircle,
            "Connection lost · keepalive timed out",
            "Reconnect",
        ))
        .child(banner(
            Tone::Warning,
            Icon::Refresh,
            "Reconnecting to build-01…",
            "Cancel",
        ))
        .child(banner(
            Tone::Info,
            Icon::Info,
            "A new version is ready",
            "Details",
        ))
        .child(components::progress_bar(
            "catalog.progress.half",
            Progress::Determinate(0.6),
            metrics,
        ))
        .child(components::progress_bar(
            "catalog.progress.sweep",
            Progress::Indeterminate,
            metrics,
        ))
        .child(components::skeleton_row("catalog.skeleton", metrics))
}

/// The sidebar entries, the list rows and a toolbar.
fn lists(metrics: Metrics) -> Div {
    let avatar = |name: &'static str| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(metrics.control_height())
            .rounded(gpui::px(theme::radius::LARGE))
            .bg(theme::swatch(palette::SURFACE_SELECTED))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .text_size(metrics.caption_size())
            .font_weight(metrics.title_weight())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .child(crate::app::view::host_initials(name))
            .into_any_element()
    };
    let row = |name: &'static str, address: &'static str, state: ControlState| {
        components::list_row(
            ListRow {
                leading: Some(avatar(name)),
                title: SharedString::from(name),
                subtitle: Some(SharedString::from(address)),
                monospace_subtitle: true,
                meta: Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(components::tag("Prod", metrics))
                        .child("2h")
                        .child(components::status_dot(Tone::Positive, metrics))
                        .into_any_element(),
                ),
                actions: Some(
                    components::compact_button("Connect", Variant::Ghost, metrics)
                        .into_any_element(),
                ),
                reveal_actions: Some(SharedString::from(format!("catalog.row.{name}"))),
            },
            state,
            metrics,
        )
    };
    section("Lists", metrics)
        .child(
            components::toolbar(metrics)
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.title_size())
                        .font_weight(metrics.title_weight())
                        .child("Hosts"),
                )
                .child(div().flex_1())
                .child(components::icon_only_button(Icon::More, metrics))
                .child(components::compact_button(
                    "New host",
                    Variant::Primary,
                    metrics,
                )),
        )
        .child(components::sidebar_item(
            Icon::Server,
            "All hosts",
            true,
            metrics,
        ))
        .child(components::sidebar_item(
            Icon::Star,
            "Favorites",
            false,
            metrics,
        ))
        .child(row("build-01", "deploy@192.0.2.11", ControlState::Resting))
        .child(row(
            "api-02",
            "deploy@192.0.2.24:2222",
            ControlState::Selected,
        ))
        .child(row("edge-03", "ops@198.51.100.7", ControlState::Hovered))
}

/// The floating layers: a menu, a toast and a status card.
fn surfaces(metrics: Metrics) -> Div {
    section("Surfaces", metrics)
        .child(
            components::menu_card("catalog.menu", metrics)
                .child(
                    components::menu_entry(
                        "Copy",
                        "catalog.menu.copy",
                        Some(Icon::Copy),
                        true,
                        false,
                        metrics,
                    )
                    .child(components::menu_shortcut("Ctrl+C", metrics)),
                )
                .child(components::menu_divider(metrics))
                .child(components::menu_entry(
                    "Delete",
                    "catalog.menu.delete",
                    Some(Icon::Trash),
                    true,
                    true,
                    metrics,
                )),
        )
        .child(
            components::toast(
                Tone::Positive,
                Icon::Check,
                div().child("Copied"),
                Some(SharedString::from("deploy@192.0.2.11")),
                metrics,
            )
            .w_full(),
        )
        .child(components::status_card_slot(
            components::status_card(
                Tone::Danger,
                icons::icon(Icon::Plug, metrics.icon_size(), Tone::Danger.text())
                    .into_any_element(),
                div().child("Connection lost"),
                Some(
                    div()
                        .child("The server stopped answering keepalives. The last screen is kept."),
                ),
                metrics,
            ),
            metrics,
        ))
        .child(components::plain_section(
            "catalog.plain",
            Some(SharedString::from("Plain section")),
            None,
            ["Language", "Density"].map(|words| placeholder(words, metrics)),
            metrics,
        ))
}

/// The colour tokens as swatches: the layers, the text and the accent.
fn swatches(metrics: Metrics) -> Div {
    let tokens = [
        palette::CANVAS,
        palette::PAGE,
        palette::CARD,
        palette::SURFACE,
        palette::RAISED,
        palette::OVERLAY,
        palette::SURFACE_HOVER,
        palette::SURFACE_SELECTED,
        palette::BORDER,
        palette::BORDER_STRONG,
        palette::TEXT_PRIMARY,
        palette::TEXT_SECONDARY,
        palette::TEXT_MUTED,
        palette::ACCENT,
        palette::POSITIVE,
        palette::WARNING,
        palette::DANGER,
        palette::INFO,
        palette::CHART_CPU,
        palette::CHART_MEMORY,
        palette::CHART_DISK,
        palette::CHART_DOWN,
        palette::CHART_UP,
    ];
    let mut strip = samples(metrics).gap(metrics.scale(spacing::HAIRLINE));
    for token in tokens {
        strip = strip.child(
            div()
                .flex_none()
                .size(metrics.scale(spacing::LOOSE))
                .rounded(gpui::px(theme::radius::SMALL))
                .bg(theme::swatch(token))
                .border_1()
                .border_color(theme::swatch(palette::BORDER_STRONG)),
        );
    }
    let type_line = |size: gpui::Pixels, words: &'static str| {
        div()
            .debug_selector(move || format!("catalog.type.{words}"))
            .text_size(size)
            .child(words)
    };
    // The type scale runs on as one wrapping line, largest first, so the whole page
    // fits the design window.
    section("Tokens", metrics).child(strip).child(
        samples(metrics)
            .items_baseline()
            .gap(metrics.scale(spacing::SNUG))
            .child(type_line(metrics.hero_size(), "Shellune 28"))
            .child(type_line(metrics.heading_size(), "Page title 20"))
            .child(type_line(metrics.title_size(), "Heading 16"))
            .child(type_line(metrics.emphasis_size(), "Emphasis 14"))
            .child(type_line(metrics.body_size(), "Body 13"))
            .child(
                type_line(metrics.caption_size(), "Caption 12")
                    .text_color(theme::swatch(palette::TEXT_SECONDARY)),
            ),
    )
}

/// How the first band of the page - the pieces a full page is made of - shares its width.
const PAGE_PIECES: usize = 3;
const PAGE_PIECE_SHARE: f32 = 0.32;
const PAGE_PIECE_MIN_WIDTH: f32 = 300.0;

/// The widths of the sample table's columns, before zoom.
const TABLE_SHARE_WIDTH: f32 = 64.0;
const TABLE_STATE_WIDTH: f32 = 84.0;

/// The height of a chart colour's sample line, before zoom.
const CHART_SAMPLE_HEIGHT: f32 = 3.0;

/// A title longer than its card, which gives way to what stands at the end of the line.
pub const LONG_CARD_TITLE: &str =
    "Full disk on backup-frankfurt-01.internal.example.com, mounted for the nightly archive";

/// Cards with a title and a leading figure, and the colours of the charts on one.
fn cards(metrics: Metrics) -> Div {
    let chevron = |title: &'static str| {
        div()
            .debug_selector(move || format!("catalog.card.{title}.end"))
            .child(icons::icon(
                Icon::ChevronRight,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .into_any_element()
    };
    let charts = [
        ("CPU", palette::CHART_CPU),
        ("Memory", palette::CHART_MEMORY),
        ("Disk", palette::CHART_DISK),
        ("Down", palette::CHART_DOWN),
        ("Up", palette::CHART_UP),
    ];
    let resource = |title: &'static str, value: &'static str, ink| {
        components::card(metrics)
            .debug_selector(move || format!("catalog.card.{title}"))
            .child(components::card_heading(
                title,
                Some("/".into()),
                Some(chevron(title)),
                metrics,
            ))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(components::big_number(
                        value,
                        Some("%".into()),
                        ink,
                        metrics,
                    ))
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child("287 / 466 GiB"),
                    ),
            )
    };
    section("Cards", metrics)
        .child(
            resource("Disk", "61.6", palette::TEXT_PRIMARY).child(
                div()
                    .flex()
                    .w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .children(charts.map(|(name, hue)| {
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(
                                div()
                                    .h(metrics.scale(CHART_SAMPLE_HEIGHT))
                                    .rounded_full()
                                    .bg(theme::swatch(hue)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(name),
                            )
                    })),
            ),
        )
        .child(resource(LONG_CARD_TITLE, "93.0", palette::DANGER))
}

/// The tabs, a titled card of settings and the entries that stand on the page.
fn page_rows(metrics: Metrics) -> Div {
    let entry = |name: &'static str, state| {
        components::entry_card(state, metrics)
            .debug_selector(move || format!("catalog.entry.{name}"))
            .w_full()
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(components::status_words("Ready", Tone::Positive, metrics))
    };
    section("Tabs, settings and entries", metrics)
        .child(
            div().flex().child(
                components::page_tabs(metrics)
                    .child(components::page_tab("Resources", true, metrics))
                    .child(components::page_tab("Processes", false, metrics))
                    .child(components::page_tab("Ports", false, metrics)),
            ),
        )
        .child(components::card_section(
            "catalog.settings",
            "Keepalive",
            None,
            [
                components::card_row(
                    "Keepalive",
                    Some("A silent connection is closed after 90 seconds".into()),
                    components::switch(true, metrics),
                    metrics,
                )
                .into_any_element(),
                components::card_row(
                    "Attempts",
                    None,
                    components::segmented(metrics)
                        .child(components::segment("3", false, metrics))
                        .child(components::segment("5", true, metrics)),
                    metrics,
                )
                .into_any_element(),
            ],
            metrics,
        ))
        .child(entry("Entry", ControlState::Resting))
        .child(entry("Chosen entry", ControlState::Selected))
        .child(entry("Focused entry", ControlState::Focused))
}

/// The filter bar, a table in its card and an empty one.
fn tables(metrics: Metrics) -> Div {
    let row = |name: &'static str, share: Option<(&'static str, f32)>, state| {
        components::table_row(state, metrics)
            .debug_selector(move || format!("catalog.table.{name}"))
            .child(
                components::table_cell(None, metrics)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(name),
            )
            .child(
                components::table_cell(Some(TABLE_STATE_WIDTH), metrics)
                    .child(components::status_words("Running", Tone::Positive, metrics)),
            )
            .child(match share {
                Some((text, fraction)) => components::value_bar(
                    text,
                    fraction,
                    if fraction >= 0.9 {
                        palette::DANGER
                    } else {
                        palette::CHART_CPU
                    },
                    TABLE_SHARE_WIDTH,
                    metrics,
                ),
                None => components::table_cell(Some(TABLE_SHARE_WIDTH), metrics)
                    .text_right()
                    .child(components::no_value()),
            })
            .child(components::table_figure("4242", TABLE_SHARE_WIDTH, metrics))
    };
    section("Filter bar, table and empty state", metrics)
        .child(components::filter_bar(
            Some(
                components::search_field(
                    placeholder("Search processes", metrics),
                    None,
                    None,
                    ControlState::Resting,
                    metrics,
                )
                .into_any_element(),
            ),
            [components::segmented(metrics)
                .child(components::segment("All", true, metrics))
                .child(components::segment("Mine", false, metrics))
                .into_any_element()],
            metrics,
        ))
        .child(
            components::table_card(metrics)
                .debug_selector(|| "catalog.table".to_owned())
                .child(
                    components::table_head(metrics)
                        .child(components::table_cell(None, metrics).child("Name"))
                        .child(
                            components::table_cell(Some(TABLE_STATE_WIDTH), metrics).child("State"),
                        )
                        .child(
                            components::table_cell(Some(TABLE_SHARE_WIDTH), metrics)
                                .text_right()
                                .child("CPU"),
                        )
                        .child(
                            components::table_cell(Some(TABLE_SHARE_WIDTH), metrics)
                                .text_right()
                                .child("PID"),
                        ),
                )
                .child(row("cargo", Some(("96.2%", 0.962)), ControlState::Resting))
                .child(row("node", Some(("38.0%", 0.38)), ControlState::Focused))
                .child(row("postgres", None, ControlState::Resting))
                .child(row("last", Some(("93.5%", 0.935)), ControlState::Selected)),
        )
        .child(components::card(metrics).child(components::empty_state(
            Icon::Search,
            "No matching process",
            Some("Try another word".into()),
            None,
            metrics,
        )))
}

/// The whole catalogue: the pieces of a page, then four columns of sections, on a full
/// page's ground, scrolling when the window is shorter than the page.
pub fn design_catalog(metrics: Metrics) -> gpui::Stateful<Div> {
    let columns: [Vec<Div>; COLUMNS] = [
        vec![buttons(metrics), labels(metrics)],
        vec![inputs(metrics), feedback(metrics)],
        vec![lists(metrics), swatches(metrics)],
        vec![surfaces(metrics)],
    ];
    let mut grid = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_y(metrics.scale(spacing::LOOSE))
        .w_full()
        .min_w_0();
    for (index, sections) in columns.into_iter().enumerate() {
        grid = grid.child(
            div()
                .debug_selector(move || format!("catalog.column.{index}"))
                .flex()
                .flex_col()
                .flex_none()
                .w(gpui::relative(COLUMN_SHARES[index]))
                .min_w(metrics.scale(COLUMN_MIN_WIDTHS[index]))
                .gap(metrics.scale(spacing::LOOSE))
                .children(sections),
        );
    }
    let pieces: [Div; PAGE_PIECES] = [cards(metrics), page_rows(metrics), tables(metrics)];
    let mut band = div()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap_y(metrics.scale(spacing::LOOSE))
        .w_full()
        .min_w_0();
    for (index, piece) in pieces.into_iter().enumerate() {
        band = band.child(
            piece
                .debug_selector(move || format!("catalog.piece.{index}"))
                .flex_none()
                .w(gpui::relative(PAGE_PIECE_SHARE))
                .min_w(metrics.scale(PAGE_PIECE_MIN_WIDTH)),
        );
    }
    div()
        .id("catalog")
        .debug_selector(|| "catalog".to_owned())
        .size_full()
        .overflow_y_scroll()
        .bg(theme::swatch(palette::PAGE))
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .text_size(metrics.body_size())
        // The catalogue is a full page itself, so its own head is the sample.
        .child(components::page_header(
            "Design catalogue · token v2",
            Some(
                div()
                    .text_size(metrics.body_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child("3 / 24")
                    .into_any_element(),
            ),
            Some(
                components::compact_button("New host", Variant::Primary, metrics)
                    .into_any_element(),
            ),
            metrics,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::LOOSE))
                .px(metrics.space(components::PAGE_MARGIN))
                .pb(metrics.space(components::PAGE_MARGIN))
                .child(band)
                .child(grid),
        )
}
