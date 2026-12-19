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

#[test]
fn bookmarks_only_commit_a_successful_current_request() {
    let (mut files, id, remote, local) = open_session();
    let side = FileSource::Remote;
    files.select(id, side, Some("logs".into()));
    files.mark_all(id, side, true);
    assert!(files.follows(id));
    assert!(files.open_bookmark(id, side, "/gone".into()));
    assert!(!files.follows(id));
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
    remote.fail(
        requested(&remote, "/gone"),
        BrowseFailure::PermissionDenied {
            path: "/gone".into(),
        },
    );
    files.pump();
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
    assert_eq!(files.selected(id, side), Some("logs"));
    assert_eq!(files.marked(id, side), ["logs"]);
    assert!(matches!(
        files.take_bookmark_errors().as_slice(),
        [(FileSource::Remote, BrowseFailure::PermissionDenied { .. })]
    ));
    assert!(files.open_bookmark(id, side, "/old".into()));
    let late = requested(&remote, "/old");
    assert!(files.list_at(id, side, "/new"));
    let active = requested(&remote, "/new");
    remote.reply(active, "/new", &[("logs", Directory)]);
    remote.reply(late, "/old", &[]);
    files.pump();
    assert_eq!(files.browser(id).unwrap().current_directory(), Some("/new"));
    assert!(files.open_bookmark(id, FileSource::Local, "/项目 甲".into()));
    assert!(files.open_bookmark(id, side, "/var".into()));
    remote.reply(requested(&remote, "/var"), "/var", &[("logs", Directory)]);
    local.reply(requested(&local, "/项目 甲"), "/项目 甲", &[]);
    files.pump();
    assert_eq!(files.browser(id).unwrap().current_directory(), Some("/var"));
    assert_eq!(
        files
            .browser_in(id, FileSource::Local)
            .unwrap()
            .current_directory(),
        Some("/项目 甲")
    );
    assert_eq!(files.selected(id, side), None);
    assert!(files.marked(id, side).is_empty());
    assert!(files.open_bookmark(id, side, "/lost".into()));
    remote.fail(
        requested(&remote, "/lost"),
        BrowseFailure::ConnectionLost {
            reason: "offline".into(),
        },
    );
    files.pump();
    assert_eq!(files.browser(id).unwrap().current_directory(), Some("/var"));
    assert!(matches!(
        files.take_bookmark_errors().as_slice(),
        [(FileSource::Remote, BrowseFailure::ConnectionLost { .. })]
    ));
}

#[test]
fn temporary_bookmarks_live_only_as_long_as_the_connection() {
    use shellune_storage::templates::bookmarks::Bookmark;
    let (mut files, id, remote, _) = open_session();
    assert!(files.bookmark_host(id).is_none());
    files.temporary_bookmarks(id).unwrap().push(Bookmark {
        name: "Logs".into(),
        path: "/var/log".into(),
    });
    files.open_bookmark(id, FileSource::Remote, "/var/log".into());
    let pending = requested(&remote, "/var/log");
    files.close(id);
    files.open(id);
    remote.reply(requested(&remote, "/home"), "/home", &[]);
    remote.reply(pending, "/var/log", &[]);
    files.pump();
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
    assert_eq!(files.temporary_bookmarks(id).unwrap().len(), 1);
    files.detach(id);
    files.attach(id, "host", "target", Box::new(FileAnswers::accepting()));
    assert!(files.temporary_bookmarks(id).unwrap().is_empty());
}

#[gpui::test]
async fn bookmarks_manage_and_navigate_only_on_explicit_open(cx: &mut TestAppContext) {
    use shellune_storage::templates::bookmarks::{Bookmark, Location};
    let dir = TempDir::new("bookmarks-gpui");
    let host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    let location = Location::ssh(&host);
    seed(&dir.store(), vec![host]);
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    let id = live_remote(cx, &view);
    let (remote, local) = open_both_sources(cx, &view, id, "/本机 目录", &[]);
    click(cx, "files.local.bookmarks");
    click(cx, "bookmarks.add");
    click(cx, "bookmarks.save");
    click(cx, "bookmarks.close");
    assert_eq!(
        Bookmark::load(&dir.path(), &Location::Local).unwrap()[0].path,
        "/本机 目录"
    );
    assert_eq!(local.requests().len(), 1);
    click(cx, "files.bookmarks");
    press_key(cx, "enter");
    clear_field(cx, "bookmarks.name", 6);
    press_key(cx, "enter");
    assert!(cx.debug_bounds("bookmarks.problem").is_some());
    type_here(cx, "日志");
    press_key(cx, "enter");
    assert_eq!(
        Bookmark::load(&dir.path(), &location).unwrap()[0].name,
        "日志"
    );
    click(cx, "bookmarks.rename");
    clear_field(cx, "bookmarks.name", 2);
    type_here(cx, "Logs");
    click(cx, "bookmarks.save");
    assert_eq!(
        Bookmark::load(&dir.path(), &location).unwrap()[0].name,
        "Logs"
    );
    press_key(cx, "escape");
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
    assert_eq!(remote.requests().len(), 1);
    click(cx, "files.up");
    remote.reply(requested(&remote, "/home"), "/home", &[]);
    pump_files(cx, &view);
    press_key(cx, "ctrl-b");
    press_key(cx, "enter");
    let request = requested(&remote, "/home/deploy");
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home"));
    remote.reply(request, "/home/deploy", &[("docs", Directory)]);
    pump_files(cx, &view);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
    click(cx, "files.bookmarks");
    click(cx, "bookmarks.remove");
    assert!(Bookmark::load(&dir.path(), &location).unwrap().is_empty());
    assert_eq!(remote.requests().len(), 3);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
}

#[gpui::test]
async fn bookmarks_check_the_saved_endpoint_before_opening_and_fit_small_windows(
    cx: &mut TestAppContext,
) {
    use shellune_storage::templates::bookmarks::{Bookmark, Location};
    let dir = TempDir::new("bookmarks-change");
    let mut host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    let location = Location::ssh(&host);
    let mut book = seed(&dir.store(), vec![host.clone()]);
    let entry = Bookmark {
        name: "日志目录".repeat(24),
        path: format!("/var/{}", "项目目录/".repeat(24)) + "logs",
    };
    Bookmark::update(&dir.path(), &location, None, Some(entry.clone())).unwrap();
    let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
    let id = live_remote(cx, &view);
    let remote = open_files(cx, &view, id);
    click(cx, "files.bookmarks");
    let size = narrow_window();
    cx.simulate_resize(size);
    for (locale, choice) in [
        (Locale::English, theme::ThemeChoice::Light),
        (Locale::Chinese, theme::ThemeChoice::Dark),
    ] {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
                view.set_zoom_for_test(Zoom::Comfortable, cx);
                view.set_theme_choice_for_test(choice, cx);
            })
        });
        redraw(cx);
        for selector in [
            "bookmarks.close",
            "bookmarks.add",
            "bookmarks.open",
            "bookmarks.remove",
            "bookmarks.rename",
        ] {
            assert_fits_inside(bounds_of(cx, selector), size, selector);
        }
        press_key(cx, "tab");
        press_key(cx, "tab");
        press_key(cx, "enter");
        redraw(cx);
        for selector in ["bookmarks.name", "bookmarks.save", "bookmarks.cancel"] {
            assert_fits_inside(bounds_of(cx, selector), size, selector);
        }
        press_key(cx, "escape");
    }
    host.set_user("different").unwrap();
    book.update_connection(
        shellune_core::ConnectionRecord::Ssh(host.clone()),
        host.id(),
    )
    .unwrap();
    cx.update(|_, app| view.update(app, |view, cx| view.adopt_hosts_for_test(book, cx)));
    cx.run_until_parked();
    press_key(cx, "enter");
    assert_eq!(remote.requests().len(), 1);
    assert_eq!(Bookmark::load(&dir.path(), &location).unwrap(), vec![entry]);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
}

#[test]
fn resuming_follow_supersedes_a_bookmark_even_if_no_new_listing_is_needed() {
    let (mut files, id, remote, _) = open_session();
    files.note_terminal_directory(id, "/home", true);
    assert!(files.open_bookmark(id, FileSource::Remote, "/other".into()));
    let old = requested(&remote, "/other");
    assert!(!files.set_follow(id, true));
    remote.reply(old, "/other", &[]);
    files.pump();
    assert!(files.follows(id));
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
}

fn fixture_bookmark(cx: &mut VisualTestContext, view: &Entity<ShelluneView>, dir: &TempDir) {
    use shellune_storage::templates::bookmarks::{Bookmark, Location};
    let location = cx.update(|_, app| Location::ssh(&view.read(app).book_for_test().hosts()[0]));
    Bookmark::update(
        &dir.path(),
        &location,
        None,
        Some(Bookmark {
            name: "Other".into(),
            path: "/other".into(),
        }),
    )
    .unwrap();
    click(cx, "files.bookmarks");
    click(cx, "bookmarks.open");
}

#[gpui::test]
async fn an_entry_question_cancels_a_late_bookmark_with_a_same_named_folder(
    cx: &mut TestAppContext,
) {
    for deleting in [true, false] {
        let dir = TempDir::new("bookmarks-confirm");
        seed(
            &dir.store(),
            vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
        );
        let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
        let id = live_remote(cx, &view);
        let remote = open_files(cx, &view, id);
        fixture_bookmark(cx, &view, &dir);
        let old = requested(&remote, "/other");
        if deleting {
            click(cx, "files.delete.1");
        } else {
            click(cx, "files.rename.1");
            clear_field(cx, "files.question.input", "notes.txt".len());
            type_into(cx, "files.question.input", "new.txt");
        }
        remote.reply(old, "/other", &[("notes.txt", Directory)]);
        pump_files(cx, &view);
        assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
        click(cx, "files.question.confirm");
        match remote.requests().last().unwrap() {
            BrowseRequest::Delete {
                path, kind: File, ..
            } if deleting => assert_eq!(path, "/home/deploy/notes.txt"),
            BrowseRequest::Rename { from, to, .. } if !deleting => {
                assert_eq!(from, "/home/deploy/notes.txt");
                assert_eq!(to, "/home/deploy/new.txt");
            }
            request => panic!("unexpected operation {request:?}"),
        }
    }
}

#[gpui::test]
async fn an_upload_finishing_during_bookmark_navigation_refreshes_the_resulting_folder(
    cx: &mut TestAppContext,
) {
    for succeeds in [true, false] {
        let dir = TempDir::new("bookmarks-transfer");
        seed(
            &dir.store(),
            vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
        );
        let (view, cx) = hosts_view_at(cx, dir.store(), design_window());
        let id = live_remote(cx, &view);
        let (remote, transfers) = open_transfers(cx, &view, id);
        click(cx, "files.upload");
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.files_question_set_text_for_test("C:/work/report.txt");
                view.submit_files_change_for_test(cx);
            })
        });
        cx.run_until_parked();
        fixture_bookmark(cx, &view, &dir);
        let bookmark = requested(&remote, "/other");
        let transfer = transfers.starts()[0].transfer;
        transfers.push(shellune_core::TransferEvent::started(transfer));
        transfers.push(shellune_core::TransferEvent {
            transfer,
            update: shellune_core::TransferUpdate::Completed { bytes: 128 },
        });
        pump_files(cx, &view);
        assert_eq!(requested(&remote, "/other"), bookmark);
        let failure = BrowseFailure::PermissionDenied {
            path: "/other".into(),
        };
        let expected = if succeeds {
            remote.reply(bookmark, "/other", &[]);
            "/other"
        } else {
            remote.fail(bookmark, failure.clone());
            "/home/deploy"
        };
        pump_files(cx, &view);
        if !succeeds {
            assert_eq!(toasts_titled(&view, cx, &failure.to_string()), [None]);
        }
        assert_eq!(remote_path(cx, &view, id).as_deref(), Some(expected));
        let refresh = requested(&remote, expected);
        assert_ne!(refresh, bookmark);
        remote.reply(refresh, expected, &[("fresh", File)]);
        pump_files(cx, &view);
        assert_eq!(listed_names(cx, &view, id), names(&["fresh"]));
    }
}

#[test]
fn cancelling_a_bookmark_for_a_menu_preserves_the_upload_refresh() {
    let (mut files, id, remote, _) = open_session();
    let source = FileSource::Remote;
    assert!(files.open_bookmark(id, source, "/other".into()));
    let late = requested(&remote, "/other");
    files.refresh_after_write(id, source);
    files.cancel_bookmark(id, source);
    let menu_open = |session, side| session == id && side == source;
    files.pump_preserving(menu_open);
    assert_eq!(requested(&remote, "/other"), late);
    files.pump();
    let refresh = requested(&remote, "/home");
    assert_ne!(refresh, late);
    // The pending refresh itself may also be interrupted by a new menu.
    files.cancel_bookmark(id, source);
    remote.reply(refresh, "/home", &[("stale", File)]);
    files.pump_preserving(menu_open);
    assert_eq!(requested(&remote, "/home"), refresh);
    files.pump();
    let resumed = requested(&remote, "/home");
    assert_ne!(resumed, refresh);
    remote.reply(resumed, "/home", &[("uploaded.txt", File)]);
    remote.reply(late, "/other", &[]);
    files.pump();
    assert_eq!(
        files.browser(id).unwrap().current_directory(),
        Some("/home")
    );
    assert!(files.browser(id).unwrap().entry("uploaded.txt").is_some());
    assert_eq!(requested(&remote, "/home"), resumed);
}
