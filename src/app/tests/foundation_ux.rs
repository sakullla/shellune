//! Layout templates beside a startup layout that cannot be read.

use super::*;

fn check_protected_workspace(cx: &mut TestAppContext, name: &str, original: &[u8]) {
    use shellune_core::{PaneNode, PaneTarget, SplitAxis, WorkspaceSnapshot, WorkspaceTab};
    use shellune_storage::templates::{LayoutTemplate, Templates};

    let dir = TempDir::new("template-protected-workspace");
    let path = dir.path().join(WORKSPACE_FILE_NAME);
    std::fs::write(&path, original).unwrap();
    let tab = WorkspaceTab::new(
        "Local",
        PaneNode::leaf(PaneTarget::local(None), Default::default()),
    )
    .unwrap();
    let template = LayoutTemplate {
        name: "Saved".into(),
        layout: WorkspaceSnapshot::new(vec![tab], Default::default()).unwrap(),
    };
    Templates::update(&dir.path(), None, Some(template)).unwrap();
    let handle = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            HostStore::at(dir.path()),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut main = VisualTestContext::from_window(handle.into(), cx);
    main.simulate_resize(design_window());
    main.run_until_parked();
    let source = handle.root(&mut main).unwrap();
    main.update(|_, app| assert!(source.read(app).layout_error_for_test().is_some()));
    click(&mut main, "hosts.more");
    click(&mut main, "hosts.more.templates");
    let manager = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id() != handle.window_id())
        .unwrap();
    let mut library = VisualTestContext::from_window(manager, cx);
    library.simulate_resize(size(px(720.), px(480.)));
    library.run_until_parked();
    click(&mut library, "templates.preview.0");
    click(&mut library, "templates.open");
    let other = main.update(|_, app| {
        crate::app::AppHub::sibling_windows(Some(handle.window_id()), &dir.path(), app)[0].2
    });
    let mut target = VisualTestContext::from_window(other.into(), cx);
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: opening the template"
    );
    let view = other.root(&mut target).unwrap();
    target.update(|window, app| {
        view.update(app, |view, cx| {
            assert_eq!(view.pending_pane_count_for_test(), 1);
            view.split_pending_for_test(SplitAxis::LeftRight, PaneTarget::local(None), window, cx)
                .unwrap();
            assert_eq!(view.pending_pane_count_for_test(), 2);
            assert!(view.open_sessions().is_empty());
        });
    });
    target.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: editing the layout"
    );
    cx.update(crate::app::AppHub::begin_app_quit);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: freezing the windows"
    );
    close_test_windows(cx);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "{name}: closing the windows"
    );
}

/// A startup layout this build cannot read is never written over, whatever is done with
/// a template meanwhile.
#[gpui::test]
fn layout_templates_never_write_over_an_unreadable_startup_workspace(cx: &mut TestAppContext) {
    for (name, original) in [
        ("damaged", &b"{broken\n"[..]),
        (
            "newer",
            &br#"{"version":999,"windows":[{"future":true}]}"#[..],
        ),
    ] {
        check_protected_workspace(cx, name, original);
    }
}
