//! Settings and panel tests of the redesign: sections and groups on every settings page, the AI and notes panels (ADR-9).
//!
//! The task that owns this surface adds its tests here.

use super::*;

/// Every settings category, by the id its sidebar entry is named after.
const CATEGORIES: [&str; 10] = [
    "appearance",
    "terminal",
    "connection",
    "workspace",
    "keys",
    "notices",
    "security",
    "data",
    "sync",
    "about",
];

/// The items that draw a page of their own, each under a one-line intro.
const OWN_PAGES: [&str; 11] = [
    "keys",
    "policy",
    "triggers",
    "keys-and-passwords",
    "host-trust",
    "lock",
    "sync",
    "modules",
    "ai-providers",
    "mcp-server",
    "update",
];

/// Settings rows, by the id their `settings.row.<id>` selector carries.
const ROWS: [&str; 37] = [
    "theme",
    "language",
    "text-size",
    "motion",
    "os-icons",
    "scheme",
    "font-size",
    "font-family",
    "line-height",
    "font-ligatures",
    "cursor",
    "scrollback",
    "clipboard",
    "highlight",
    "default-shell",
    "ssh_profile",
    "auto_reconnect",
    "auto_reconnect_attempts",
    "auto_reconnect_delay",
    "keepalive",
    "module-notes",
    "module-ai",
    "module-mcp",
    "bell-notice",
    "finished-notice",
    "desktop-notify",
    "hosts-file",
    "import",
    "backup-export",
    "backup-import",
    "update-auto",
    "about",
    "lock-status",
    "lock-master",
    "lock-biometric",
    "sync-url",
    "sync-username",
];

/// A group card and one of its rows: the row is the card's own, drawn from the card's
/// edge to its edge, never inside a second card inset within it. The workspace modules
/// are not here: they are three chips in one strip, which
/// `the_workspace_modules_are_one_flat_group_of_switches` checks instead.
const GROUP_ROWS: [(&str, &str); 7] = [
    ("settings.group.appearance", "settings.row.theme"),
    ("settings.group.notices", "settings.row.bell-notice"),
    ("settings.group.data", "settings.row.import"),
    ("settings.card.policy.security", "settings.row.ssh_profile"),
    ("settings.card.update", "settings.row.update-auto"),
    ("settings.card.lock", "settings.row.lock-status"),
    ("settings.card.sync", "settings.row.sync-url"),
];

/// A `'static` selector built at run time; the test window keys its bounds by one.
fn leaked(selector: String) -> &'static str {
    Box::leak(selector.into_boxed_str())
}

/// A window at `window`'s size drawing `locale` at `zoom` from its first frame, on the
/// settings page.
///
/// The test window keeps the bounds of every element it ever drew, so each size,
/// language and text size starts from a window that drew nothing else.
fn settings_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
    zoom: Zoom,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("settings-panel");
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
    workspace.set_zoom(zoom);
    workspace.select(Destination::Settings);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, vcx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    vcx.simulate_resize(window);
    vcx.run_until_parked();
    redraw(vcx);
    // The directory is kept for the window's life.
    std::mem::forget(dir);
    (view, vcx)
}

/// Shows settings category `id`, as a press on its entry does.
fn show_category(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, id: &str) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.settings_select_category_for_test(id, cx)
        });
    });
    cx.run_until_parked();
    redraw(cx);
}

/// The tallest a one-line caption is drawn at `metrics`: a second line would be at least
/// twice the text size.
fn one_line(metrics: crate::app::theme::Metrics) -> Pixels {
    metrics.caption_size() * 1.9
}

/// `inner` lies between `outer`'s left and right edges.
fn inside_horizontally(inner: gpui::Bounds<Pixels>, outer: gpui::Bounds<Pixels>, what: &str) {
    assert!(
        inner.left() >= outer.left() - px(0.5) && inner.right() <= outer.right() + px(0.5),
        "{what} leaves its column: {inner:?} in {outer:?}"
    );
}

/// Every settings page, at 720×480 and the regular window, in both languages and every
/// text size: the page's subtitle and each item's intro and row hint are one line, no
/// row, card or section is drawn past the page's column, and the rows of a group are
/// the group's own - no card sits inside another (ADR-9).
#[gpui::test]
async fn every_settings_page_keeps_one_line_subtitles_and_flat_groups_inside_the_window(
    cx: &mut TestAppContext,
) {
    for window in [narrow_window(), size(px(1120.0), px(720.0))] {
        for locale in [Locale::English, Locale::Chinese] {
            for zoom in Zoom::ALL {
                let what = format!("{window:?} {locale:?} {zoom:?}");
                let (view, cx) = settings_window(cx, window, locale, zoom);
                let metrics = cx.update(|_window, app| view.read(app).workspace().metrics());
                let viewport = cx.update(|window, _app| window.viewport_size());
                for category in CATEGORIES {
                    show_category(&view, cx, category);
                    let what = format!("{what} {category}");
                    assert_eq!(
                        cx.update(|_window, app| view.read(app).settings_category_in_view_id()),
                        category,
                        "{what}: the category is on screen"
                    );
                    let column = bounds_of(cx, "settings.scroll");
                    assert_within_width(column, viewport, &format!("{what}: the page"));

                    let subtitle = bounds_of(cx, "settings.subtitle");
                    assert!(
                        subtitle.size.height <= one_line(metrics),
                        "{what}: the subtitle takes more than one line: {subtitle:?}"
                    );
                    assert_within_width(subtitle, viewport, &format!("{what}: the subtitle"));

                    let section = bounds_of(cx, leaked(format!("settings.section.{category}")));
                    inside_horizontally(section, column, &format!("{what}: the section"));
                }

                // Every intro, row and hint that the pages drew, measured where it was
                // drawn: the window has not changed since.
                for item in OWN_PAGES {
                    let intro = leaked(format!("settings.intro.{item}"));
                    if let Some(bounds) = cx.debug_bounds(intro) {
                        assert!(
                            bounds.size.height <= one_line(metrics),
                            "{what}: {intro} takes more than one line: {bounds:?}"
                        );
                        assert_within_width(bounds, viewport, &format!("{what}: {intro}"));
                    }
                }
                let mut drawn = 0;
                for row in ROWS {
                    let selector = leaked(format!("settings.row.{row}"));
                    let Some(bounds) = cx.debug_bounds(selector) else {
                        continue;
                    };
                    drawn += 1;
                    assert_within_width(bounds, viewport, &format!("{what}: {selector}"));
                    let hint = leaked(format!("settings.row.{row}.hint"));
                    if let Some(line) = cx.debug_bounds(hint) {
                        assert!(
                            line.size.height <= one_line(metrics),
                            "{what}: {hint} takes more than one line: {line:?}"
                        );
                        inside_horizontally(line, bounds, &format!("{what}: {hint}"));
                    }
                }
                assert!(drawn >= 30, "{what}: only {drawn} rows were drawn");

                let inset = px(4.0);
                for (card, row) in GROUP_ROWS {
                    let card_bounds = bounds_of(cx, card);
                    let row_bounds = bounds_of(cx, row);
                    assert_within_width(card_bounds, viewport, &format!("{what}: {card}"));
                    assert!(
                        row_bounds.left() - card_bounds.left() <= inset
                            && card_bounds.right() - row_bounds.right() <= inset,
                        "{what}: {row} is boxed inside {card} instead of being its row: \
                         {row_bounds:?} in {card_bounds:?}"
                    );
                }
            }
        }
    }
}

/// A hint cut to one line is read whole in its tooltip, so the long sentence is moved,
/// not lost (ADR-9).
#[gpui::test]
async fn a_settings_hint_cut_to_one_line_says_all_of_it_in_its_tooltip(cx: &mut TestAppContext) {
    let (view, cx) = settings_window(cx, narrow_window(), Locale::Chinese, Zoom::Comfortable);
    show_category(&view, cx, "connection");
    let whole = copy::security_for(Locale::Chinese)
        .ssh_profile_modern_hint
        .to_owned();
    let metrics = cx.update(|_window, app| view.read(app).workspace().metrics());
    let line = bounds_of(cx, "settings.row.ssh_profile.hint");
    assert!(line.size.height <= one_line(metrics), "{line:?}");
    hover(cx, "settings.row.ssh_profile.hint");
    let _ = crate::app::components::take_shown_tooltip();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        crate::app::components::take_shown_tooltip().as_deref(),
        Some(whole.as_str())
    );
}

/// The workspace modules are three switches in one quiet strip: every chip sits inside
/// the strip's card, and the module switches keep working (ADR-9).
#[gpui::test]
async fn the_workspace_modules_are_one_flat_group_of_switches(cx: &mut TestAppContext) {
    let (view, cx) = settings_window(
        cx,
        size(px(1120.0), px(720.0)),
        Locale::English,
        Zoom::Regular,
    );
    show_category(&view, cx, "workspace");
    let card = bounds_of(cx, "settings.card.modules");
    for row in [
        "settings.row.module-notes",
        "settings.row.module-ai",
        "settings.row.module-mcp",
    ] {
        let bounds = bounds_of(cx, row);
        assert!(
            bounds.left() >= card.left() - px(0.5) && bounds.right() <= card.right() + px(0.5),
            "{row} stays inside its strip: {bounds:?} in {card:?}"
        );
    }
    let notes = cx.update(|_window, app| view.read(app).notes_enabled());
    click(cx, "settings.module.notes");
    assert_ne!(
        cx.update(|_window, app| view.read(app).notes_enabled()),
        notes,
        "the notes switch still turns the module"
    );
}

/// The shots added for the redesign reach the state they are named after in a real
/// view: the session's more menu, the table reply in the full AI page and beside a
/// terminal, and the workspace settings at both sizes (ADR-9).
#[cfg(feature = "ui-capture")]
#[gpui::test]
fn the_redesign_capture_fixtures_reach_their_real_view_states(cx: &mut TestAppContext) {
    for id in [
        "menu-session-more",
        "ai-table",
        "ai-table-side",
        "settings-workspace",
        "settings-workspace-narrow",
    ] {
        let scenario = crate::app::capture::scenarios::SCENARIOS
            .iter()
            .find(|scenario| scenario.id == id)
            .unwrap_or_else(|| panic!("missing capture scenario {id}"));
        let dir = TempDir::new(&format!("capture-redesign-{id}"));
        (scenario.prepare)(&dir.path()).unwrap_or_else(|error| panic!("{id}: {error}"));
        let destination = (scenario.start)().destination();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, cx) = sync_window(cx, &dir, &secrets, destination);
        let variant = scenario.variant(crate::app::capture::scenarios::Variant::dark());
        cx.simulate_resize(size(px(variant.width), px(variant.height)));
        cx.run_until_parked();
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                crate::app::capture::scenarios::install(scenario, variant, view, window, cx)
                    .unwrap_or_else(|error| panic!("{id}: {error}"));
            });
        });
        for _ in 0..3 {
            cx.update(|window, _app| window.refresh());
            cx.run_until_parked();
        }
        cx.update(|_window, app| {
            (scenario.ready)(view.read(app), app).unwrap_or_else(|error| panic!("{id}: {error}"));
        });
        let viewport = cx.update(|window, _app| window.viewport_size());
        match id {
            "menu-session-more" => {
                assert_fits_inside(bounds_of(cx, "session.more.menu"), viewport, id);
            }
            "settings-workspace" | "settings-workspace-narrow" => {
                assert_within_width(bounds_of(cx, "settings.card.modules"), viewport, id);
            }
            _ => {}
        }
    }
}
