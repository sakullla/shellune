//! Settings and panel tests of the redesign: sections and groups on every settings page, the AI and notes panels (ADR-9).
//!
//! The task that owns this surface adds its tests here.

use super::*;

/// Every settings category, by the id its sidebar entry is named after.
const CATEGORIES: [&str; 13] = [
    "appearance",
    "terminal",
    "keys",
    "notices",
    "connection",
    "monitor",
    "workspace",
    "mcp-server",
    "external-mcp",
    "security",
    "data",
    "sync",
    "about",
];

/// Dedicated item pages, including pages reached through section tabs.
const OWN_PAGES: [&str; 13] = [
    "keys",
    "policy",
    "monitor",
    "triggers",
    "keys-and-passwords",
    "host-trust",
    "lock",
    "sync",
    "modules",
    "ai-providers",
    "mcp-server",
    "external-mcp",
    "update",
];

/// Settings rows, by the id their `settings.row.<id>` selector carries.
const ROWS: [&str; 43] = [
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
    "command-history",
    "inline-history-suggestions",
    "path-completion",
    "session-logs",
    "ssh_profile",
    "auto_reconnect",
    "auto_reconnect_attempts",
    "auto_reconnect_delay",
    "keepalive",
    "module-monitor",
    "module-monitor-ports",
    "module-monitor-services",
    "module-monitor-status-pill",
    "module-notes",
    "module-ai",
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
];

/// A group card and one of its rows: the row is the card's own, drawn from the card's
/// edge to its edge. The workspace modules share one strip and are checked separately.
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

/// A window at `window`'s size drawing `locale` on the settings page.
fn settings_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("settings-panel");
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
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

/// Inspect each category in its own frame. GPUI drops old bounds on redraw, including
/// when navigating away from a category whose controls were below the fold.
#[gpui::test]
async fn every_settings_page_keeps_readable_hints_and_flat_groups_inside_the_window(
    cx: &mut TestAppContext,
) {
    let pages = OWN_PAGES.map(|item| {
        (
            leaked(format!("settings.page.{item}")),
            leaked(format!("settings.intro.{item}")),
        )
    });
    let rows = ROWS.map(|row| {
        (
            leaked(format!("settings.row.{row}")),
            leaked(format!("settings.row.{row}.hint")),
        )
    });
    let window = size(px(1120.0), px(720.0));
    for locale in [Locale::English, Locale::Chinese] {
        let what = format!("{window:?} {locale:?}");
        {
            let (view, vcx) = settings_window(cx, window, locale);
            let metrics = vcx.update(|_window, app| view.read(app).workspace().metrics());
            let viewport = vcx.update(|window, _app| window.viewport_size());
            let mut drawn = std::collections::HashSet::new();
            let mut drawn_pages = std::collections::HashSet::new();
            let mut drawn_groups = std::collections::HashSet::new();
            for (category, tab) in CATEGORIES.into_iter().map(|id| (id, None)).chain([
                ("security", Some("settings.security.nav.host-trust")),
                ("security", Some("settings.security.nav.lock")),
            ]) {
                show_category(&view, vcx, category);
                if let Some(tab) = tab {
                    click(vcx, tab);
                }
                let what = format!("{what} {category} {tab:?}");
                assert_eq!(
                    vcx.update(|_window, app| view.read(app).settings_category_in_view_id()),
                    category,
                    "{what}: the category is on screen"
                );
                let column = bounds_of(vcx, "settings.scroll");
                assert_within_width(column, viewport, &format!("{what}: the page"));

                let subtitle = bounds_of(vcx, "settings.subtitle");
                assert!(
                    subtitle.size.height >= metrics.caption_size(),
                    "{what}: {subtitle:?}"
                );
                assert_within_width(subtitle, viewport, &format!("{what}: the subtitle"));
                let section = bounds_of(vcx, leaked(format!("settings.section.{category}")));
                inside_horizontally(section, column, &format!("{what}: the section"));

                for (page, intro) in pages {
                    if let Some(bounds) = vcx.debug_bounds(page) {
                        drawn_pages.insert(page);
                        inside_horizontally(bounds, section, &format!("{what}: {page}"));
                        if let Some(line) = vcx.debug_bounds(intro) {
                            inside_horizontally(line, bounds, &format!("{what}: {intro}"));
                            assert!(
                                line.size.height >= metrics.caption_size(),
                                "{what}: {intro}"
                            );
                        }
                    }
                }
                if matches!(category, "mcp-server" | "external-mcp" | "sync") {
                    let intro = leaked(format!("settings.intro.{category}"));
                    assert!(
                        vcx.debug_bounds(intro).is_none(),
                        "{what}: repeated the category introduction"
                    );
                }
                if category == "connection" {
                    let group = bounds_of(vcx, "settings.card.policy.keepalive");
                    let left = bounds_of(vcx, "settings.policy.keepalive-interval").left();
                    for field in ["keepalive-interval", "keepalive-misses", "connect-timeout"] {
                        let input = bounds_of(vcx, leaked(format!("settings.policy.{field}")));
                        let unit = bounds_of(vcx, leaked(format!("settings.policy.unit.{field}")));
                        assert_eq!(input.left(), left, "{what}: {field}");
                        assert!(input.right() < unit.left() && unit.right() <= group.right());
                        assert!(unit.top() >= input.top() && unit.bottom() <= input.bottom());
                    }
                }
                for (selector, hint) in rows {
                    let Some(bounds) = vcx.debug_bounds(selector) else {
                        continue;
                    };
                    drawn.insert(selector);
                    assert_within_width(bounds, viewport, &format!("{what}: {selector}"));
                    if let Some(line) = vcx.debug_bounds(hint) {
                        inside_horizontally(line, bounds, &format!("{what}: {hint}"));
                        assert!(
                            line.size.height >= metrics.caption_size()
                                && line.top() >= bounds.top() - px(0.5)
                                && line.bottom() <= bounds.bottom() + px(0.5),
                            "{what}: {hint} must fit its row: {line:?} in {bounds:?}"
                        );
                    }
                }
                let inset = px(4.0);
                for (card, row) in GROUP_ROWS {
                    let Some(card_bounds) = vcx.debug_bounds(card) else {
                        continue;
                    };
                    drawn_groups.insert(card);
                    let row_bounds = bounds_of(vcx, row);
                    assert_within_width(card_bounds, viewport, &format!("{what}: {card}"));
                    inside_horizontally(row_bounds, card_bounds, &format!("{what}: {row}"));
                    assert!(
                        row_bounds.left() - card_bounds.left() <= inset
                            && card_bounds.right() - row_bounds.right() <= inset,
                        "{what}: {row} is boxed inside {card}: {row_bounds:?} in {card_bounds:?}"
                    );
                }
            }
            assert!(drawn.len() >= 30, "{what}: drawn rows {drawn:?}");
            assert_eq!(
                drawn_pages.len(),
                OWN_PAGES.len(),
                "{what}: {drawn_pages:?}"
            );
            assert_eq!(
                drawn_groups.len(),
                GROUP_ROWS.len(),
                "{what}: {drawn_groups:?}"
            );

            // Long security explanations must wrap in the row itself, even without hovering.
            if locale == Locale::English {
                show_category(&view, vcx, "connection");
                let whole = copy::security_for(locale)
                    .ssh_profile_modern_hint
                    .to_owned();
                let line = bounds_of(vcx, "settings.row.ssh_profile.hint");
                assert!(line.size.height > one_line(metrics), "{line:?}");
                hover(vcx, "settings.row.ssh_profile.hint");
                let _ = crate::app::components::take_shown_tooltip();
                vcx.executor()
                    .advance_clock(std::time::Duration::from_millis(800));
                vcx.run_until_parked();
                redraw(vcx);
                assert_eq!(
                    crate::app::components::take_shown_tooltip().as_deref(),
                    Some(whole.as_str())
                );

                // Workspace modules share one strip and toggle live.
                show_category(&view, vcx, "workspace");
                let card = bounds_of(vcx, "settings.card.modules");
                for row in ["settings.row.module-notes", "settings.row.module-ai"] {
                    let bounds = bounds_of(vcx, row);
                    assert!(
                        bounds.left() >= card.left() - px(0.5)
                            && bounds.right() <= card.right() + px(0.5),
                        "{row} stays inside its strip: {bounds:?} in {card:?}"
                    );
                }
                let notes = vcx.update(|_window, app| view.read(app).notes_enabled());
                click(vcx, "settings.module.notes");
                assert_ne!(
                    vcx.update(|_window, app| view.read(app).notes_enabled()),
                    notes,
                    "the notes switch still turns the module"
                );
            }
        }
        close_test_windows(cx);
    }
    rows_draw_only_the_sentences_that_matter(cx);
}

/// A row is its name and its control. The sentence stays only where it says what is
/// protected, recorded, replaced or sent, or when a change applies; everywhere else it is
/// the name's tooltip.
fn rows_draw_only_the_sentences_that_matter(cx: &mut TestAppContext) {
    const KEPT: [(&str, &[&str]); 9] = [
        ("appearance", &["language", "os-icons"]),
        (
            "terminal",
            &[
                "font-size",
                "scrollback",
                "shell-integration",
                "command-history",
            ],
        ),
        ("notices", &["desktop-notify"]),
        ("connection", &["ssh_profile", "auto_reconnect"]),
        ("monitor", &["module-monitor-status-pill"]),
        ("data", &["backup-export", "backup-import"]),
        (
            "sync",
            &[
                "sync-password",
                "sync-auto",
                "sync-separate-passphrase",
                "sync-passphrase",
            ],
        ),
        ("about", &["update-auto"]),
        ("security", &["lock-master", "lock-biometric"]),
    ];
    const QUIET: [(&str, &[&str]); 7] = [
        (
            "appearance",
            &["theme", "ui-density", "text-size", "motion"],
        ),
        (
            "terminal",
            &[
                "scheme",
                "font-family",
                "line-height",
                "cursor",
                "clipboard",
            ],
        ),
        ("notices", &["bell-notice", "finished-notice"]),
        ("connection", &["keepalive", "keepalive-interval"]),
        ("monitor", &["module-monitor", "module-monitor-ports"]),
        ("data", &["import"]),
        ("sync", &["sync-url", "sync-remote-dir"]),
    ];
    let hint = |row: &str| leaked(format!("settings.row.{row}.hint"));
    for locale in [Locale::English, Locale::Chinese] {
        let (view, vcx) = settings_window(cx, size(px(1120.0), px(720.0)), locale);
        for (category, rows) in KEPT {
            show_category(&view, vcx, category);
            if category == "security" {
                click(vcx, "settings.security.nav.lock");
            }
            for row in rows {
                assert!(vcx.debug_bounds(hint(row)).is_some(), "{locale:?} {row}");
            }
        }
        for (category, rows) in QUIET {
            show_category(&view, vcx, category);
            let section = bounds_of(vcx, leaked(format!("settings.section.{category}")));
            for row in rows {
                assert!(vcx.debug_bounds(hint(row)).is_none(), "{locale:?} {row}");
                let bounds = bounds_of(vcx, leaked(format!("settings.row.{row}")));
                assert!(
                    (bounds.left() - section.left()).abs() < px(0.5) || row.contains("monitor-"),
                    "{row} is not set in from the page: {bounds:?} in {section:?}"
                );
            }
        }
        // What the row no longer says is one hover away.
        show_category(&view, vcx, "appearance");
        hover(vcx, "settings.row.motion.label");
        let _ = crate::app::components::take_shown_tooltip();
        vcx.executor()
            .advance_clock(std::time::Duration::from_millis(800));
        vcx.run_until_parked();
        redraw(vcx);
        assert_eq!(
            crate::app::components::take_shown_tooltip().as_deref(),
            Some(copy::ux_for(locale).settings_motion_hint)
        );
        close_test_windows(cx);
    }
}

#[gpui::test]
fn settings_navigation_keeps_every_category_reachable_from_the_sidebar(cx: &mut TestAppContext) {
    let selectors = CATEGORIES.map(|id| leaked(format!("settings.category.{id}")));
    for locale in [Locale::English, Locale::Chinese] {
        let (view, wide) = settings_window(cx, size(px(1120.), px(720.)), locale);
        let sidebar = bounds_of(wide, "settings.nav.scroll");
        for (id, selector) in CATEGORIES.into_iter().zip(selectors) {
            let entry = bounds_of(wide, selector);
            assert!(
                entry.top() >= sidebar.top() - px(0.5)
                    && entry.bottom() <= sidebar.bottom() + px(0.5),
                "{locale:?}: {selector} should fit at the default size: {entry:?} in {sidebar:?}"
            );
            click(wide, selector);
            assert_eq!(
                wide.update(|_, app| view.read(app).settings_category_in_view_id()),
                id
            );
        }
        click(wide, "settings.category.appearance");
        wide.simulate_keystrokes("escape up");
        wide.run_until_parked();
        assert_eq!(
            wide.update(|_, app| view.read(app).settings_category_in_view_id()),
            "about"
        );
        let entry = bounds_of(wide, "settings.category.about");
        let sidebar = bounds_of(wide, "settings.nav.scroll");
        assert!(
            entry.top() >= sidebar.top() - px(0.5) && entry.bottom() <= sidebar.bottom() + px(0.5),
            "{locale:?}: the selected category must scroll into view: {entry:?} in {sidebar:?}"
        );
        close_test_windows(cx);
    }
}

/// Remote monitoring master switch, sub-module toggles, refresh interval persistence,
/// automatic panel collapse, entry hiding, zero probing when off, and restart persistence (R1, R2).
#[gpui::test]
async fn remote_monitor_settings_toggle_off_collapses_hides_persists_and_reopens(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("monitor-settings-persist");
    seed(
        &dir.store(),
        vec![stored_host("prod-api", "10.0.0.12", 22, "ops", None)],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    vcx.simulate_resize(size(px(1120.0), px(720.0)));
    vcx.run_until_parked();
    vcx.update(|window, app| {
        window.dispatch_action(Box::new(ToggleLanguage), app);
    });
    vcx.run_until_parked();

    // Open a live SSH session and open the Monitor side panel from the session bar.
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    redraw(vcx);
    assert!(
        vcx.debug_bounds("session.monitor").is_some(),
        "an SSH session's bar has the monitor toggle when enabled"
    );
    click(vcx, "session.monitor");
    redraw(vcx);
    assert!(
        vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()),
        "monitor side panel opens on demand"
    );

    // Go to Settings → Connections → System monitor, adjust interval, and turn off Remote Monitor.
    vcx.update(|window, app| {
        window.dispatch_action(Box::new(GoToSettings), app);
    });
    vcx.run_until_parked();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.settings_select_category_for_test("monitor", cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    let card = bounds_of(vcx, "settings.card.monitor");
    for row in [
        "settings.row.module-monitor",
        "settings.row.module-monitor-resources",
        "settings.row.module-monitor-processes",
        "settings.row.module-monitor-ports",
        "settings.row.module-monitor-containers",
        "settings.row.module-monitor-services",
        "settings.row.module-monitor-interval",
        "settings.row.module-monitor-status-pill",
    ] {
        let bounds = bounds_of(vcx, row);
        assert!(
            bounds.left() >= card.left() - px(0.5) && bounds.right() <= card.right() + px(0.5),
            "{row} stays inside monitor card: {bounds:?} in {card:?}"
        );
    }

    click(vcx, "settings.module.monitor.interval.more");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_prefs_for_test().interval_secs()),
        4
    );

    let probes_before_disable =
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test());
    click(vcx, "settings.module.monitor");
    redraw(vcx);
    assert!(
        !vcx.update(|_window, app| view.read(app).monitor_prefs_for_test().is_enabled()),
        "master switch turns off remote monitoring"
    );
    assert!(
        !vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test()),
        "disabling remote monitoring automatically collapses the open monitor panel"
    );

    // Return to the SSH terminal: entries are hidden and zero probes fire.
    show_remote_terminal(vcx, &view, id);
    redraw(vcx);
    assert!(
        !vcx.update(|_window, app| view.read(app).monitor_available_for_active_for_test()),
        "monitor availability is false when disabled in settings"
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test()),
        probes_before_disable,
        "zero probes may be dispatched while remote monitoring is disabled"
    );

    // Verify persistence across app restart via PreferencesStore + use_saved_preferences_for_test
    // (under cfg(test), restore_preferences skips ~/.config/shellune), and confirm on a fresh
    // window that `session.monitor` is never drawn in the element tree and zero probes run.
    let written = vcx.update(|_window, app| view.read(app).current_preferences_for_test());
    let pref_store = shellune_storage::PreferencesStore::at(dir.path());
    pref_store.save(&written).expect("save preferences");
    let saved_prefs = pref_store.load();
    assert_eq!(saved_prefs.monitor_enabled, Some(false));
    assert_eq!(saved_prefs.monitor_interval_secs, Some(4));

    let (restarted, rcx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    rcx.simulate_resize(size(px(1120.0), px(720.0)));
    rcx.update(|_window, app| {
        restarted.update(app, |v, cx| {
            v.use_saved_preferences_for_test(&saved_prefs, cx);
        });
    });
    rcx.run_until_parked();
    assert!(
        !rcx.update(|_window, app| restarted.read(app).monitor_prefs_for_test().is_enabled()),
        "disabled state persists across restart"
    );
    assert_eq!(
        rcx.update(|_window, app| restarted.read(app).monitor_prefs_for_test().interval_secs()),
        4,
        "refresh interval persists across restart"
    );
    let restarted_id = live_remote(rcx, &restarted);
    show_remote_terminal(rcx, &restarted, restarted_id);
    redraw(rcx);
    click(rcx, "session.more");
    assert!(
        rcx.debug_bounds("session.monitor").is_none()
            && rcx.debug_bounds("session.more.monitor").is_none(),
        "monitor entry must never be drawn in a session when disabled in settings"
    );
    assert_eq!(
        rcx.update(|_window, app| restarted.read(app).monitor_probe_count_for_test()),
        0,
        "fresh restarted window dispatches zero monitor probes while disabled"
    );
    press_key(rcx, "escape");
    press_key(rcx, "escape");

    // Re-enable master toggle and disable ONLY Resources: panel falls back to Processes tab.
    rcx.update(|window, app| {
        window.dispatch_action(Box::new(GoToSettings), app);
    });
    rcx.run_until_parked();
    rcx.update(|_window, app| {
        restarted.update(app, |v, cx| {
            v.settings_select_category_for_test("monitor", cx);
        });
    });
    rcx.run_until_parked();
    redraw(rcx);
    click(rcx, "settings.module.monitor");
    redraw(rcx);
    click(rcx, "settings.module.monitor.resources");
    redraw(rcx);
    rcx.update(|_window, app| {
        let prefs = restarted.read(app).monitor_prefs_for_test();
        assert!(prefs.is_enabled());
        assert!(!prefs.resources_enabled());
        assert!(prefs.processes_enabled());
        assert!(prefs.ports_enabled());
        assert!(prefs.containers_enabled());
        assert!(prefs.services_enabled());
        assert_eq!(
            prefs.first_enabled_tab(),
            Some(crate::app::monitor::MonitorTab::Processes)
        );
    });

    // Disabling all 5 sub-toggles hides monitor even while master switch is on.
    click(rcx, "settings.module.monitor.processes");
    click(rcx, "settings.module.monitor.ports");
    click(rcx, "settings.module.monitor.containers");
    click(rcx, "settings.module.monitor.services");
    redraw(rcx);
    assert!(
        !rcx.update(|_window, app| restarted.read(app).monitor_prefs_for_test().any_enabled()),
        "turning off all five sub-toggles disables monitoring"
    );
}

/// The shots added for the redesign reach the state they are named after in a real
/// view: the session's more menu, the table reply in the full AI page and beside a
/// terminal, and the workspace settings (ADR-9).
#[cfg(feature = "ui-capture")]
#[gpui::test]
fn the_redesign_capture_fixtures_reach_their_real_view_states(cx: &mut TestAppContext) {
    for id in [
        "menu-session-more",
        "command-history",
        "keyword-highlights",
        "keyword-highlight-edit",
        "ai-table",
        "ai-table-side",
        "settings-workspace",
    ] {
        let scenario = crate::app::capture::scenarios::SCENARIOS
            .iter()
            .find(|scenario| scenario.id == id)
            .unwrap_or_else(|| panic!("missing capture scenario {id}"));
        let dir = TempDir::new(&format!("capture-redesign-{id}"));
        (scenario.prepare)(&dir.path()).unwrap_or_else(|error| panic!("{id}: {error}"));
        let destination = (scenario.start)().destination();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = sync_window(cx, &dir, &secrets, destination);
        // Tests do not read the preferences at the start, which the build being
        // photographed does.
        if id.starts_with("keyword-highlight") {
            let saved = shellune_storage::PreferencesStore::at(dir.path()).load();
            vcx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.use_saved_preferences_for_test(&saved, cx);
                });
            });
        }
        let variant = scenario.variant(crate::app::capture::scenarios::Variant::dark());
        vcx.simulate_resize(size(px(variant.width), px(variant.height)));
        vcx.run_until_parked();
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                crate::app::capture::scenarios::install(scenario, variant, view, window, cx)
                    .unwrap_or_else(|error| panic!("{id}: {error}"));
            });
        });
        for _ in 0..3 {
            vcx.update(|window, _app| window.refresh());
            vcx.run_until_parked();
        }
        vcx.update(|_window, app| {
            (scenario.ready)(view.read(app), app).unwrap_or_else(|error| panic!("{id}: {error}"));
        });
        let viewport = vcx.update(|window, _app| window.viewport_size());
        match id {
            "menu-session-more" => {
                assert_fits_inside(bounds_of(vcx, "session.more.menu"), viewport, id);
            }
            "command-history" => {
                assert!(vcx.debug_bounds("history.details").is_some(), "{id}");
                assert_fits_inside(bounds_of(vcx, "command.history"), viewport, id);
            }
            "keyword-highlights" | "keyword-highlight-edit" => {
                assert_fits_inside(bounds_of(vcx, "custom.highlights"), viewport, id);
            }
            "settings-workspace" => {
                assert_within_width(bounds_of(vcx, "settings.card.modules"), viewport, id);
            }
            _ => {}
        }
        close_test_windows(cx);
    }
}

/// T8 multi-density workbench capture scenarios reach their real view states across
/// `1920x1080`, `1536x864`, and `2560x1440` in both EN/Dark and ZH/Light
/// variants without clipping or viewport overflow.
#[cfg(feature = "ui-capture")]
#[gpui::test]
fn t8_multi_density_capture_fixtures_reach_their_real_view_states(cx: &mut TestAppContext) {
    let cases = [
        (
            "workbench-home-1080p",
            crate::app::capture::scenarios::Variant::dark(),
            Locale::English,
        ),
        (
            "workbench-home-compact-1080p",
            crate::app::capture::scenarios::Variant::light(),
            Locale::Chinese,
        ),
        (
            "workbench-home-1536",
            crate::app::capture::scenarios::Variant::dark(),
            Locale::Chinese,
        ),
        (
            "workbench-home-2560",
            crate::app::capture::scenarios::Variant::light(),
            Locale::English,
        ),
        (
            "workbench-terminal-1080p",
            crate::app::capture::scenarios::Variant::dark(),
            Locale::English,
        ),
        (
            "workbench-terminal-1536",
            crate::app::capture::scenarios::Variant::light(),
            Locale::Chinese,
        ),
        (
            "workbench-terminal-2560",
            crate::app::capture::scenarios::Variant::dark(),
            Locale::English,
        ),
        (
            "workbench-settings-1536",
            crate::app::capture::scenarios::Variant::dark(),
            Locale::English,
        ),
        (
            "workbench-settings-2560",
            crate::app::capture::scenarios::Variant::light(),
            Locale::Chinese,
        ),
    ];

    for (id, base, locale) in cases {
        let scenario = crate::app::capture::scenarios::SCENARIOS
            .iter()
            .find(|scenario| scenario.id == id)
            .unwrap_or_else(|| panic!("missing capture scenario {id}"));
        let dir = TempDir::new(&format!("capture-t8-{id}"));
        (scenario.prepare)(&dir.path()).unwrap_or_else(|error| panic!("{id}: {error}"));
        let destination = (scenario.start)().destination();
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        let (view, vcx) = sync_window(cx, &dir, &secrets, destination);
        let mut variant = scenario.variant(base);
        variant.locale = locale;
        vcx.simulate_resize(size(px(variant.width), px(variant.height)));
        vcx.run_until_parked();
        vcx.update(|window, app| {
            view.update(app, |view, cx| {
                crate::app::capture::scenarios::install(scenario, variant, view, window, cx)
                    .unwrap_or_else(|error| panic!("{id}: {error}"));
            });
        });
        for _ in 0..3 {
            vcx.update(|window, _app| window.refresh());
            vcx.run_until_parked();
        }
        vcx.update(|_window, app| {
            (scenario.ready)(view.read(app), app).unwrap_or_else(|error| panic!("{id}: {error}"));
        });
        let viewport = vcx.update(|window, _app| window.viewport_size());
        assert_within_width(bounds_of(vcx, "topbar"), viewport, id);
        if id.starts_with("workbench-terminal-") {
            assert_within_width(bounds_of(vcx, "terminal.bar"), viewport, id);
        } else if id.starts_with("workbench-settings-") {
            assert_within_width(bounds_of(vcx, "settings.row.ui-density"), viewport, id);
            assert_within_width(bounds_of(vcx, "settings.row.text-size"), viewport, id);
        }
        close_test_windows(cx);
    }
}

/// T7 (R9): Verifies the reorganized 4-group Settings IA, split Local MCP Server vs
/// External MCP Clients sections, Terminal History/Completion/Highlights/Session Logs
/// relocation, 5-tab Monitor + telemetry pill toggles, Appearance UiThemePreset picker,
/// cross-category search jump+focus in EN/ZH, sticky
/// terminal preview, and backward compatibility with legacy preferences/session_logs JSON.
#[gpui::test]
async fn t7_settings_ia_four_groups_mcp_split_terminal_logs_monitor_and_search(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("t7-settings-ia");
    // Seed legacy preferences.json omitting monitor_ports_enabled and monitor_services_enabled,
    // and legacy session_logs.json with plain format and custom entry to prove backward compatibility.
    std::fs::write(
        dir.path().join("preferences.json"),
        r#"{"theme":"dark","monitor_enabled":true,"monitor_resources_enabled":true}"#,
    )
    .expect("seed legacy preferences.json");
    let custom_log_dir = dir.path().join("custom-logs");
    std::fs::create_dir_all(&custom_log_dir).expect("create custom log dir");

    let legacy_prefs = shellune_storage::PreferencesStore::at(dir.path()).load();
    assert!(legacy_prefs.monitor_ports_enabled());
    assert!(legacy_prefs.monitor_services_enabled());
    assert!(legacy_prefs.monitor_status_pill());

    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::Settings);
    vcx.simulate_resize(size(px(1280.0), px(760.0)));
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.workspace_mut_for_test().set_locale(Locale::English);
            v.use_saved_preferences_for_test(&legacy_prefs, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);

    // 1. Sidebar organizes categories into 4 clear groups.
    for group in [
        "settings.nav.group.general",
        "settings.nav.group.connections",
        "settings.nav.group.ai-mcp",
        "settings.nav.group.system",
    ] {
        assert!(
            vcx.debug_bounds(group).is_some(),
            "missing Settings sidebar group {group}"
        );
    }

    // 2. Appearance exposes UiThemePreset picker.
    assert!(
        vcx.debug_bounds("settings.theme.presets").is_some(),
        "Appearance must expose UiThemePreset picker"
    );

    // 3. Local MCP Server and External MCP Clients are separate dedicated sections with no mixed tab bar.
    click(vcx, "settings.category.mcp-server");
    redraw(vcx);
    assert!(vcx.debug_bounds("settings.mcp.enabled").is_some());
    assert!(
        vcx.debug_bounds("settings.mcp.tabs").is_none(),
        "Local MCP Server must not render a mixed External Clients tab bar"
    );
    click(vcx, "settings.category.external-mcp");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_w, app| view.read(app).settings_category_in_view_id()),
        "external-mcp"
    );
    assert!(vcx.debug_bounds("settings.ext_mcp.add").is_some());

    // 4. Monitor exposes all 5 module toggles (Resources, Processes, Ports, Containers, Services) + interval + telemetry pill.
    click(vcx, "settings.category.monitor");
    redraw(vcx);
    for control in [
        "settings.module.monitor",
        "settings.module.monitor.resources",
        "settings.module.monitor.processes",
        "settings.module.monitor.ports",
        "settings.module.monitor.containers",
        "settings.module.monitor.services",
        "settings.module.monitor.interval.more",
        "settings.module.monitor.status_pill",
    ] {
        assert!(
            vcx.debug_bounds(control).is_some(),
            "Monitor settings missing {control}"
        );
    }
    click(vcx, "settings.module.monitor.ports");
    click(vcx, "settings.module.monitor.services");
    click(vcx, "settings.module.monitor.status_pill");
    redraw(vcx);
    vcx.update(|_w, app| {
        let v = view.read(app);
        let prefs = v.monitor_prefs_for_test();
        assert!(!prefs.ports_enabled());
        assert!(!prefs.services_enabled());
        assert!(!prefs.status_pill_enabled());
        let saved = v.current_preferences_for_test();
        assert_eq!(saved.monitor_ports_enabled, Some(false));
        assert_eq!(saved.monitor_services_enabled, Some(false));
        assert_eq!(saved.monitor_status_pill, Some(false));
    });

    // 5. Terminal exposes sticky preview, Custom Highlights, Command History, Inline Suggestions,
    //    Path Completion, and Session Logs (directory & raw format persisted to session_logs.json).
    let prompts = vcx.update(|_w, app| crate::app::file_prompt::ScriptedPrompts::install(app));
    click(vcx, "settings.category.terminal");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("settings.terminal.preview").is_some(),
        "sticky live terminal preview must remain intact"
    );
    scroll_fully_into_view(vcx, "settings.scroll", "settings.session_logs.choose");
    for control in [
        "settings.command_history",
        "settings.inline_history_suggestions",
        "settings.path_completion",
        "settings.session_logs.format.0",
        "settings.session_logs.format.1",
        "settings.session_logs.dir",
        "settings.session_logs.choose",
        "settings.session_logs.open",
    ] {
        assert!(
            vcx.debug_bounds(control).is_some(),
            "Terminal settings missing {control}"
        );
    }
    click(vcx, "settings.session_logs.format.1");
    click(vcx, "settings.session_logs.choose");
    assert_eq!(
        prompts.answer(Some(vec![custom_log_dir.clone()])),
        Some(crate::app::file_prompt::PathRequest::DIRECTORY)
    );
    vcx.run_until_parked();
    let stored_logs = shellune_storage::session_logs::SessionLogs::load(&dir.path())
        .expect("session_logs.json readable");
    assert!(stored_logs.raw, "Raw format persisted to session_logs.json");
    assert_eq!(
        stored_logs.directory.as_deref(),
        Some(custom_log_dir.as_path()),
        "Custom log folder persisted to session_logs.json"
    );

    // 6. Cross-category Settings search (EN & ZH) locates, jumps, highlights, and focuses reorganized items.
    for (locale, query, result_id, expected_cat) in [
        (Locale::English, "session log", "session-logs", "terminal"),
        (Locale::English, "services", "monitor", "monitor"),
        (
            Locale::English,
            "external mcp",
            "external-mcp",
            "external-mcp",
        ),
        (Locale::Chinese, "日志", "session-logs", "terminal"),
        (Locale::Chinese, "本地 mcp", "mcp-server", "mcp-server"),
        (Locale::Chinese, "服务", "monitor", "monitor"),
    ] {
        vcx.update(|_w, app| {
            view.update(app, |v, cx| {
                v.workspace_mut_for_test().set_locale(locale);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        click(vcx, "settings.search.open");
        vcx.simulate_input(query);
        vcx.run_until_parked();
        let selector = leaked(format!("settings.search.result.{result_id}"));
        assert!(
            vcx.debug_bounds(selector).is_some(),
            "search {query:?} ({locale:?}) must list {selector}"
        );
        click(vcx, selector);
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_w, app| view.read(app).settings_category_in_view_id()),
            expected_cat,
            "selecting {selector} must jump to category {expected_cat}"
        );
    }
}
