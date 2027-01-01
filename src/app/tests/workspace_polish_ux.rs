//! Walking the regions with F6, and the layout at the supported sizes.

use super::*;

/// The design catalogue as a page of its own.
struct CataloguePage(theme::Metrics);

impl gpui::Render for CataloguePage {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        crate::app::catalog::design_catalog(self.0)
    }
}

/// T8 multi-density viewport layout verification (R1-R10): verifies `1920x1080`, `1536x864`,
/// `2560x1440`, and `1680x940` across EN/ZH and Dark/Light themes on Home, Settings, and
/// Terminal + concurrent Right Dock + Bottom Drawer with zero overlap or overflow.
#[gpui::test]
async fn t8_multi_density_viewports_home_settings_terminal_layout_en_zh_dark_light(
    cx: &mut TestAppContext,
) {
    use crate::app::theme::{ThemeChoice, UiDensity};
    use crate::app::workbench::{DockTool, RightDockLayout, WorkbenchLeftMode};

    let dir = TempDir::new("t8-multi-density");
    seed(
        &dir.store(),
        vec![
            stored_host("prod-api", "10.40.0.1", 22, "deploy", Some("Prod")),
            stored_host("prod-db", "10.40.0.2", 22, "postgres", Some("Prod")),
            stored_host("stage-web", "10.40.1.1", 22, "ops", Some("Staging")),
        ],
    );
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, cx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, Workspace::new(), store, trust)
    });
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    assert!(
        !cx.update(|_window, app| view.read(app).workspace().shells().is_empty()),
        "this test needs a local shell"
    );

    // R1 check: switching density from Regular -> Compact at 100% text scale reduces chrome/row
    // heights while keeping body_size() unchanged.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
            view.set_ui_density_for_test(UiDensity::Regular, cx);
        });
    });
    redraw(cx);
    let regular_metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(UiDensity::Compact, cx);
        });
    });
    redraw(cx);
    let compact_metrics = cx.update(|_window, app| view.read(app).metrics_for_test());
    assert_eq!(
        compact_metrics.body_size(),
        regular_metrics.body_size(),
        "Compact density keeps body text size unchanged at 100% text scale"
    );
    assert!(
        compact_metrics.header_height() < regular_metrics.header_height()
            && compact_metrics.list_row_height() < regular_metrics.list_row_height(),
        "Compact density tightens chrome and row heights compared to Regular"
    );
    assert!(
        compact_metrics.hit_target() >= px(theme::HIT_TARGET),
        "Compact density preserves minimum hit target floor"
    );
    // A full page's title keeps its size, margin and distance in step with the density,
    // whatever sits beside it, and a switch draws only a word of its own.
    for density in [
        theme::EffectiveDensity::Compact,
        theme::EffectiveDensity::Regular,
        theme::EffectiveDensity::Comfortable,
    ] {
        let metrics = theme::Metrics::with_density(Zoom::Regular, density);
        let (_, page) = cx
            .cx
            .add_window_view(move |_window, _cx| CataloguePage(metrics));
        page.simulate_resize(size(px(1440.0), px(1000.0)));
        page.run_until_parked();
        let margin = px(24.0) * density.spacing_factor();
        let head = bounds_of(page, "page.header");
        let title = bounds_of(page, "header.title");
        // Bounds are snapped to whole pixels.
        assert!(
            (title.left() - head.left() - margin).abs() < px(1.0),
            "{density:?}"
        );
        assert!(title.top() > head.top() + margin - px(1.0), "{density:?}");
        assert!(title.top() < head.top() + margin + px(8.0), "{density:?}");
        assert_eq!(
            bounds_of(page, "catalog.column.0").left(),
            title.left(),
            "{density:?}: the content starts under the title"
        );
        assert!(page.debug_bounds("catalog.switch.state").is_some());
        // The pieces of a page keep to their column, and what a card holds keeps clear of
        // its edge, so that no fill shows a square corner and no ring is cut.
        for (inner, outer) in [
            ("catalog.card.Disk", "catalog.piece.0"),
            ("catalog.settings", "catalog.piece.1"),
            ("catalog.entry.Chosen entry", "catalog.piece.1"),
            ("catalog.table", "catalog.piece.2"),
        ] {
            assert_inside_bounds(
                bounds_of(page, inner),
                bounds_of(page, outer),
                &format!("{density:?} {inner}"),
            );
        }
        let long_card = format!("catalog.card.{}", crate::app::catalog::LONG_CARD_TITLE);
        let long_end = format!("{long_card}.end");
        for (inner, outer) in [
            ("catalog.settings.row.0", "catalog.settings"),
            ("catalog.settings.row.1", "catalog.settings"),
            ("catalog.table.node", "catalog.table"),
            ("catalog.table.last", "catalog.table"),
            (long_end.as_str(), long_card.as_str()),
        ] {
            let (inside, card) = (bounds_of(page, inner), bounds_of(page, outer));
            let clear = px(3.0);
            assert!(
                inside.left() >= card.left() + clear
                    && inside.right() <= card.right() - clear
                    && inside.bottom() <= card.bottom() - clear,
                "{density:?}: {inner} {inside:?} reaches the edge of {card:?}"
            );
        }
    }
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_ui_density_for_test(UiDensity::Auto, cx);
        });
    });
    redraw(cx);

    let viewports: [(Size<Pixels>, Zoom, &str); 4] = [
        (size(px(1920.0), px(1080.0)), Zoom::Regular, "1920x1080"),
        (size(px(1536.0), px(864.0)), Zoom::Regular, "1536x864"),
        (size(px(2560.0), px(1440.0)), Zoom::Regular, "2560x1440"),
        (size(px(1680.0), px(940.0)), Zoom::Regular, "1680x940"),
    ];
    let themes_locales = [
        (ThemeChoice::Dark, Locale::English),
        (ThemeChoice::Light, Locale::Chinese),
    ];

    // 1. Home & Settings across all 4 viewports x (Dark/EN, Light/ZH).
    for (viewport, zoom, label) in viewports {
        for (theme_choice, locale) in themes_locales {
            let tag = format!("{label} {theme_choice:?} {locale:?}");
            cx.simulate_resize(viewport);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme_choice, cx);
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                    view.set_ui_density_for_test(UiDensity::Auto, cx);
                });
            });
            go(cx, GoToHosts);
            redraw(cx);
            assert_within_width(bounds_of(cx, "topbar"), viewport, &format!("{tag} topbar"));
            assert_eq!(
                cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
                WorkbenchLeftMode::Expanded,
                "{tag}: Home expands unified sidebar on wide viewports"
            );
            let sidebar = bounds_of(cx, "home.sidebar");
            assert!(
                sidebar.origin.x <= px(0.5),
                "{tag}: unified Home sidebar starts at x=0 with no stacked second rail ({sidebar:?})"
            );
            let expected_sidebar = cx.update(|_, app| {
                crate::app::workbench::WorkbenchLeftState::scaled_width(
                    WorkbenchLeftMode::Expanded,
                    view.read(app).metrics_for_test(),
                )
            });
            assert!(
                (sidebar.size.width - expected_sidebar).abs() <= px(1.0),
                "{tag}: expanded sidebar scales with density/zoom ({sidebar:?} vs {expected_sidebar:?})"
            );
            assert_within_width(sidebar, viewport, &format!("{tag} home.sidebar"));
            let search = bounds_of(cx, "hosts.toolbar");
            let title = bounds_of(cx, "header.title");
            let header = bounds_of(cx, "page.header");
            let expected_margin = cx.update(|_, app| {
                crate::app::components::page_horizontal_margin(
                    viewport.width,
                    view.read(app).metrics_for_test(),
                )
            });
            assert!(
                ((title.left() - header.left()) - expected_margin).abs() <= px(1.5),
                "{tag}: page header margin follows viewport breakpoint ({title:?} vs {header:?}, expected={expected_margin:?})"
            );
            let max_col = cx.update(|_, _| {
                crate::app::theme::metrics().scale(crate::app::components::PAGE_LIST_MAX_WIDTH)
            });
            assert!(
                (search.left() - header.left()).abs() <= px(1.5)
                    && (search.right() - header.right()).abs() <= px(1.5)
                    && search.left() <= title.left()
                    && search.size.width <= max_col + px(1.5),
                "{tag}: the search aligns with the centered page header ({search:?}, header={header:?}, max={max_col:?})"
            );

            // Settings Appearance at every viewport.
            go(cx, GoToSettings);
            redraw(cx);
            assert_within_width(
                bounds_of(cx, "topbar"),
                viewport,
                &format!("{tag} settings topbar"),
            );
            assert_within_width(
                bounds_of(cx, "settings.row.ui-density"),
                viewport,
                &format!("{tag} settings.row.ui-density"),
            );
            assert_within_width(
                bounds_of(cx, "settings.row.text-size"),
                viewport,
                &format!("{tag} settings.row.text-size"),
            );
            if viewport.width >= px(2000.0) {
                let appearance = bounds_of(cx, "settings.group.appearance");
                let scroll = bounds_of(cx, "settings.scroll");
                let title = bounds_of(cx, "header.title");
                let max_col = cx.update(|_, _| {
                    crate::app::theme::metrics()
                        .scale(crate::app::components::PAGE_SETTINGS_MAX_WIDTH)
                });
                assert!(
                    appearance.size.width > px(600.0) && appearance.size.width <= max_col + px(1.5),
                    "{tag}: settings content stops at PAGE_SETTINGS_MAX_WIDTH ({appearance:?}, max={max_col:?})"
                );
                let left_margin = appearance.left() - scroll.left();
                let right_margin = scroll.right() - appearance.right();
                assert!(
                    (left_margin - right_margin).abs() <= px(4.0),
                    "{tag}: settings content is symmetrically centered on 4K ({left_margin:?} vs {right_margin:?})"
                );
                assert!(
                    (title.left() - appearance.left()).abs() <= px(2.0),
                    "{tag}: settings header title aligns with centered content ({title:?} vs {appearance:?})"
                );
            }
        }
    }

    // 1b. R1 regression: 150% zoom segmented controls on 1920x1080, 720x480, and a narrow
    // wrap viewport keep every segment inside its track bounds (single-row on 1920x1080,
    // cleanly wrapped with enclosed track background/border when `floor > cap`), and
    // WorkspaceTab::Ai returns to the top (`Item::Modules`).
    for (viewport, density, expect_single_row, label) in [
        (
            size(px(1920.0), px(1080.0)),
            UiDensity::Auto,
            true,
            "1920x1080@150%",
        ),
        (
            size(px(720.0), px(480.0)),
            UiDensity::Auto,
            false,
            "720x480@150%",
        ),
        (
            size(px(520.0), px(480.0)),
            UiDensity::Comfortable,
            false,
            "520x480@150%-wrap",
        ),
    ] {
        cx.simulate_resize(viewport);
        cx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.set_theme_choice_for_test(ThemeChoice::Dark, cx);
                view.workspace_mut_for_test().set_locale(Locale::English);
                view.set_zoom_for_test(Zoom::ExtraLarge, cx);
                view.set_ui_density_for_test(density, cx);
            });
        });
        go(cx, GoToSettings);
        redraw(cx);
        for (track_id, count) in [("settings.density", 4usize), ("settings.zoom", 6usize)] {
            scroll_wholly_into_view(cx, "settings.scroll", track_id);
            redraw(cx);
            let track = bounds_of(cx, track_id);
            assert_within_width(track, viewport, &format!("{label} {track_id}"));
            let first = bounds_of(cx, &format!("{track_id}.0"));
            for idx in 0..count {
                let btn = bounds_of(cx, &format!("{track_id}.{idx}"));
                assert!(
                    btn.left() >= track.left() - px(1.0)
                        && btn.right() <= track.right() + px(1.0)
                        && btn.top() >= track.top() - px(1.0)
                        && btn.bottom() <= track.bottom() + px(1.0),
                    "{label}: {track_id}.{idx} ({btn:?}) must stay completely inside track ({track:?})"
                );
                if expect_single_row {
                    assert!(
                        (btn.top() - first.top()).abs() <= px(1.5),
                        "{label}: {track_id}.{idx} ({btn:?}) stays on one row with {track_id}.0 ({first:?})"
                    );
                }
            }
        }
    }
    // Switching back to WorkspaceTab::Ai from Local MCP reveals the top of Workspace (`Item::Modules`).
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
            view.set_ui_density_for_test(UiDensity::Auto, cx);
        });
    });
    redraw(cx);
    click(cx, "settings.category.workspace");
    redraw(cx);
    click(cx, "settings.ai.nav.mcp-server");
    redraw(cx);
    click(cx, "settings.ai.nav.ai-providers");
    redraw(cx);
    let scroll_bounds = bounds_of(cx, "settings.scroll");
    let modules_group = bounds_of(cx, "settings.card.modules");
    assert!(
        modules_group.top() >= scroll_bounds.top() - px(1.0)
            && modules_group.bottom() <= scroll_bounds.bottom() + px(1.0),
        "clicking settings.ai.nav.ai-providers reveals Optional modules at top ({modules_group:?} in {scroll_bounds:?})"
    );

    // 2. Terminal + Concurrent Right Dock (Monitor + AI) + Bottom Drawer across all 4 viewports.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_zoom_for_test(Zoom::Regular, cx);
            view.set_theme_choice_for_test(ThemeChoice::Dark, cx);
            view.workspace_mut_for_test().set_locale(Locale::English);
        });
    });
    go(cx, GoToLocalShells);
    new_default_shell(cx);
    redraw(cx);
    click(cx, "session.monitor");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
        vec![DockTool::Monitor, DockTool::Ai]
    );

    for (viewport, zoom, label) in viewports {
        for (theme_choice, locale) in themes_locales {
            let tag = format!("terminal {label} {theme_choice:?} {locale:?}");
            cx.simulate_resize(viewport);
            cx.update(|_window, app| {
                view.update(app, |view, cx| {
                    view.set_theme_choice_for_test(theme_choice, cx);
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_zoom_for_test(zoom, cx);
                });
            });
            redraw(cx);

            assert_within_width(bounds_of(cx, "topbar"), viewport, &format!("{tag} topbar"));
            let bar = bounds_of(cx, "terminal.bar");
            assert_within_width(bar, viewport, &format!("{tag} terminal.bar"));
            assert!(
                bar.bottom() <= viewport.height + px(1.0),
                "{tag}: unified bottom bar stays inside viewport height ({bar:?} in {viewport:?})"
            );

            let layout = cx.update(|_window, app| view.read(app).right_dock_layout_for_test());
            assert_eq!(
                layout,
                RightDockLayout::SideBySide,
                "{tag}: wide viewports show Monitor + AI SideBySide"
            );
            let term = bounds_of(cx, "workspace.terminal_slot");
            let primary = bounds_of(cx, "right_dock.primary");
            let secondary = bounds_of(cx, "right_dock.secondary");
            let drawer = bounds_of(cx, "bottom_drawer");
            assert_within_width(term, viewport, &format!("{tag} terminal_slot"));
            assert_within_width(primary, viewport, &format!("{tag} primary"));
            assert_within_width(secondary, viewport, &format!("{tag} secondary"));
            assert_within_width(drawer, viewport, &format!("{tag} bottom_drawer"));
            assert!(
                term.right() <= primary.left() + px(1.0)
                    && primary.right() <= secondary.left() + px(1.0),
                "{tag}: terminal, primary dock, and secondary dock never overlap ({term:?}, {primary:?}, {secondary:?})"
            );
            assert!(
                drawer.bottom() <= bar.top() + px(1.0) && term.size.height > px(80.0),
                "{tag}: bottom drawer sits cleanly above terminal.bar while preserving terminal rows"
            );
        }
    }
}

/// R3 acceptance #4: pure keyboard `F6` / `Shift+F6` cycles focus forward and backward
/// across all open terminal workbench regions (Left Sidebar, Center Terminal, Right Dock
/// concurrent & single-slot panels, and Bottom Drawer) without closing any panel, while
/// strictly preserving top priority and safety semantics for pending MCP approval banners.
#[gpui::test]
async fn r3_keyboard_f6_cycles_workbench_regions_without_closing_panels(cx: &mut TestAppContext) {
    use crate::app::mcp::McpStop;
    use crate::app::workbench::{
        BottomDrawerTab, DockTool, RightDockLayout, WorkbenchLeftMode, WorkbenchRegion,
    };

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let pane = cx
        .update(|_window, app| view.read(app).pane_of(id).cloned())
        .expect("live remote pane");
    let files = FileAnswers::accepting();
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(id, "web", "deploy@10.0.0.5:22", Box::new(files), cx);
            view.set_monitor_ssh_connected_for_test();
        });
    });

    // Open all 4 workbench regions on a wide viewport:
    // Left Sidebar (Expanded) + Center Terminal + Right Dock (Files + AI SideBySide) + Bottom Drawer.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    go(cx, crate::app::actions::ToggleSidebar);
    click(cx, "session.files");
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_ai_panel(cx);
        });
    });
    go(cx, crate::app::actions::ToggleBottomDrawer);
    redraw(cx);

    let assert_all_four_open = |cx: &mut VisualTestContext, view: &Entity<ShelluneView>| {
        assert_eq!(
            cx.update(|_window, app| view.read(app).workbench_left_mode_for_test()),
            WorkbenchLeftMode::Expanded,
            "left sidebar must stay Expanded during F6/Shift+F6 cycling"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).right_dock_slots_for_test()),
            vec![DockTool::Files, DockTool::Ai],
            "concurrent right dock slots (Files + AI) must remain open"
        );
        assert!(
            cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()),
            "bottom drawer must remain open during F6/Shift+F6 cycling"
        );
        assert_eq!(
            cx.update(|_window, app| view.read(app).active_session()),
            Some(id),
            "central terminal session must stay active"
        );
    };
    assert_all_four_open(cx, &view);
    assert_eq!(
        cx.update(|window, app| view.read(app).workbench_visible_regions_for_test(window)),
        vec![
            WorkbenchRegion::LeftSidebar,
            WorkbenchRegion::CenterTerminal,
            WorkbenchRegion::RightDock(DockTool::Files),
            WorkbenchRegion::RightDock(DockTool::Ai),
            WorkbenchRegion::BottomDrawer,
        ]
    );

    // Place initial keyboard focus in the central terminal pane.
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::CenterTerminal)
    );

    // 1. Forward F6 full cycle across all 5 visible stops (4 workbench areas, 2 concurrent right slots).
    let expected_forward = [
        WorkbenchRegion::RightDock(DockTool::Files),
        WorkbenchRegion::RightDock(DockTool::Ai),
        WorkbenchRegion::BottomDrawer,
        WorkbenchRegion::LeftSidebar,
        WorkbenchRegion::CenterTerminal,
    ];
    for expected in expected_forward {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        redraw(cx);
        assert_all_four_open(cx, &view);
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(expected),
            "F6 should advance focus to {expected:?}"
        );
        match expected {
            WorkbenchRegion::LeftSidebar => {
                let search =
                    cx.update(|_window, app| view.read(app).workbench_quick_search_for_test());
                assert!(
                    cx.update(|window, app| search.read(app).focus_handle().is_focused(window)),
                    "LeftSidebar focus lands on Quick Host Tree search input"
                );
            }
            WorkbenchRegion::CenterTerminal => {
                assert!(
                    cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)),
                    "CenterTerminal focus lands on the active terminal pane"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Files) => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .files_container_focus_for_test()
                            .contains_focused(window, app)
                    }),
                    "Files right dock focus resides inside files_container_focus"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Ai) => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .destination_focus(Destination::Ai)
                            .contains_focused(window, app)
                    }),
                    "AI right dock focus resides inside Destination::Ai focus tree"
                );
            }
            WorkbenchRegion::BottomDrawer => {
                assert!(
                    cx.update(|window, app| {
                        view.read(app)
                            .bottom_drawer_focus_for_test()
                            .contains_focused(window, app)
                    }),
                    "BottomDrawer focus resides inside bottom_drawer_focus"
                );
            }
            WorkbenchRegion::RightDock(DockTool::Notes | DockTool::Monitor) => unreachable!(),
        }
    }

    // 2. Backward Shift+F6 full reverse cycle with all panels kept open.
    let expected_backward = [
        WorkbenchRegion::LeftSidebar,
        WorkbenchRegion::BottomDrawer,
        WorkbenchRegion::RightDock(DockTool::Ai),
        WorkbenchRegion::RightDock(DockTool::Files),
        WorkbenchRegion::CenterTerminal,
    ];
    for expected in expected_backward {
        cx.simulate_keystrokes("shift-f6");
        cx.run_until_parked();
        redraw(cx);
        assert_all_four_open(cx, &view);
        assert_eq!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(expected),
            "Shift+F6 should step focus back to {expected:?}"
        );
    }

    // 3. Bottom drawer with an active TextField (Command History): F6 enters it and leaves it cleanly.
    // Every page keeps the header where it is, at the height the drawer was given.
    let header = bounds_of(cx, "bottom_drawer.header");
    for tab in ["forwards", "blocks", "transfers", "history"] {
        click(cx, &format!("drawer.tab.{tab}"));
        redraw(cx);
        assert_eq!(bounds_of(cx, "bottom_drawer.header"), header, "{tab}");
    }
    click(cx, "drawer.tab.history");
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(BottomDrawerTab::History)
    );
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::BottomDrawer),
        "opening History drawer focuses its search input inside BottomDrawer"
    );
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::LeftSidebar),
        "pressing F6 from the History search TextField moves to LeftSidebar without closing drawer"
    );
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // 4. Right Dock with Monitor + Notes (concurrent SideBySide, then degraded SingleTabbed).
    click(cx, "files.close"); // close Files -> [Ai]
    click(cx, "session.monitor"); // open Monitor -> [Ai, Monitor]
    go(cx, crate::app::keymap::AiTogglePanel); // close Ai -> [Monitor]
    go(cx, crate::app::keymap::NotesTogglePanel); // open Notes -> [Monitor, Notes]
    redraw(cx);
    let slots = cx.update(|_window, app| view.read(app).right_dock_slots_for_test());
    assert!(
        slots.contains(&DockTool::Monitor) && slots.contains(&DockTool::Notes),
        "Monitor and Notes coexist concurrently in the right dock: {slots:?}"
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    // Step into both Right Dock slots and verify real focus handles inside Monitor and Notes.
    let mut visited_right = Vec::new();
    for _ in 0..2 {
        cx.simulate_keystrokes("f6");
        cx.run_until_parked();
        redraw(cx);
        let region = cx.update(|window, app| {
            view.read(app)
                .workbench_focused_region_for_test(window, app)
        });
        visited_right.push(region);
    }
    assert!(
        visited_right.contains(&Some(WorkbenchRegion::RightDock(DockTool::Monitor)))
            && visited_right.contains(&Some(WorkbenchRegion::RightDock(DockTool::Notes))),
        "F6 visits both Monitor and Notes when open concurrently: {visited_right:?}"
    );

    // Resize to SingleTabbed width (820x640, left sidebar auto-hidden): F6 cycles Terminal -> active dock -> Drawer.
    cx.simulate_resize(size(px(820.0), px(640.0)));
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|_window, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    let single_visible =
        cx.update(|window, app| view.read(app).workbench_visible_regions_for_test(window));
    assert_eq!(
        single_visible.len(),
        3,
        "SingleTabbed layout exposes [CenterTerminal, RightDock(active), BottomDrawer]: {single_visible:?}"
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
    });
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(single_visible[1])
    );
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::BottomDrawer)
    );
    assert!(cx.update(|_window, app| view.read(app).bottom_drawer_open_for_test()));

    // 5. Pending MCP approval banner keeps strict top priority over workbench cycling on F6/Shift+F6.
    cx.simulate_resize(size(px(1920.0), px(1080.0)));
    cx.run_until_parked();
    let (approval, mut approval_call) = mcp_injected_approval(
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: id.to_string(),
            session_label: "web".to_owned(),
            command: "pwd".to_owned(),
        },
        120,
    );
    cx.update(|window, app| {
        let handle = pane.read(app).focus_handle().clone();
        window.focus(&handle);
        view.update(app, |v, cx| v.mcp_push_approval_for_test(approval, cx));
    });
    cx.run_until_parked();
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| view.update(app, |v, cx| v.mcp_focused_stop_for_test(window, cx))),
        Some(McpStop::ApprovalDeny),
        "when an MCP approval is waiting, F6 must still focus the approval banner's Reject control"
    );
    assert!(mcp_injected_decision(&mut approval_call).is_none());
    cx.simulate_keystrokes("shift-f6");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| view.update(app, |v, cx| v.mcp_focused_stop_for_test(window, cx))),
        None,
        "Shift+F6 leaves the MCP approval banner back to the prior work focus"
    );
    assert_eq!(
        cx.update(|window, app| view
            .read(app)
            .workbench_focused_region_for_test(window, app)),
        Some(WorkbenchRegion::CenterTerminal)
    );
    // Reject the pending MCP request and confirm F6 resumes workbench cycling cleanly.
    click(cx, "mcp.approval.deny");
    assert!(matches!(
        mcp_injected_decision(&mut approval_call),
        Some(Ok(shellune_mcp::ApprovalDecision::Denied { .. }))
    ));
    cx.run_until_parked();
    redraw(cx);
    cx.simulate_keystrokes("f6");
    cx.run_until_parked();
    redraw(cx);
    assert!(
        matches!(
            cx.update(|window, app| view
                .read(app)
                .workbench_focused_region_for_test(window, app)),
            Some(WorkbenchRegion::RightDock(_))
        ),
        "once no MCP approval is waiting, F6 resumes cycling workbench regions"
    );
}

/// R1: every page has one column on its left. It switches pages, lists the categories of
/// the current one and folds; where the window has no room it opens over the page and gives
/// the keyboard back.
#[gpui::test]
async fn one_sidebar_switches_pages_and_lists_the_categories_of_each(cx: &mut TestAppContext) {
    use crate::app::actions::ToggleSidebar;
    use crate::app::workbench::WorkbenchLeftMode::{Expanded, Hidden, Rail};

    let (view, cx) = remote_view(cx);
    cx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    live_remote(cx, &view);
    let host = cx.update(|_, app| {
        view.update(app, |view, cx| {
            for index in 0..40 {
                view.notes_create_for_test(
                    &format!("Note {index}"),
                    vec![format!("tag-{index}")],
                    shellune_core::NoteScope::Global,
                    "text",
                    cx,
                )
                .expect("a note");
            }
            let host = view.book_for_test().records()[0].clone();
            for (scope, words) in [
                (format!("host:{}", host.id()), "first"),
                ("global".to_owned(), "second"),
            ] {
                let message = shellune_storage::AiHistoryMessage::new(
                    shellune_storage::AiMessageRole::User,
                    words,
                    1,
                );
                view.ai_push_message_for_test(&scope, message, cx);
            }
            host.name().to_owned()
        })
    });
    let mode = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).workbench_left_mode_for_test())
    };
    let overlay = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).workbench_left_overlay_for_test())
    };
    let saved = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).workbench_left_saved_for_test())
    };
    let settle = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        redraw(cx);
        redraw(cx);
    };
    // The page, its icon, the sheet beside the sidebar and one category of it.
    let pages = [
        (
            Destination::Hosts,
            "nav.hosts",
            "home.card",
            "hosts.view.all",
        ),
        (
            Destination::Ai,
            "nav.ai",
            "ai.fullscreen.sheet",
            "ai.sidebar.item.0",
        ),
        (
            Destination::Notes,
            "nav.notes",
            "notes.sheet",
            "notes.filter.all",
        ),
        (
            Destination::Settings,
            "nav.settings",
            "settings",
            "settings.category.appearance",
        ),
        (
            Destination::LocalShells,
            "nav.local",
            "workspace.terminal_slot",
            "workbench.quick_hosts.search",
        ),
    ];

    for (window, zoom, wide) in [
        (size(px(1120.0), px(720.0)), Zoom::Regular, true),
        (size(px(720.0), px(480.0)), Zoom::Regular, false),
        (size(px(720.0), px(480.0)), Zoom::Comfortable, false),
    ] {
        cx.simulate_resize(window);
        cx.update(|_, app| view.update(app, |view, cx| view.set_zoom_for_test(zoom, cx)));
        go(cx, GoToHosts);
        settle(cx);
        for (page, icon, sheet, category) in pages {
            let tag = format!("{page:?} {window:?} {zoom:?}");
            let metrics = cx.update(|_, app| view.read(app).metrics_for_test());
            click(cx, icon);
            settle(cx);
            assert_eq!(destination_of(&view, cx), page, "{tag}: one press");
            let terminal = page == Destination::LocalShells;
            let folded = if terminal { Hidden } else { Rail };
            assert_eq!(
                mode(cx),
                if wide && !terminal { Expanded } else { folded },
                "{tag}"
            );
            if terminal || !wide {
                go(cx, ToggleSidebar);
                settle(cx);
            }
            assert_eq!(overlay(cx), !wide, "{tag}");
            let column = bounds_of(
                cx,
                if page == Destination::Hosts {
                    "home.sidebar"
                } else {
                    "workbench.sidebar"
                },
            );
            assert!(column.left() <= px(0.5), "{tag}");
            let expected_width =
                crate::app::workbench::WorkbenchLeftState::scaled_width(Expanded, metrics);
            assert!(
                (column.size.width - expected_width).abs() < px(1.0),
                "{tag}: {column:?} vs {expected_width:?}"
            );
            assert!(column.bottom() <= window.height + px(0.5), "{tag}");
            if wide {
                let content = bounds_of(cx, sheet);
                assert!(
                    content.left() >= column.right() - px(1.0),
                    "{tag}: {content:?}"
                );
                assert!(
                    content.left() - column.right() <= px(2.0),
                    "{tag}: nothing stands between them, {content:?}"
                );
                if !terminal {
                    assert!(
                        content.right() >= window.width - px(1.0)
                            && content.bottom() >= window.height - px(1.0),
                        "{tag}: a page reaches the window's edges, {content:?}"
                    );
                }
            }
            // The switches stay in view whatever the categories take.
            for switch in pages.map(|page| page.1).into_iter().chain([
                "topbar.batch",
                "nav.logs",
                "workbench.sidebar.collapse",
            ]) {
                assert_inside_bounds(bounds_of(cx, switch), column, &format!("{tag} {switch}"));
            }
            let list = bounds_of(cx, "workbench.sidebar.categories");
            assert!(list.top() >= bounds_of(cx, "nav.hosts").bottom(), "{tag}");
            assert!(
                list.bottom() <= bounds_of(cx, "nav.settings").top(),
                "{tag}"
            );
            assert!(list.contains(&bounds_of(cx, category).center()), "{tag}");
            let inside = |cx: &mut VisualTestContext| {
                cx.update(|window, app| {
                    view.read(app)
                        .workbench_left_focus_for_test()
                        .contains_focused(window, app)
                })
            };
            if !wide {
                // It holds the keyboard until Escape, a press beside it or another page.
                assert_eq!(inside(cx), page != Destination::Settings, "{tag}");
                if page == Destination::Notes {
                    press_key(cx, "shift-tab");
                    settle(cx);
                    assert!(inside(cx), "{tag}: Tab goes round in it");
                }
                press_key(cx, "escape");
                settle(cx);
                assert!(!overlay(cx) && !inside(cx), "{tag}");
                assert_eq!(destination_of(&view, cx), page, "{tag}");
                go(cx, ToggleSidebar);
                settle(cx);
                assert!(overlay(cx), "{tag}");
                cx.simulate_click(
                    gpui::point(window.width - px(20.0), window.height - px(60.0)),
                    gpui::Modifiers::default(),
                );
                settle(cx);
                assert!(!overlay(cx) && !inside(cx), "{tag}: a press beside it");
                go(cx, ToggleSidebar);
                settle(cx);
                click(cx, "nav.logs");
                settle(cx);
                assert!(!overlay(cx), "{tag}: another page");
                assert_eq!(destination_of(&view, cx), Destination::Logs, "{tag}");
            } else if terminal {
                go(cx, ToggleSidebar);
                settle(cx);
                assert_eq!(mode(cx), Hidden);
            }
        }
        assert_eq!(saved(cx), None, "an overlay is not a choice to keep");
    }

    // The conversations answer to the name of their host.
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    cx.update(|_, app| view.update(app, |view, cx| view.set_zoom_for_test(Zoom::Regular, cx)));
    go(cx, crate::app::keymap::GoToAi);
    settle(cx);
    let found = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                let field = view.history_search_field(cx);
                field.update(cx, |field, cx| field.set_text(text, cx));
            })
        });
        settle(cx);
        cx.update(|_, app| view.read(app).ai_sidebar_titles_for_test())
    };
    assert_eq!(found(cx, "").len(), 2);
    assert_eq!(found(cx, &host), ["first"]);

    // Folding is kept, and a page without categories leaves the choice alone.
    go(cx, ToggleSidebar);
    settle(cx);
    assert_eq!((mode(cx), saved(cx)), (Rail, Some(Rail)));
    for icon in ["topbar.batch", "nav.logs"] {
        click(cx, icon);
        settle(cx);
        go(cx, ToggleSidebar);
        settle(cx);
        assert_eq!((mode(cx), saved(cx)), (Rail, Some(Rail)), "{icon}");
    }
    let kept = cx.update(|_, app| view.read(app).current_preferences_for_test());
    assert_eq!(kept.workbench_left_mode(), "rail");
    click(cx, "nav.hosts");
    settle(cx);
    assert_eq!(mode(cx), Rail);
    go(cx, ToggleSidebar);
    settle(cx);
    assert_eq!((mode(cx), saved(cx)), (Expanded, Some(Expanded)));
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.use_saved_preferences_for_test(&kept, cx)
        });
    });
    settle(cx);
    assert_eq!(mode(cx), Rail, "the next start folds it again");

    // The new-terminal menu makes a serial connection, which the sidebar used to.
    click(cx, "header.primary");
    settle(cx);
    click(cx, "launcher.serial");
    settle(cx);
    assert!(cx.debug_bounds("connection.field.device").is_some());
    press_key(cx, "escape");
    settle(cx);
    assert!(cx.debug_bounds("connection.field.device").is_none());

    // R7: the workspace menu's session actions and the session management page.
    let live = cx
        .update(|_, app| {
            view.read(app)
                .workspace()
                .sessions()
                .items()
                .iter()
                .find(|session| matches!(session.state(), SessionState::Connected))
                .map(Session::id)
        })
        .expect("the live remote session is still open");
    click(cx, "header.primary");
    settle(cx);
    click(cx, "launcher.more");
    settle(cx);
    assert!(
        cx.debug_bounds("launcher.sessions.reconnect_all.disabled")
            .is_some(),
        "a live session alone leaves reconnect all disabled"
    );
    assert!(
        cx.debug_bounds("launcher.sessions.disconnect_all")
            .is_some(),
        "an open session enables disconnect all"
    );
    click(cx, "launcher.sessions.manage");
    settle(cx);
    assert_eq!(destination_of(&view, cx), Destination::Sessions);
    assert!(cx.debug_bounds("sessions.page").is_some());
    assert!(cx.debug_bounds("row.0").is_some());
    assert!(
        cx.debug_bounds("session.header.rule").is_none(),
        "the sessions workspace page shares the head's surface without a hairline"
    );

    // The sessions page owns its keys: typing, arrows, Enter and Delete never reach
    // the hidden hosts search or list (R7).
    let tabs_before = cx.update(|_, app| view.read(app).open_tabs());
    let hosts_cursor_before = cx.update(|_, app| view.read(app).hosts_cursor());
    cx.simulate_keystrokes("x");
    settle(cx);
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().search().to_owned()),
        "",
        "typing on the sessions page never changes the hidden hosts search"
    );
    press_key(cx, "delete");
    press_key(cx, "down");
    press_key(cx, "enter");
    settle(cx);
    assert!(cx.debug_bounds("hosts.confirm").is_none());
    assert_eq!(destination_of(&view, cx), Destination::Sessions);
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        tabs_before,
        "keys on the sessions page never open or switch hosts"
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_cursor()),
        hosts_cursor_before,
        "keys on the sessions page never move the hidden hosts cursor"
    );

    // The page filters by name and by host/address, and shows a clearable no-match state.
    type_into(cx, "sessions.search", "web");
    settle(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    clear_field(cx, "sessions.search", 3);
    type_into(cx, "sessions.search", "10.0.0.5");
    settle(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    clear_field(cx, "sessions.search", 8);
    type_into(cx, "sessions.search", "no-such-session");
    settle(cx);
    assert!(cx.debug_bounds("sessions.empty").is_some());
    assert!(cx.debug_bounds("row.0").is_none());
    click(cx, "sessions.clear_filter");
    settle(cx);
    assert!(cx.debug_bounds("row.0").is_some());

    // Connected-only hides the ended session until switched off, and reconnect all
    // runs the single-session reconnect path for it.
    click(cx, "sessions.connected_only");
    settle(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.simulate_remote_drop_for_test(live, SessionFailure::ConnectionLost, cx);
        });
    });
    settle(cx);
    assert!(
        cx.debug_bounds("row.0").is_none(),
        "connected-only hides a session that is no longer connected"
    );
    click(cx, "sessions.connected_only");
    settle(cx);
    assert!(cx.debug_bounds("row.0").is_some());
    click(cx, "header.primary");
    settle(cx);
    click(cx, "launcher.more");
    settle(cx);
    assert!(
        cx.debug_bounds("launcher.sessions.reconnect_all").is_some(),
        "an ended session enables reconnect all"
    );
    click(cx, "launcher.sessions.reconnect_all");
    settle(cx);
    assert!(
        cx.update(|_, app| view.read(app).remote_state().is_some()),
        "reconnect all reused the single-session reconnect form"
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).open_tabs()),
        vec![live],
        "reconnect all kept the session's tab"
    );
}
