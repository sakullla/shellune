//! Installing an update, and a start that fails half way.

use super::*;

/// The release the update tests offer: far above any real version.
const NEXT_VERSION: &str = "99.0.0";

/// A release server, a signing key and a folder holding the running "executable".
struct UpdateFixture {
    server: shellune_update::testing::HttpServer,
    key: shellune_update::testing::TestKey,
    folder: shellune_update::testing::TempFolder,
    exe: PathBuf,
}

impl UpdateFixture {
    fn new(label: &str) -> Self {
        let folder = shellune_update::testing::TempFolder::new(label);
        let exe = folder.path().join("shellune.exe");
        std::fs::write(&exe, b"old shellune").expect("the running executable is written");
        Self {
            server: shellune_update::testing::HttpServer::start(),
            key: shellune_update::testing::TestKey::generate(),
            folder,
            exe,
        }
    }

    fn portable(&self) -> shellune_update::InstallRoute {
        shellune_update::InstallRoute::WindowsPortable {
            executable: self.exe.clone(),
        }
    }

    fn downloads(&self) -> PathBuf {
        self.folder.path().join("downloads")
    }

    fn updater(&self, route: shellune_update::InstallRoute) -> shellune_update::Updater {
        shellune_update::Updater::new(shellune_update::testing::config(
            self.server.url("latest.json"),
            self.key.public_key(),
            shellune_update::CURRENT_VERSION,
            route,
            &self.downloads(),
        ))
        .expect("the test key is usable")
    }

    /// The portable archive of the next version.
    fn package() -> Vec<u8> {
        shellune_update::testing::portable_zip("Shellune", b"new shellune")
    }

    /// Publishes `body` under `name` for `key`, with `signature` (`None`: signed right).
    fn publish(
        &self,
        key: shellune_update::PlatformKey,
        name: &str,
        body: &[u8],
        signature: Option<String>,
    ) {
        self.server.serve(name, body.to_vec());
        let signature = signature.unwrap_or_else(|| self.key.sign(body, NEXT_VERSION));
        self.server.serve(
            "latest.json",
            shellune_update::testing::manifest_json(
                NEXT_VERSION,
                Some("## Changes\n\n- **Faster** tabs\n- Signed updates\n\n```sh\nshellune --version\n```"),
                &[(key, self.server.url(name), signature)],
            ),
        );
    }

    fn publish_portable(&self, signature: Option<String>) {
        self.publish(
            shellune_update::PlatformKey::WindowsX86_64Portable,
            "Shellune-portable.zip",
            &Self::package(),
            signature,
        );
    }

    fn exe_bytes(&self) -> Vec<u8> {
        std::fs::read(&self.exe).expect("the executable reads")
    }

    fn downloaded_files(&self) -> usize {
        std::fs::read_dir(self.downloads()).map_or(0, |entries| entries.count())
    }
}

/// The stage's name, how many checks ended, and whether the window asked to exit.
fn update_state(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
) -> (&'static str, usize, bool) {
    cx.update(|_window, app| view.read(app).update_progress_for_test())
}

fn update_error(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_window, app| view.read(app).update_error_for_test())
}

/// Opens the update card in the settings.
fn open_update_card(cx: &mut VisualTestContext) {
    click(cx, "settings.category.about");
    assert!(cx.debug_bounds("settings.card.update").is_some());
}

/// Checks by hand, from the card.
fn check_now(cx: &mut VisualTestContext) {
    open_update_card(cx);
    click(cx, "settings.update.check");
}

/// A window built the way a launch builds it, over `store`, at the design size.
fn launching_view(
    cx: &mut TestAppContext,
    workspace: Workspace,
    store: HostStore,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let (view, cx) = cx
        .add_window_view(move |_window, cx| ShelluneView::launching_for_test(cx, workspace, store));
    cx.simulate_resize(design_window());
    (view, cx)
}

fn starting(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).starting())
}

/// The stages that reported so far, with whether each failed.
fn startup_stages(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
) -> Vec<(crate::app::view::StartupStage, bool)> {
    cx.update(|_window, app| {
        view.read(app)
            .startup_reports()
            .into_iter()
            .map(|report| (report.stage, report.failure.is_some()))
            .collect()
    })
}

fn startup_target(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> f32 {
    cx.update(|_window, app| view.read(app).startup_target())
}

fn startup_stop(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
) -> Option<crate::app::view::StartupStage> {
    cx.update(|_window, app| view.read(app).startup_stop())
}

/// The reason the stage that failed gave.
fn startup_failure(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> String {
    cx.update(|_window, app| {
        view.read(app)
            .startup_reports()
            .into_iter()
            .find_map(|report| report.failure)
            .unwrap_or_default()
    })
}

#[gpui::test]
async fn a_file_that_fails_its_signature_check_is_refused_and_nothing_changes(
    cx: &mut TestAppContext,
) {
    let fixture = UpdateFixture::new("tampered");
    let other = shellune_update::testing::TestKey::generate();
    fixture.publish_portable(Some(other.sign(&UpdateFixture::package(), NEXT_VERSION)));
    let dir = TempDir::new("update-tampered");
    let backend = Arc::new(TestUpdates::new(fixture.updater(fixture.portable())));
    let (view, cx) = update_window(cx, &dir, backend, Destination::Settings);

    check_now(cx);
    click(cx, "settings.update.download");
    assert_eq!(update_state(&view, cx).0, "failed");
    let error = update_error(&view, cx).expect("the failure is said");
    assert!(
        error.starts_with(copy::ENGLISH_UPDATE.error_signature_invalid),
        "{error}"
    );
    assert!(cx.debug_bounds("settings.update.error").is_some());
    assert!(
        cx.debug_bounds("settings.update.unchanged").is_some(),
        "the card says this copy was not changed"
    );
    assert_eq!(
        fixture.exe_bytes(),
        b"old shellune",
        "the version is unchanged"
    );
    assert_eq!(
        fixture.downloaded_files(),
        0,
        "the refused file was deleted"
    );
    assert!(
        cx.debug_bounds("topbar.update").is_some(),
        "the release is still known"
    );

    // Trying again downloads the same file again, and refuses it again.
    click(cx, "settings.update.retry");
    assert_eq!(update_error(&view, cx), Some(error.clone()));
    assert_eq!(fixture.downloaded_files(), 0);

    // Republished signed with the right key, but for another version: a new check
    // reads it, and the download is refused and said otherwise.
    fixture.publish_portable(Some(fixture.key.sign(&UpdateFixture::package(), "98.0.0")));
    click(cx, "settings.update.check");
    assert_eq!(update_state(&view, cx).0, "available");
    click(cx, "settings.update.download");
    let mismatch = update_error(&view, cx).expect("the failure is said");
    assert_ne!(mismatch, error);
    assert!(mismatch.contains("98.0.0"), "{mismatch}");
    assert_eq!(fixture.exe_bytes(), b"old shellune");
}

#[gpui::test]
async fn a_stage_that_fails_stops_the_start_and_continue_opens_the_page_with_what_was_read(
    cx: &mut TestAppContext,
) {
    use crate::app::view::{BRAND_ENTRANCE, PAGE_ENTRANCE, StartupStage};
    let dir = TempDir::new("startup-unreadable");
    let root = dir.path().join("data");
    std::fs::write(&root, "not a directory").expect("the sentinel file is written");
    let mut workspace = Workspace::new();
    workspace.select(Destination::Hosts);
    let (view, cx) = launching_view(cx, workspace, HostStore::at(&root));
    cx.run_until_parked();
    cx.executor().advance_clock(BRAND_ENTRANCE);
    cx.run_until_parked();

    // The host book cannot be read: the start stops on stage 2 and says why, and the
    // stages after it wait.
    assert!(starting(&view, cx), "a failed stage holds the start");
    assert_eq!(startup_stop(&view, cx), Some(StartupStage::Hosts));
    assert_eq!(
        startup_stages(&view, cx),
        vec![(StartupStage::Settings, false), (StartupStage::Hosts, true)],
        "stage 3 does not run past the stop"
    );
    assert!(
        (startup_target(&view, cx) - 0.25).abs() < f32::EPSILON,
        "the bar stays where the failed stage began"
    );
    let reason = startup_failure(&view, cx);
    assert!(
        reason.contains("hosts.json"),
        "the reason names the file it could not read: {reason}"
    );
    for selector in [
        "startup.failure",
        "startup.failure.title",
        "startup.failure.reason",
        "startup.failure.hint",
        "startup.continue",
        "startup.open_folder",
    ] {
        let bounds = bounds_of(cx, selector);
        assert_fits_inside(bounds, design_window(), selector);
    }
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    assert!(
        starting(&view, cx),
        "the stop waits for the user, however long"
    );

    // Continue: the remaining stages run - their failures no longer stop it - and the
    // page opens with the failure card it always showed.
    let next = bounds_of(cx, "startup.continue").center();
    cx.simulate_click(next, Modifiers::default());
    cx.run_until_parked();
    assert!(!starting(&view, cx), "Continue opens the page");
    assert_eq!(startup_stop(&view, cx), None);
    assert_eq!(
        startup_stages(&view, cx),
        vec![
            (StartupStage::Settings, false),
            (StartupStage::Hosts, true),
            (StartupStage::Workspace, true),
            (StartupStage::Interface, false),
        ],
        "the stages after the stop ran, and the next failure did not stop it again"
    );
    cx.executor().advance_clock(PAGE_ENTRANCE);
    cx.run_until_parked();
    cx.update(|_window, app| {
        let workspace = view.read(app).workspace();
        assert_eq!(workspace.state(Destination::Hosts), SectionState::Failed);
        assert_eq!(workspace.item_count(Destination::Hosts), 0);
        let reason = workspace
            .failure(Destination::Hosts)
            .map(Failure::reason)
            .unwrap_or_default()
            .to_owned();
        assert!(
            reason.contains("hosts.json"),
            "the page names the file it could not read: {reason}"
        );
    });
    assert!(
        cx.debug_bounds("state.card").is_some(),
        "the failure card is where the hosts would be"
    );
}
