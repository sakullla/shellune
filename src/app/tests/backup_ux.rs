//! Backup decisions with a real isolated store and simulated system choosers.

use super::*;

#[gpui::test]
async fn export_scope_resets_hidden_passphrases_and_enter_follows_the_fields(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("backup-scope");
    seed(&dir.store(), Vec::new());
    let (view, cx) = settings_view(cx, &dir);
    cx.simulate_resize(design_window());
    click(cx, "settings.category.data");
    click(cx, "settings.backup.export");
    press_key(cx, "right");
    redraw(cx);
    assert!(cx.debug_bounds("backup.export.passphrase").is_some());
    press_key(cx, "tab");
    cx.simulate_input("first passphrase");
    tap(cx, "enter");
    assert!(!cx.did_prompt_for_new_path());
    cx.simulate_input("wrong passphrase");
    tap(cx, "enter");
    assert!(!cx.did_prompt_for_new_path());
    assert_eq!(
        cx.update(|_, app| view.read(app).export_passphrases_for_test(app)),
        Some(("first passphrase".to_owned(), "wrong passphrase".to_owned()))
    );
    click(cx, "backup.export.vault");
    redraw(cx);
    assert!(cx.debug_bounds("backup.export.passphrase").is_none());
    assert!(cx.debug_bounds("backup.export.vault.passphrase").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).export_passphrases_for_test(app)),
        Some((String::new(), String::new()))
    );
    click(cx, "backup.export.secrets");
    cx.simulate_input("second attempt");
    tap(cx, "enter");
    cx.simulate_input("second attempt");
    tap(cx, "enter");
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("export"));
    click(cx, "backup.export.data");
    assert!(cx.debug_bounds("backup.export.plain").is_some());
    tap(cx, "escape");
    assert_eq!(backup_stage(&view, cx), None);
}

#[gpui::test]
async fn cancelled_export_cannot_write_the_next_dialog_to_the_old_file(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-cancel-path");
    seed(&dir.store(), Vec::new());
    let (view, cx) = settings_view(cx, &dir);
    click(cx, "settings.category.data");
    click(cx, "settings.backup.export");
    click(cx, "backup.export.save");
    assert!(cx.did_prompt_for_new_path());
    click(cx, "backup.export.close");
    click(cx, "settings.backup.export");
    let path = dir.path().join("earlier-choice.json");
    let chosen = path.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert!(
        !path.exists(),
        "a cancelled chooser cannot start a new export"
    );
    assert_eq!(backup_stage(&view, cx), Some("export"));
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

#[gpui::test]
async fn enter_unlocks_the_backup_without_also_applying_it(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-unlock-keyboard");
    seed(&dir.store(), Vec::new());
    let path = dir.path().join("passwords.json");
    let host = password_host("work", "10.0.0.2");
    let id = host.id();
    write_backup(
        &path,
        vec![host],
        Some("test passphrase"),
        &[(id, "test password")],
    );
    let (view, cx) = settings_view(cx, &dir);
    read_backup(&view, cx, &path);
    cx.simulate_input("test passphrase");
    tap(cx, "enter");
    redraw(cx);
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    assert!(host_names(&view, cx).is_empty());
    tap(cx, "escape");
    assert_eq!(backup_stage(&view, cx), None);
}
