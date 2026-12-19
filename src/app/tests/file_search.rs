//! Reopening a file view and searching it share a channel, not request state.
use super::*;
use crate::app::files::{FileViews, search::Phase};
use shellune_core::{
    BrowseFailure, BrowseRequest, BrowseResponse, DirEntry,
    FileKind::{Directory, File, Symlink},
};

fn open_session() -> (FileViews, SessionId, FileAnswers, FileAnswers) {
    let mut files = FileViews::new();
    let id = SessionId::new();
    let remote = FileAnswers::accepting();
    let local = FileAnswers::accepting();
    files.attach(id, "host", "target", Box::new(remote.clone()));
    files.attach_local_for_test(id, Box::new(local.clone()));
    files.open(id);
    remote.reply(1, "/home", &[("logs", Directory)]);
    local.reply(1, "/tmp", &[("build", Directory)]);
    files.pump();
    (files, id, remote, local)
}

fn requested(channel: &FileAnswers, path: &str) -> u64 {
    match channel.requests().last().unwrap() {
        BrowseRequest::List {
            request,
            path: actual,
        } => {
            assert_eq!(actual, path);
            *request
        }
        other => panic!("expected list of {path}, got {other:?}"),
    }
}

fn reply_entries(channel: &FileAnswers, path: &str, entries: Vec<DirEntry>) {
    let request = requested(channel, path);
    channel
        .0
        .lock()
        .unwrap()
        .answers
        .push(BrowseResponse::Listed {
            request,
            path: path.to_owned(),
            entries,
        });
}

fn log_entry(name: &str, size: u64, modified: u64) -> DirEntry {
    DirEntry::new(name, File, Some(size))
        .unwrap()
        .with_modified(Some(modified))
}

#[test]
fn reopening_reads_each_manual_directory_without_replaying_late_requests_or_marks() {
    let (mut files, id, remote, local) = open_session();
    let server = FileSource::Remote;
    let disk = FileSource::Local;
    files.enter(id, "logs");
    files.enter_in(id, disk, "build");
    remote.reply(2, "/home/logs", &[("api", File)]);
    local.reply(2, "/tmp/build", &[("report", File)]);
    files.pump();
    files.set_filter(id, server, "api");
    files.set_filter(id, disk, "rep");
    files.toggle_mark(id, server, "api");
    files.select(id, server, Some("api".into()));
    files.show(id, disk);
    files.list_at(id, server, "/late");
    files.close(id);
    files.note_terminal_directory(id, "/shell", true);
    files.open(id);
    assert_eq!(files.shown(id), Some(disk));
    assert!(files.marked(id, server).is_empty());
    assert_eq!(files.selected(id, server), None);
    assert!(!files.follows(id));
    let read = requested(&remote, "/home/logs");
    assert!(read > 3);
    let disk_read = requested(&local, "/tmp/build");
    remote.reply(3, "/late", &[("misleading", File)]);
    remote.reply(1, "/home", &[]);
    files.pump();
    assert!(files.browser(id).unwrap().is_waiting());
    remote.reply(read, "/home/logs", &[("api2", File), ("other", File)]);
    local.reply(disk_read, "/tmp/build", &[("report2", File)]);
    files.pump();
    assert_eq!(files.filter_of(id, server), Some("api"));
    assert_eq!(files.filter_of(id, disk), Some("rep"));
    assert_eq!(files.rows(id, server)[0].name(), "api2");
    assert!(files.set_follow(id, true));
    files.close(id);
    files.note_terminal_directory(id, "/new", true);
    files.open(id);
    remote.reply(requested(&remote, "/new"), "/new", &[("other", File)]);
    files.pump();
    assert_eq!(files.filter_of(id, server), Some(""));
    assert_eq!(files.filter_of(id, disk), Some("rep"));
    assert_eq!(files.rows(id, server)[0].name(), "other");
    files.detach(id);
    let next = FileAnswers::accepting();
    files.attach(id, "new host", "new target", Box::new(next.clone()));
    files.open(id);
    assert_eq!(next.requests(), [BrowseRequest::Home { request: 1 }]);
    assert_eq!(files.filter_of(id, disk), Some(""));
    assert_eq!(files.shown(id), Some(server));
}

#[test]
fn a_reopened_listing_cannot_resume_the_previous_batch_or_accept_a_late_change() {
    let (mut files, id, remote, _) = open_session();
    files.refresh(id);
    remote.reply(
        requested(&remote, "/home"),
        "/home",
        &[("one", File), ("two", File)],
    );
    files.pump();
    files
        .delete_many(id, FileSource::Remote, &names(&["one", "two"]))
        .unwrap();
    let deletion = remote.requests().last().unwrap().request();
    assert_eq!(deleted_paths(&remote), names(&["/home/one"]));
    files.close(id);
    files.open(id);
    let read = requested(&remote, "/home");
    remote.changed(
        deletion,
        shellune_core::MutationOutcome::new(
            shellune_core::MutationAction::Delete {
                path: "/home/one".into(),
                kind: File,
            },
            vec![shellune_core::MutationStep::done("/home/one", Some(File))],
        ),
    );
    remote.reply(read, "/home", &[("two", File)]);
    files.pump();
    assert_eq!(deleted_paths(&remote), names(&["/home/one"]));
    assert!(files.browser(id).unwrap().last_outcome().is_none());
    assert_eq!(files.rows(id, FileSource::Remote)[0].name(), "two");
}

#[test]
fn reconnect_discards_pending_search_even_if_the_new_channel_reuses_numbers() {
    let (mut files, id, old, _) = open_session();
    files.prepare_search(id);
    files.start_search(id, "file");
    let old_read = requested(&old, "/home");
    files.detach(id);
    let fresh = FileAnswers::accepting();
    files.attach(id, "new", "target", Box::new(fresh.clone()));
    files.open(id);
    fresh.reply(1, "/", &[]);
    files.pump();
    assert!(files.search(id).is_none());
    files.prepare_search(id);
    files.start_search(id, "file");
    let new_read = requested(&fresh, "/");
    assert_eq!(new_read, old_read);
    old.reply(old_read, "/home", &[("old_file", File)]);
    fresh.reply(new_read, "/", &[("new_file", File)]);
    files.pump();
    let results = &files.search(id).unwrap().matches;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].relative, "new_file");
}

#[test]
fn missing_remembered_folder_can_go_up_and_filter_follows_only_its_directory() {
    let (mut files, id, remote, _) = open_session();
    files.enter(id, "logs");
    remote.reply(2, "/home/logs", &[("api", File)]);
    files.pump();
    files.set_filter(id, FileSource::Remote, "api");
    files.close(id);
    files.open(id);
    remote.fail(
        requested(&remote, "/home/logs"),
        BrowseFailure::NotFound {
            path: "/home/logs".into(),
        },
    );
    files.pump();
    assert!(files.browser(id).unwrap().state().failure().is_some());
    assert!(files.up(id));
    remote.reply(requested(&remote, "/home"), "/home", &[("file", File)]);
    files.pump();
    assert_eq!(files.filter_of(id, FileSource::Remote), Some(""));
    assert_eq!(files.rows(id, FileSource::Remote).len(), 1);
}

#[test]
fn search_distinguishes_duplicate_names_partial_results_links_and_missing_hits() {
    let (mut files, id, remote, _) = open_session();
    assert!(files.prepare_search(id));
    assert!(!files.start_search(id, "  "));
    assert_eq!(remote.requests().len(), 1);
    assert!(files.start_search(id, "api"));
    remote.reply(
        requested(&remote, "/home"),
        "/home",
        &[
            ("directory", Directory),
            ("denied", Directory),
            ("cycle", Symlink),
            ("API.txt", File),
        ],
    );
    files.pump();
    assert_eq!(files.search(id).unwrap().matches[0].relative, "API.txt");
    remote.reply(
        requested(&remote, "/home/directory"),
        "/home/directory",
        &[("API.txt", File)],
    );
    files.pump();
    remote.fail(
        requested(&remote, "/home/denied"),
        BrowseFailure::PermissionDenied {
            path: "/home/denied".into(),
        },
    );
    files.pump();
    let search = files.search(id).unwrap();
    assert_eq!(search.phase, Phase::Complete);
    assert_eq!(search.skipped, 1);
    assert_eq!(search.matches.len(), 2);
    assert_eq!(search.matches[1].relative, "directory/API.txt");
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
    assert!(files.follows(id));
    assert_eq!(remote.requests().len(), 4, "the symlink was not followed");
    assert!(remote.op_requests().is_empty());
    assert!(files.locate_hit(id, 1));
    assert!(!files.follows(id));
    remote.reply(
        requested(&remote, "/home/directory"),
        "/home/directory",
        &[("api.txt", File)],
    );
    files.pump();
    assert_eq!(
        files.take_reveals(),
        [(id, "/home/directory/API.txt".into(), false)]
    );
    assert_eq!(files.selected(id, FileSource::Remote), None);
}

#[test]
fn reveal_checks_size_and_modification_time_independently() {
    for (size, modified, expected) in [(512, 20, false), (1024, 21, false), (1024, 20, true)] {
        let (mut files, id, remote, _) = open_session();
        assert!(files.prepare_search(id));
        assert!(files.start_search(id, "api"));
        reply_entries(&remote, "/home", vec![log_entry("api.log", 1024, 20)]);
        files.pump();
        assert!(files.locate_hit(id, 0));
        reply_entries(&remote, "/home", vec![log_entry("api.log", size, modified)]);
        files.pump();
        assert_eq!(
            files.selected(id, FileSource::Remote),
            expected.then_some("api.log")
        );
        assert_eq!(
            files.take_reveals(),
            [(id, "/home/api.log".into(), expected)]
        );
    }
}

#[gpui::test]
async fn a_rotated_log_warns_without_selecting_its_replacement(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    click(cx, "files.search");
    type_into(cx, "files.search.input", "api.log");
    click(cx, "files.search.start");
    answers.reply(
        requested(&answers, "/home/deploy"),
        "/home/deploy",
        &[("logs", Directory)],
    );
    pump_files(cx, &view);
    let logs = "/home/deploy/logs";
    reply_entries(&answers, logs, vec![log_entry("api.log", 1024, 20)]);
    pump_files(cx, &view);
    click(cx, "files.search.hit.0");
    reply_entries(
        &answers,
        logs,
        vec![
            log_entry("api.log.1", 1024, 20),
            log_entry("api.log", 12, 21),
        ],
    );
    pump_files(cx, &view);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some(logs));
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_selected_for_test(id, FileSource::Remote)),
        None
    );
    let warning = crate::app::copy::file_search::for_locale(crate::app::copy::Locale::English).gone;
    assert_eq!(
        toasts_titled(&view, cx, warning),
        [Some(format!("{logs}/api.log"))]
    );
    assert!(answers.op_requests().is_empty());
}

#[test]
fn stopped_reads_cannot_append_to_new_search_or_replace_a_listing() {
    let (mut files, id, remote, _) = open_session();
    files.prepare_search(id);
    files.start_search(id, "foo");
    let first = requested(&remote, "/home");
    files.refresh(id);
    let listing = requested(&remote, "/home");
    assert_ne!(listing, first);
    remote.reply(first, "/home", &[("foo", File), ("other", Directory)]);
    remote.reply(listing, "/home", &[("fresh", File)]);
    files.pump();
    assert_eq!(files.rows(id, FileSource::Remote)[0].name(), "fresh");
    let late = requested(&remote, "/home/other");
    files.stop_search(id);
    assert_eq!(files.search(id).unwrap().phase, Phase::Stopped);
    assert_eq!(files.search(id).unwrap().matches.len(), 1);
    files.close_search(id);
    files.prepare_search(id);
    files.start_search(id, "bar");
    let current = requested(&remote, "/home");
    remote.reply(late, "/home/other", &[("bar", File)]);
    files.pump();
    assert!(files.search(id).unwrap().matches.is_empty());
    assert_eq!(files.search(id).unwrap().phase, Phase::Running);
    remote.reply(current, "/home", &[]);
    files.pump();
    assert_eq!(files.search(id).unwrap().phase, Phase::Complete);
    assert!(files.search(id).unwrap().matches.is_empty());
    files.close_search(id);
    files.prepare_search(id);
    files.start_search(id, "bar");
    remote.fail(
        requested(&remote, "/home"),
        BrowseFailure::ConnectionLost {
            reason: "offline".into(),
        },
    );
    files.pump();
    assert_eq!(files.search(id).unwrap().phase, Phase::Disconnected);
    files.close(id);
    assert!(files.search(id).is_none());
}

#[gpui::test]
async fn reopening_an_unreadable_root_offers_the_channel_home(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    click(cx, "files.crumb.0");
    answers.reply(requested(&answers, "/"), "/", &[("var", Directory)]);
    pump_files(cx, &view);
    click(cx, "files.close");
    click(cx, "session.files");
    answers.fail(
        requested(&answers, "/"),
        BrowseFailure::PermissionDenied { path: "/".into() },
    );
    pump_files(cx, &view);
    assert!(cx.debug_bounds("files.failure.reason").is_some());
    click(cx, "files.failure.home");
    let Some(BrowseRequest::Home { request }) = answers.requests().last().cloned() else {
        panic!("expected login directory")
    };
    answers.reply(request, "/home/deploy", &[("notes", File)]);
    pump_files(cx, &view);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
}

#[gpui::test]
async fn keyboard_search_keeps_the_filter_on_cancel_and_reveals_a_hidden_match(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    click(cx, "files.hidden");
    type_into(cx, "files.filter", "note");
    click(cx, "files.search");
    type_into(cx, "files.search.input", "unrelated");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // GPUI can keep a rendered selector from a previous frame. Verify actual
    // focus and reopen via the listing's shortcut to test that Escape exited.
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
    assert_eq!(
        column_rows(cx, &view, id, FileSource::Remote),
        names(&["notes.txt"])
    );
    assert_eq!(answers.requests().len(), 1);
    cx.simulate_keystrokes("ctrl-shift-f");
    cx.run_until_parked();
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Filter))
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    answers.reply(
        requested(&answers, "/home/deploy"),
        "/home/deploy",
        &[(".notes", File)],
    );
    pump_files(cx, &view);
    assert!(cx.debug_bounds("files.search.hit.0").is_some());
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(answers.requests().len(), 3);
    answers.reply(
        requested(&answers, "/home/deploy"),
        "/home/deploy",
        &[(".notes", File), ("other", File)],
    );
    pump_files(cx, &view);
    assert_eq!(
        column_rows(cx, &view, id, FileSource::Remote),
        names(&[".notes", "other"])
    );
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_selected_for_test(id, FileSource::Remote)),
        Some(".notes".into())
    );
}

#[gpui::test]
async fn remote_search_confirms_before_listing_then_reveals_the_exact_hit(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    type_into(cx, "files.filter", "api");
    assert_eq!(answers.requests().len(), 1);
    click(cx, "files.search");
    assert_eq!(answers.requests().len(), 1);
    assert_fits_inside(
        bounds_of(cx, "files.search.start"),
        design_window(),
        "search button",
    );
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    assert_fits_inside(
        bounds_of(cx, "files.search.start"),
        narrow_window(),
        "narrow search button",
    );
    click(cx, "files.search.start");
    answers.reply(
        requested(&answers, "/home/deploy"),
        "/home/deploy",
        &[("logs", Directory)],
    );
    pump_files(cx, &view);
    answers.reply(
        requested(&answers, "/home/deploy/logs"),
        "/home/deploy/logs",
        &[("api.log", File), ("more", Directory)],
    );
    pump_files(cx, &view);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
    let late = requested(&answers, "/home/deploy/logs/more");
    click(cx, "files.search.stop");
    answers.reply(late, "/home/deploy/logs/more", &[("api.log", File)]);
    pump_files(cx, &view);
    assert!(cx.debug_bounds("files.search.hit.1").is_none());
    assert_fits_inside(
        bounds_of(cx, "files.search.hit.0"),
        narrow_window(),
        "search result",
    );
    click(cx, "files.search.hit.0");
    answers.reply(
        requested(&answers, "/home/deploy/logs"),
        "/home/deploy/logs",
        &[("api.log", File)],
    );
    pump_files(cx, &view);
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_selected_for_test(id, FileSource::Remote)),
        Some("api.log".into())
    );
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_filter_of_for_test(id, FileSource::Remote)),
        Some(String::new())
    );
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
}

#[gpui::test]
async fn reopen_preserves_narrow_side_and_following_clears_the_visible_filter(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (remote, local) = open_both_sources(cx, &view, id, "/tmp", &[("local.txt", File)]);
    type_into(cx, "files.filter", "note");
    cx.simulate_resize(narrow_window());
    cx.run_until_parked();
    click(cx, "files.show.local");
    click(cx, "files.close");
    feed_session(cx, &view, id, &directory_report("/tmp/new"));
    click(cx, "session.files");
    remote.reply(
        requested(&remote, "/tmp/new"),
        "/tmp/new",
        &[("fresh", File)],
    );
    local.reply(requested(&local, "/tmp"), "/tmp", &[("local.txt", File)]);
    pump_files(cx, &view);
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Local, FilesStop::Body))
    );
    click(cx, "files.show.remote");
    assert_eq!(
        column_rows(cx, &view, id, FileSource::Remote),
        names(&["fresh"])
    );
    type_into(cx, "files.filter", "f");
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .files_filter_of_for_test(id, FileSource::Remote)),
        Some("f".into())
    );
}
