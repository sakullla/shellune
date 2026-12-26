//! Startup recovery uses the same stores and focus path as an ordinary launch.
use super::*;
use crate::app::view::{BRAND_ENTRANCE, StartupStage};

fn stopped_launch<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    let mut workspace = Workspace::new();
    workspace.set_locale(Locale::English);
    workspace.select(Destination::Hosts);
    let (view, cx) = launching_view(cx, workspace, dir.store());
    cx.update(|window, app| window.focus(view.read(app).root_focus()));
    cx.run_until_parked();
    cx.executor().advance_clock(BRAND_ENTRANCE);
    cx.run_until_parked();
    assert!(starting(&view, cx));
    let footer = bounds_of(cx, "startup.failure.actions");
    assert_inside_bounds(
        bounds_of(cx, "startup.failure.reason"),
        bounds_of(cx, "startup.body"),
        "a short file error is fully readable without scrolling",
    );
    assert!(cx.debug_bounds("startup.failure.scroll_hint").is_none());
    let mut right = footer.left();
    for id in ["startup.open_folder", "startup.continue", "startup.retry"] {
        let rect = bounds_of(cx, id);
        assert!(
            wholly_inside(rect, footer),
            "{id} must be inside the footer"
        );
        assert!(rect.left() >= right, "{id} must not overlap its neighbour");
        right = rect.right();
    }
    (view, cx)
}

#[gpui::test]
async fn retry_reloads_only_the_broken_stage_and_runs_later_stages_once(cx: &mut TestAppContext) {
    let dir = TempDir::new("startup-retry");
    std::fs::write(dir.file(), "invalid").unwrap();
    let (view, cx) = stopped_launch(cx, &dir);
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Hosts));

    // The default Enter must never accept partial data.
    tap(cx, "enter");
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Hosts));
    assert_eq!(startup_stages(&view, cx).len(), 2);
    assert_eq!(std::fs::read_to_string(dir.file()).unwrap(), "invalid");

    // The folder can be opened from the keyboard without dismissing recovery.
    tap(cx, "tab");
    tap(cx, "space");
    assert!(
        cx.opened_url()
            .is_some_and(|url| url.starts_with("file:///"))
    );
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Hosts));

    // The first successful read is retained when a different stage then fails.
    seed(
        &dir.store(),
        vec![stored_host("web", "192.0.2.11", 22, "deploy", None)],
    );
    let layout = dir.path().join("workspace.json");
    std::fs::write(&layout, "invalid").unwrap();
    click(cx, "startup.retry");
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Workspace));
    assert!(startup_failure(&view, cx).contains("workspace.json"));
    std::fs::remove_file(layout).unwrap();
    std::fs::write(dir.file(), "changed outside the app").unwrap();
    tap(cx, "enter");
    assert!(!starting(&view, cx));
    assert_eq!(
        startup_stages(&view, cx),
        StartupStage::ALL.map(|stage| (stage, false))
    );
    assert_eq!(
        cx.update(|_, app| view.read(app).workspace().item_count(Destination::Hosts)),
        1
    );
}

#[gpui::test]
async fn retry_reapplies_repaired_preferences_before_reading_hosts(cx: &mut TestAppContext) {
    let dir = TempDir::new("startup-repaired-settings");
    let preferences = shellune_storage::PreferencesStore::at(dir.path());
    std::fs::write(preferences.path(), "invalid").unwrap();
    std::fs::write(dir.file(), "invalid").unwrap();
    let (view, cx) = stopped_launch(cx, &dir);
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Settings));
    preferences
        .save(&shellune_storage::Preferences {
            language: Some("zh".into()),
            ..Default::default()
        })
        .unwrap();
    tap(cx, "enter");
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Hosts));
    assert_eq!(
        cx.update(|_, app| view.read(app).workspace().locale()),
        Locale::Chinese
    );
    assert!(startup_failure(&view, cx).contains("格式无效"));
    tap(cx, "shift-tab");
    tap(cx, "space");
    assert!(!starting(&view, cx));
    assert_eq!(startup_stages(&view, cx)[1], (StartupStage::Hosts, true));
}
