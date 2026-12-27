//! The decisions of a backup import.

use super::*;

/// Sets the window's motion preference to `motion`, by the same step the settings use.
fn motion_to(view: &Entity<ShelluneView>, cx: &mut VisualTestContext, motion: Motion) {
    while cx.update(|_window, app| view.read(app).workspace().motion()) != motion {
        cx.update(|_window, app| view.update(app, |view, cx| view.cycle_motion(cx)));
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn backup_decisions_stay_visible_and_a_double_click_cannot_replace(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-many-missing-keys");
    seed(
        &dir.store(),
        vec![stored_host("keep", "10.0.0.1", 22, "dev", None)],
    );
    let file = dir.path().join("replace.json");
    let hosts = (1..=80)
        .map(|index| {
            let mut host = stored_host(
                &format!("worker-{index}"),
                &format!("10.1.0.{index}"),
                22,
                "dev",
                None,
            );
            host.set_auth(Some(shellune_core::AuthMethodKind::KeyFile));
            host.set_identity_file(Some(&format!("/missing/keys/private-worker-{index}")));
            host
        })
        .collect();
    write_backup(&file, hosts, None, &[]);
    let (view, cx) = settings_view(cx, &dir);
    cx.simulate_resize(size(px(1120.), px(720.)));
    motion_to(&view, cx, Motion::Reduced);
    read_backup(&view, cx, &file);
    redraw(cx);
    let decisions = bounds_of(cx, "backup.import.decisions");
    let initial = bounds_of(cx, "backup.import.source");
    press_key(cx, "end");
    redraw(cx);
    assert!(bounds_of(cx, "backup.import.source").top() < initial.top());
    assert_eq!(bounds_of(cx, "backup.import.decisions"), decisions);
    press_key(cx, "right");
    redraw(cx);
    let (changes, ..) = cx
        .update(|_, app| view.read(app).backup_preview_for_test())
        .unwrap();
    assert_eq!((changes.added, changes.removed), (80, 1));
    assert_eq!(bounds_of(cx, "backup.import.source").top(), initial.top());
    press_key(cx, "tab");
    press_key(cx, "tab");
    tap(cx, "enter");
    redraw(cx);
    let footer = bounds_of(cx, "backup.import.decisions");
    assert!(footer.bottom() <= px(720.));
    for selector in [
        "backup.mode",
        "backup.mode.0",
        "backup.mode.1",
        "backup.import.confirm",
        "backup.import.apply",
        "backup.import.cancel",
    ] {
        let rect = bounds_of(cx, selector);
        assert!(
            rect.top() >= footer.top() && rect.bottom() <= footer.bottom(),
            "{selector}"
        );
    }
    let position = bounds_of(cx, "backup.import.apply").center();
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    assert_eq!(host_names(&view, cx), vec!["keep"]);
    click(cx, "backup.mode.0");
    click(cx, "backup.mode.1");
    click(cx, "backup.import.apply");
    tap(cx, "enter");
    assert_eq!(backup_stage(&view, cx), None, "cancel is the safe default");
    assert_eq!(host_names(&view, cx), vec!["keep"]);
}
