//! The command palette.

use super::*;

#[gpui::test]
async fn palette_never_runs_or_moves_a_result_while_choosing_an_ime_candidate(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let (view, cx) = remote_view(cx);
    go(cx, crate::app::actions::OpenPalette);
    let first = cx.update(|_, app| view.read(app).palette_selected_title());
    assert!(first.is_some());
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "web", None, window, cx);
        });
    });
    cx.run_until_parked();
    // Marked text is rendered by the field but only enters the search
    // model after the platform commits the candidate.
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title()),
        first
    );
    for key in ["down", "up", "tab", "enter", "shift-enter", "escape"] {
        press_key(cx, key);
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.palette_open(), "{key} belongs to the input method");
            assert_eq!(v.palette_selected_title(), first, "{key}");
            assert!(v.open_tabs().is_empty(), "{key}");
        });
    }
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_text_in_range(None, "web", window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .as_deref(),
        Some("web")
    );
    // R8: Redundant scope segmented bar is removed from the palette overlay.
    assert!(cx.debug_bounds("palette.all").is_none());
    assert!(cx.debug_bounds("palette.connections").is_none());

    // Exact saved host address is NOT blindly suppressed by QuickConnectDirect,
    // whereas an unknown user@host[:port] puts QuickConnectDirect first.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_palette_search("deploy@10.0.0.5".to_owned(), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .as_deref(),
        Some("web"),
        "exact saved host stays ahead of QuickConnectDirect"
    );
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_palette_search("deploy@10.9.9.9:2222".to_owned(), window, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .is_some_and(|title| title.contains("deploy@10.9.9.9:2222")),
        "unknown quick-connect target stays at index 0"
    );
    // QuickConnectDirect never splits Group::Hosts into non-contiguous sections.
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_palette_search("web@10.0.0.9".to_owned(), window, cx);
        });
    });
    cx.run_until_parked();
    let result_groups = cx.update(|_, app| view.read(app).palette_result_groups());
    let mut seen_groups = Vec::new();
    for group in result_groups {
        if seen_groups.last() != Some(&group) {
            assert!(
                !seen_groups.contains(&group),
                "palette group {group:?} was split into duplicate headings: {seen_groups:?}"
            );
            seen_groups.push(group);
        }
    }

    // Settings category search lands directly on the consolidated 8 categories (R3, R8).
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_palette_search("> webdav".to_owned(), window, cx);
        });
    });
    cx.run_until_parked();
    press_key(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.update(app, |v, _| v.workspace_mut_for_test().destination())),
        Destination::Settings
    );
    assert!(
        cx.debug_bounds("settings.backup.export").is_some()
            && cx.debug_bounds("settings.import").is_some(),
        "Data & Sync category opened via palette"
    );

    // R1: UiZoomIn / UiZoomOut / UiZoomReset shortcuts step cleanly through the 6 tiers.
    let initial_zoom =
        cx.update(|_, app| view.update(app, |v, _| v.workspace_mut_for_test().zoom()));
    go(cx, crate::app::keymap::UiZoomIn);
    let zoomed_in = cx.update(|_, app| view.update(app, |v, _| v.workspace_mut_for_test().zoom()));
    assert!(zoomed_in.percent() > initial_zoom.percent());
    go(cx, crate::app::keymap::UiZoomReset);
    assert_eq!(
        cx.update(|_, app| view.update(app, |v, _| v.workspace_mut_for_test().zoom())),
        crate::app::theme::Zoom::Regular
    );
    go(cx, crate::app::keymap::UiZoomOut);
    assert_eq!(
        cx.update(|_, app| view.update(app, |v, _| v.workspace_mut_for_test().zoom())),
        crate::app::theme::Zoom::Compact
    );
    go(cx, crate::app::keymap::UiZoomReset);
}

/// The commands of a tab row and of a highlight rule stay out of sight until the pointer
/// or the keyboard is on the row, and the keys no footer lists any more still work.
#[gpui::test]
async fn row_commands_appear_with_the_keyboard_and_answer_their_keys(cx: &mut TestAppContext) {
    let dir = TempDir::new("row-commands");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.3.1", 22, "ops", None)],
    );
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);

    // R8: Saved layout templates are indexed directly in the Cmd/Ctrl+K command palette.
    {
        use shellune_core::{PaneNode, PaneTarget, WorkspaceSnapshot, WorkspaceTab};
        use shellune_storage::templates::{LayoutTemplate, Templates};
        let tab = WorkspaceTab::new(
            "Ops Split",
            PaneNode::leaf(PaneTarget::local(None), Default::default()),
        )
        .expect("tab");
        let snapshot = WorkspaceSnapshot::new(vec![tab], Default::default()).expect("snap");
        Templates::update(
            &dir.path(),
            None,
            Some(LayoutTemplate {
                name: "Prod Ops Layout".to_owned(),
                layout: snapshot,
            }),
        )
        .expect("persist templates");
    }
    let first = live_remote(cx, &view);
    let second = live_remote_second(cx, &view, first);
    let tabs = |cx: &mut VisualTestContext| cx.update(|_, app| view.read(app).open_tabs());
    assert_eq!(tabs(cx), vec![first, second]);

    // R8: Executing ApplyLayoutTemplate from the command palette while live tabs/sessions
    // exist opens the template in an additional window instead of wiping/orphaning current tabs.
    let windows_before = cx.update(|_, app| app.windows().len());
    go(cx, crate::app::actions::OpenPalette);
    cx.update(|window, app| {
        view.update(app, |v, cx| {
            v.set_palette_search("Prod Ops Layout".to_owned(), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .as_deref(),
        Some("Prod Ops Layout"),
        "saved layout template indexed directly in command palette"
    );
    press_key(cx, "enter");
    assert_eq!(
        tabs(cx),
        vec![first, second],
        "ApplyLayoutTemplate must not wipe or orphan live tabs in the current window"
    );
    assert_eq!(
        cx.update(|_, app| app.windows().len()),
        windows_before + 1,
        "ApplyLayoutTemplate opens in a new window when tabs/sessions already exist"
    );

    // The keyboard's row alone shows its commands, in the place kept for them.
    go(cx, crate::app::keymap::OpenTabsOverview);
    assert!(cx.debug_bounds("tabs.list.footer").is_none());
    press_key(cx, "up");
    let hidden = bounds_of(cx, "tabs.list.actions.1.hidden");
    assert!(cx.debug_bounds("tabs.list.actions.0.shown").is_some());
    press_key(cx, "down");
    assert_eq!(bounds_of(cx, "tabs.list.actions.1.shown"), hidden);
    assert!(cx.debug_bounds("tabs.list.actions.0.hidden").is_some());
    press_key(cx, "f2");
    assert!(cx.debug_bounds("tabs.list.actions.1.shown").is_none());
    press_key(cx, "escape");
    // Delete edits a search, and closes the chosen tab without one.
    type_here(cx, "web");
    press_key(cx, "delete");
    assert_eq!(tabs(cx).len(), 2);
    click(cx, "tabs.list.clear");
    press_key(cx, "delete");
    assert_eq!(tabs(cx).len(), 1);
    press_key(cx, "escape");

    // A rule's delete shows for the row the keyboard is on and is pressed with Enter.
    go(cx, crate::app::actions::OpenPalette);
    type_here(cx, "custom keyword highlight");
    press_key(cx, "enter");
    for word in ["ERROR", "WARN"] {
        click(cx, "highlights.add");
        type_into(cx, "highlights.field.pattern", word);
        click(cx, "highlights.save");
    }
    cx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("highlights.actions.0.hidden").is_some());
    for _ in 0..12 {
        if cx.debug_bounds("highlights.actions.0.shown").is_some() {
            break;
        }
        press_key(cx, "tab");
    }
    assert!(cx.debug_bounds("highlights.actions.0.shown").is_some());
    assert!(cx.debug_bounds("highlights.actions.1.hidden").is_some());
    // The row, its switch, its delete.
    press_key(cx, "tab");
    assert!(cx.debug_bounds("highlights.actions.0.shown").is_some());
    press_key(cx, "tab");
    assert!(cx.debug_bounds("highlights.actions.0.shown").is_some());
    tap(cx, "enter");
    assert!(cx.debug_bounds("highlights.question").is_some());
}
