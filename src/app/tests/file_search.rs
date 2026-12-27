//! Reopening a file view and searching it share a channel, not request state.
use super::*;
use crate::app::files::{DeleteTarget, FileViews, search::Phase};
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
        .delete_many(
            id,
            FileSource::Remote,
            &[
                DeleteTarget::new("one", File),
                DeleteTarget::new("two", File),
            ],
        )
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
    files_more(cx, "files.menu.search");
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
async fn keyboard_search_keeps_the_filter_on_cancel_and_reveals_a_hidden_match(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let answers = open_files(cx, &view, id);
    files_more(cx, "files.menu.hidden");
    filter_files(cx, "note");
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
    filter_files(cx, "api");
    assert_eq!(answers.requests().len(), 1);
    click(cx, "files.search");
    assert_eq!(answers.requests().len(), 1);
    assert_fits_inside(
        bounds_of(cx, "files.search.start"),
        design_window(),
        "search button",
    );
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    assert_fits_inside(
        bounds_of(cx, "files.search.start"),
        design_window(),
        "remote search button",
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
        design_window(),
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
    assert!(
        files
            .marked(id, side)
            .iter()
            .map(String::as_str)
            .eq(["logs"])
    );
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
    click(cx, "files.local.sort.name");
    files_more(cx, "files.menu.bookmarks");
    click(cx, "bookmarks.add");
    click(cx, "bookmarks.save");
    click(cx, "bookmarks.close");
    assert_eq!(
        Bookmark::load(&dir.path(), &Location::Local).unwrap()[0].path,
        "/本机 目录"
    );
    assert_eq!(local.requests().len(), 1);
    click(cx, "files.sort.name");
    files_more(cx, "files.menu.bookmarks");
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
    remote.reply(
        request,
        "/home/deploy",
        &[("docs", Directory), ("notes.txt", File)],
    );
    pump_files(cx, &view);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
    files_more(cx, "files.menu.bookmarks");
    click(cx, "bookmarks.remove");
    click(cx, "bookmarks.close");
    assert!(Bookmark::load(&dir.path(), &location).unwrap().is_empty());
    assert_eq!(remote.requests().len(), 3);
    assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));

    // Opening a rename or delete confirmation cancels any in-flight bookmark listing so a late
    // response for a same-named folder cannot hijack the operation target.
    for (idx, deleting) in [false, true].into_iter().enumerate() {
        if idx == 0 {
            fixture_bookmark(cx, &view, &dir);
        } else {
            files_more(cx, "files.menu.bookmarks");
            click(cx, "bookmarks.open");
        }
        let old = requested(&remote, "/other");
        if deleting {
            click(cx, "files.delete.1");
            remote.reply(old, "/other", &[("new.txt", Directory)]);
        } else {
            click(cx, "files.rename.1");
            clear_field(cx, "files.question.input", "notes.txt".len());
            type_into(cx, "files.question.input", "new.txt");
            remote.reply(old, "/other", &[("notes.txt", Directory)]);
        }
        pump_files(cx, &view);
        assert_eq!(remote_path(cx, &view, id).as_deref(), Some("/home/deploy"));
        click(cx, "files.question.confirm");
        match remote.requests().last().unwrap() {
            BrowseRequest::Rename {
                request: op,
                from,
                to,
            } if !deleting => {
                assert_eq!(from, "/home/deploy/notes.txt");
                assert_eq!(to, "/home/deploy/new.txt");
                remote.changed(
                    *op,
                    shellune_core::MutationOutcome::new(
                        shellune_core::MutationAction::Rename {
                            from: "/home/deploy/notes.txt".into(),
                            to: "/home/deploy/new.txt".into(),
                        },
                        vec![shellune_core::MutationStep::done(
                            "/home/deploy/new.txt",
                            None,
                        )],
                    ),
                );
                pump_files(cx, &view);
                let refresh = requested(&remote, "/home/deploy");
                remote.reply(
                    refresh,
                    "/home/deploy",
                    &[("docs", Directory), ("new.txt", File)],
                );
                pump_files(cx, &view);
                cx.executor()
                    .advance_clock(std::time::Duration::from_secs(10));
                cx.run_until_parked();
                redraw(cx);
            }
            BrowseRequest::Delete {
                path, kind: File, ..
            } if deleting => {
                assert_eq!(path, "/home/deploy/new.txt");
            }
            request => panic!("unexpected operation {request:?}"),
        }
    }
}

#[gpui::test]
async fn bookmarks_check_the_saved_endpoint_and_localize_actions(cx: &mut TestAppContext) {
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
    files_more(cx, "files.menu.bookmarks");
    let size = design_window();
    cx.simulate_resize(size);
    for (locale, choice) in [
        (Locale::English, theme::ThemeChoice::Light),
        (Locale::Chinese, theme::ThemeChoice::Dark),
    ] {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.workspace_mut_for_test().set_locale(locale);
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
    files_more(cx, "files.menu.bookmarks");
    click(cx, "bookmarks.open");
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
            let title = match cx.update(|_, app| view.read(app).workspace().locale()) {
                crate::app::copy::Locale::English => "Permission denied for /other",
                crate::app::copy::Locale::Chinese => "没有权限访问 /other",
            };
            assert_eq!(toasts_titled(&view, cx, title), [None]);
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

#[gpui::test]
async fn t5_r6_inline_remote_search_streams_above_listing_and_bookmarks_use_path_bar_popover(
    cx: &mut TestAppContext,
) {
    use shellune_storage::templates::bookmarks::{Bookmark, Location};
    let dir = TempDir::new("t5-inline-search-bookmarks");
    let host = stored_host("web", "10.0.0.5", 22, "deploy", None);
    let location = Location::ssh(&host);
    seed(&dir.store(), vec![host]);
    let (view, vcx) = hosts_view_at(cx, dir.store(), design_window());
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);

    // 1. Inline remote search opens above the listing WITHOUT hiding the path bar or showing a modal gate.
    files_more(vcx, "files.menu.search");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("files.search.panel").is_some(),
        "inline search bar mounts above the listing"
    );
    assert!(
        vcx.debug_bounds("files.path").is_some(),
        "path breadcrumbs remain visible while inline search is open"
    );

    // Typing triggers debounced streaming search without clicking a confirmation button.
    type_into(vcx, "files.search.input", "api");
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    vcx.run_until_parked();
    remote.reply(
        requested(&remote, "/home/deploy"),
        "/home/deploy",
        &[("api.log", File), ("notes.txt", File)],
    );
    pump_files(vcx, &view);
    assert!(
        vcx.debug_bounds("files.search.hit.0").is_some(),
        "streaming hit appears immediately beneath inline search bar"
    );
    assert!(
        vcx.debug_bounds("files.path").is_some(),
        "path breadcrumbs stay visible while viewing search results"
    );

    // Clicking a hit jumps directly and closes search.
    click(vcx, "files.search.hit.0");
    remote.reply(
        requested(&remote, "/home/deploy"),
        "/home/deploy",
        &[("api.log", File), ("notes.txt", File)],
    );
    pump_files(vcx, &view);
    assert_eq!(
        vcx.update(|_, app| view
            .read(app)
            .files_selected_for_test(id, FileSource::Remote)),
        Some("api.log".into())
    );

    // 2. Bookmarks open as a non-blocking path-bar inline popover (no 580px modal or scrim).
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.debug_bounds("bookmarks.popover").is_some(),
        "bookmarks open as a path-bar inline popover"
    );
    assert!(
        vcx.debug_bounds("bookmarks.dialog").is_none(),
        "580px blocking bookmarks modal is removed"
    );
    assert!(
        vcx.debug_bounds("modal.scrim").is_none(),
        "inline bookmarks popover never blocks the workspace behind a modal scrim"
    );

    // 1-click star current directory.
    click(vcx, "bookmarks.star_current");
    vcx.run_until_parked();
    let saved = Bookmark::load(&dir.path(), &location).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].path, "/home/deploy");

    // 1-click inline row rename.
    click(vcx, "bookmarks.row.0.rename");
    clear_field(vcx, "bookmarks.name", saved[0].name.len());
    type_here(vcx, "Deploy");
    click(vcx, "bookmarks.save");
    vcx.run_until_parked();
    assert_eq!(
        Bookmark::load(&dir.path(), &location).unwrap()[0].name,
        "Deploy"
    );

    // Navigate up, then 1-click row jump straight back to bookmarked directory.
    click(vcx, "bookmarks.close");
    click(vcx, "files.up");
    remote.reply(requested(&remote, "/home"), "/home", &[]);
    pump_files(vcx, &view);
    assert_eq!(remote_path(vcx, &view, id).as_deref(), Some("/home"));

    files_more(vcx, "files.menu.bookmarks");
    click(vcx, "bookmarks.row.0");
    remote.reply(requested(&remote, "/home/deploy"), "/home/deploy", &[]);
    pump_files(vcx, &view);
    assert_eq!(remote_path(vcx, &view, id).as_deref(), Some("/home/deploy"));

    // 1-click inline row delete.
    files_more(vcx, "files.menu.bookmarks");
    click(vcx, "bookmarks.row.0.remove");
    vcx.run_until_parked();
    assert!(Bookmark::load(&dir.path(), &location).unwrap().is_empty());
}

#[gpui::test]
async fn t5_a2_p1_bookmarks_popover_never_hijacks_terminal_keys(cx: &mut TestAppContext) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let _remote = open_files(vcx, &view, id);
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);

    // 1. Opening bookmarks focuses its own popover FocusHandle so Escape closes it immediately.
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.debug_bounds("bookmarks.popover").is_some());
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));
    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()),
        "Escape closes bookmarks popover when popover holds focus"
    );
    assert_eq!(
        files_stop(vcx, &view),
        Some((FileSource::Remote, FilesStop::Body)),
        "closing bookmarks returns focus to the SFTP file list"
    );

    // 2. Re-open bookmarks popover, then focus the terminal pane.
    //    Normal typing, Ctrl+C, Ctrl+R, and Escape must reach the terminal unobstructed (R6, R10).
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));

    let pane = vcx
        .update(|_, app| view.read(app).pane_of(id).cloned())
        .expect("live terminal pane");
    vcx.update(|window, app| window.focus(pane.read(app).focus_handle()));
    vcx.run_until_parked();

    let before_len = vcx.update(|_, app| pane.read(app).sent().len());
    vcx.simulate_input("ls");
    press_key(vcx, "ctrl-c");
    press_key(vcx, "ctrl-r");
    press_key(vcx, "escape");
    vcx.run_until_parked();

    let sent = vcx.update(|_, app| pane.read(app).sent()[before_len..].to_vec());
    assert!(
        sent.windows(2).any(|w| w == b"ls"),
        "normal typing must reach terminal while bookmarks popover is open, got {sent:?}"
    );
    assert!(
        sent.contains(&0x03),
        "Ctrl+C (0x03) must reach terminal while bookmarks popover is open, got {sent:?}"
    );
    assert!(
        sent.contains(&0x12),
        "Ctrl+R (0x12) must reach terminal while bookmarks popover is open, got {sent:?}"
    );
    assert!(
        sent.contains(&0x1b),
        "Escape (0x1b) must reach terminal while bookmarks popover is open, got {sent:?}"
    );
}

#[gpui::test]
async fn t5_a2_p3_multi_tab_inline_search_preserves_per_session_subscriptions(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id1 = live_remote(vcx, &view);
    let remote1 = open_files(vcx, &view, id1);
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);

    // Open inline search in session 1.
    files_more(vcx, "files.menu.search");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.debug_bounds("files.search.panel").is_some());

    // Open session 2 and open inline search there too.
    let id2 = live_remote_second(vcx, &view, id1);
    let _remote2 = open_files(vcx, &view, id2);
    vcx.run_until_parked();
    redraw(vcx);
    files_more(vcx, "files.menu.search");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.debug_bounds("files.search.panel").is_some());

    // Switch back to session 1 and type into its inline search field:
    // its observer subscription must still be alive so live debounced search fires!
    click(vcx, "session.tab.0");
    vcx.run_until_parked();
    redraw(vcx);
    let before_reqs = remote1.requests().len();
    type_into(vcx, "files.search.input", "nginx");
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    vcx.run_until_parked();

    let started = remote1.requests()[before_reqs..]
        .iter()
        .any(|req| matches!(req, BrowseRequest::List { .. }));
    assert!(
        started,
        "session 1 inline remote search must keep live debounced typing active after opening search in session 2"
    );
}

#[gpui::test]
async fn t5_a3_p2_bookmarks_popover_respects_blocking_modals_and_sftp_close(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = remote_view(cx);
    let id = live_remote(vcx, &view);
    let remote = open_files(vcx, &view, id);
    vcx.simulate_resize(design_window());
    vcx.run_until_parked();
    redraw(vcx);

    // 1. Open path-bar bookmarks popover, then open a blocking modal (Quick Connect).
    //    Escape must dismiss Quick Connect first without letting bookmarks steal Escape
    //    or focus behind the modal scrim.
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));

    click(vcx, "header.primary");
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "menu.quick");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        vcx.update(|_, app| view.read(app).quick_open_for_test())
            && vcx.debug_bounds("quick.address").is_some(),
        "Quick Connect blocking modal must be open"
    );
    assert!(vcx.update(|_, app| view.read(app).has_blocking_modal(app)));

    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).quick_open_for_test()),
        "Escape must close the blocking Quick Connect modal before background bookmarks popover"
    );
    assert!(!vcx.update(|_, app| view.read(app).has_blocking_modal(app)));
    assert!(
        vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()),
        "background bookmarks popover stays untouched while the modal consumed Escape"
    );

    // Next Escape dismisses the bookmarks popover itself while keeping SFTP open.
    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));
    assert!(vcx.update(|_, app| view.read(app).files_open_for_test(id)));

    // 2. Re-open bookmarks, move focus onto SFTP filter field (outside popover),
    //    and press Escape: escape_files_inner_layer dismisses bookmarks without closing SFTP.
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));
    click(vcx, "files.filter.toggle");
    vcx.run_until_parked();
    redraw(vcx);
    press_key(vcx, "escape");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(
        !vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()),
        "Escape inside SFTP closes active-session bookmarks via escape_files_inner_layer"
    );
    assert!(
        vcx.update(|_, app| view.read(app).files_open_for_test(id)),
        "dismissing bookmarks via escape_files_inner_layer must keep SFTP open"
    );

    // 3. Closing SFTP in Right Dock clears any open file_bookmarks state cleanly.
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));
    click(vcx, "files.close");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!vcx.update(|_, app| view.read(app).files_open_for_test(id)));
    assert!(
        !vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()),
        "closing SFTP in Right Dock must clear file_bookmarks"
    );

    // 4. Re-open SFTP, dock it into Bottom Drawer, open bookmarks, then close Bottom Drawer:
    //    closing the Bottom Drawer must also clear file_bookmarks.
    click(vcx, "session.files");
    vcx.run_until_parked();
    remote.reply(requested(&remote, "/home/deploy"), "/home/deploy", &[]);
    pump_files(vcx, &view);
    redraw(vcx);
    click(vcx, "files.dock.toggle");
    vcx.run_until_parked();
    redraw(vcx);
    files_more(vcx, "files.menu.bookmarks");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()));
    click(vcx, "drawer.close");
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!vcx.update(|_, app| view.read(app).bottom_drawer_open_for_test()));
    assert!(!vcx.update(|_, app| view.read(app).files_open_for_test(id)));
    assert!(
        !vcx.update(|_, app| view.read(app).file_bookmarks_open_for_test()),
        "closing Bottom Drawer hosting SFTP must clear file_bookmarks"
    );
}

#[gpui::test]
async fn files_split_aligns_headers_and_selection_keeps_both_first_rows_in_place(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    let id = live_remote(cx, &view);
    let remote = FileAnswers::accepting();
    let local = FileAnswers::accepting();
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.attach_files_for_test(
                id,
                "files.example.org",
                "deploy@files.example.org:22",
                Box::new(remote.clone()),
                cx,
            );
            view.attach_local_files_for_test(id, Box::new(local.clone()), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "session.files");
    remote.reply(
        1,
        "/home/deploy/app",
        &[("docs", Directory), ("notes.txt", File)],
    );
    local.reply(1, "/tmp/work", &[("docs", Directory), ("notes.txt", File)]);
    pump_files(cx, &view);
    let initial = bounds_of(cx, "files.panel").size.width;
    click(cx, "files.layout.toggle");
    assert!(bounds_of(cx, "files.layout.dual").size.width > initial);
    click(cx, "files.filter.toggle");
    for (left, name) in [
        ("files.local.header", "files.header"),
        ("files.local.path", "files.path"),
        ("files.local.filter", "files.filter"),
        ("files.local.sort.name", "files.sort.name"),
        ("files.local.row.0", "files.row.0"),
        ("files.local.row.1", "files.row.1"),
    ] {
        let local = bounds_of(cx, left);
        let remote = bounds_of(cx, name);
        assert!(
            (local.top() - remote.top()).abs() < px(1.0),
            "{name} should align across panes, {local:?} / {remote:?}"
        );
    }
    let first = bounds_of(cx, "files.row.0");
    click(cx, "files.mark.0");
    assert_eq!(column_marked(cx, &view, id, FileSource::Remote), ["docs"]);
    assert_eq!(first.top(), bounds_of(cx, "files.row.0").top());
    assert!(bounds_of(cx, "files.selection").top() >= bounds_of(cx, "files.row.1").bottom());
    click(cx, "files.mark.all");
    assert_eq!(
        column_marked(cx, &view, id, FileSource::Remote),
        ["docs", "notes.txt"]
    );
    assert!(column_marked(cx, &view, id, FileSource::Local).is_empty());
    press_key(cx, "escape");
    assert!(column_marked(cx, &view, id, FileSource::Remote).is_empty());
    assert!(cx.debug_bounds("files.selection").is_none());
    click(cx, "files.show.local");
    assert!(cx.debug_bounds("files.layout.single").is_some());
    assert_eq!(bounds_of(cx, "files.local.panel").size.width, initial);
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Local, FilesStop::Body))
    );
    click(cx, "files.show.remote");
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
}

#[gpui::test]
async fn files_pages_follow_the_cursor_and_enter_requests_a_bounded_preview(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let channel = FileAnswers::accepting();
    open_files_for(cx, &view, id, &channel);
    let names: Vec<_> = (0..2048).map(|n| format!("item-{n:04}.json")).collect();
    let list: Vec<_> = names.iter().map(|name| (name.as_str(), File)).collect();
    channel.reply(1, "/work", &list);
    pump_files(cx, &view);
    let selected = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .files_selected_for_test(id, FileSource::Remote)
        })
        .expect("file cursor")
    };
    press_key(cx, "end");
    assert_eq!(selected(cx), names[2047]);
    assert_inside_bounds(
        bounds_of(cx, "files.row.2047"),
        bounds_of(cx, "files.list"),
        "last row",
    );
    let previous = bounds_of(cx, "files.row.2046");
    let last = bounds_of(cx, "files.row.2047");
    assert!(
        previous.bottom() <= last.top() + px(0.5),
        "{previous:?} crossed into {last:?}"
    );
    press_key(cx, "pageup");
    let after_page = selected(cx);
    assert!(after_page < names[2046] && after_page > names[1900]);
    press_key(cx, "pagedown");
    assert_eq!(selected(cx), names[2047]);
    press_key(cx, "home");
    assert_eq!(selected(cx), names[0]);
    assert!(cx.debug_bounds("files.parent").is_some());
    click(cx, "files.sort.name");
    assert_eq!(selected(cx), names[0]);
    assert!(cx.debug_bounds("files.row.2047").is_some());
    click(cx, "files.entry.2047");
    press_key(cx, "right");
    assert!(channel.op_requests().is_empty());
    press_key(cx, "enter");
    assert!(
        matches!(channel.op_requests().as_slice(), [shellune_ssh::FileOpRequest::DownloadToTemp { remote_path, max_bytes: Some(_), .. }] if remote_path == "/work/item-0000.json")
    );
}

#[gpui::test]
async fn files_delete_confirmation_refuses_a_different_folder_or_a_newly_recursive_target(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let remote = open_files(cx, &view, id);
    click(cx, "files.delete.1");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.files_list_at_for_test(id, FileSource::Remote, "/archive", cx)
        })
    });
    remote.reply(
        requested(&remote, "/archive"),
        "/archive",
        &[("notes.txt", File)],
    );
    pump_files(cx, &view);
    click(cx, "files.question.confirm");
    assert!(cx.debug_bounds("files.question.problem").is_some());
    assert!(deleted_paths(&remote).is_empty());
    click(cx, "files.question.cancel");
    click(cx, "files.delete.0");
    click(cx, "files.refresh");
    remote.reply(
        requested(&remote, "/archive"),
        "/archive",
        &[("notes.txt", Directory)],
    );
    pump_files(cx, &view);
    click(cx, "files.question.confirm");
    assert!(cx.debug_bounds("files.question.problem").is_some());
    assert!(deleted_paths(&remote).is_empty());
}

#[test]
fn files_queued_deletions_skip_vanished_entries_and_replacements_between_replies() {
    let (mut files, id, remote, _) = open_session();
    files.refresh(id);
    remote.reply(
        requested(&remote, "/home"),
        "/home",
        &[
            ("one", File),
            ("gone", File),
            ("replaced", File),
            ("last", File),
        ],
    );
    files.pump();
    let targets = ["one", "gone", "replaced", "last"].map(|name| DeleteTarget::new(name, File));
    assert_eq!(files.delete_many(id, FileSource::Remote, &targets), Ok(4));
    let deletion = remote.requests().last().unwrap().request();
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
    files.pump();
    remote.reply(
        requested(&remote, "/home"),
        "/home",
        &[("replaced", Directory), ("last", File)],
    );
    files.pump();
    assert_eq!(deleted_paths(&remote), names(&["/home/one", "/home/last"]));
}

#[gpui::test]
async fn files_transfer_fields_match_direction_and_scp_is_opt_in_on_an_unavailable_server(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (remote, transfers) = open_transfers(cx, &view, id);
    click(cx, "files.upload");
    assert!(
        bounds_of(cx, "files.question.input").bottom()
            < bounds_of(cx, "files.question.remote.label").top()
    );
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionLocal))
    );
    cx.simulate_input("/work/report.txt");
    cx.run_until_parked();
    press_key(cx, "tab");
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionRemote))
    );
    clear_field(cx, "files.question.remote", "/home/deploy".len());
    click(cx, "files.question.confirm");
    assert!(transfers.starts().is_empty());
    assert!(cx.debug_bounds("files.question.problem").is_some());
    click(cx, "files.question.input");
    assert!(
        cx.debug_bounds("files.question.problem").is_some(),
        "moving focus must not hide the validation message"
    );
    click(cx, "files.question.cancel");
    click(cx, "files.refresh");
    remote.fail(
        requested(&remote, "/home/deploy"),
        BrowseFailure::Unavailable {
            reason: "no sftp".into(),
        },
    );
    pump_files(cx, &view);
    assert!(cx.debug_bounds("files.new_file").is_none());
    click(cx, "files.failure.scp.download");
    assert!(cx.debug_bounds("files.failure.scp.hint").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).files_question_protocol()),
        Some(shellune_core::TransferProtocol::Scp)
    );
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionRemote))
    );
    assert!(
        bounds_of(cx, "files.question.remote").bottom()
            < bounds_of(cx, "files.question.input.label").top()
    );
    press_key(cx, "tab");
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionLocal))
    );
    press_key(cx, "tab");
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionScp))
    );
    click(cx, "files.question.protocol.sftp");
    assert_eq!(
        cx.update(|_, app| view.read(app).files_question_protocol()),
        Some(shellune_core::TransferProtocol::Scp)
    );
    assert!(transfers.starts().is_empty());
    click(cx, "files.question.cancel");
    click(cx, "files.failure.refresh");
    let refresh = remote.requests().last().unwrap().request();
    remote.reply(refresh, "/home/deploy", &[]);
    pump_files(cx, &view);
    click(cx, "files.upload");
    assert_eq!(
        cx.update(|_, app| view.read(app).files_question_protocol()),
        Some(shellune_core::TransferProtocol::Sftp)
    );
}

#[gpui::test]
async fn files_batch_confirmation_keeps_the_actions_visible_and_starts_on_cancel(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let remote = FileAnswers::accepting();
    open_files_for(cx, &view, id, &remote);
    let items: Vec<_> = (0..1500).map(|i| format!("report-{i:04}.txt")).collect();
    remote.reply(
        1,
        "/data",
        &items
            .iter()
            .map(|name| (name.as_str(), File))
            .collect::<Vec<_>>(),
    );
    pump_files(cx, &view);
    click(cx, "files.mark.all");
    click(cx, "files.mark.delete");
    assert!(
        cx.debug_bounds("files.selection").is_none(),
        "batch controls collapse while confirming"
    );
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::QuestionCancel))
    );
    assert_inside_bounds(
        bounds_of(cx, "files.question.confirm"),
        bounds_of(cx, "files.panel"),
        "delete button",
    );
    assert!(cx.debug_bounds("files.question.item.0").is_some());
    assert!(cx.debug_bounds("files.question.item.1499").is_none());
    press_key(cx, "end");
    assert_inside_bounds(
        bounds_of(cx, "files.question.item.1499"),
        bounds_of(cx, "files.question.items"),
        "last selected item",
    );
    tap(cx, "enter");
    assert!(cx.debug_bounds("files.question").is_none());
    assert!(deleted_paths(&remote).is_empty());
    assert_eq!(column_marked(cx, &view, id, FileSource::Remote).len(), 1500);
}

#[gpui::test]
async fn a_drawer_upload_keeps_the_destination_and_submit_action_visible(cx: &mut TestAppContext) {
    let (view, cx) = remote_view(cx);
    let id = live_remote(cx, &view);
    let (_, transfers) = open_transfers(cx, &view, id);
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    cx.run_until_parked();
    click(cx, "files.dock.toggle");
    click(cx, "files.upload");
    for key in [
        "files.question.remote",
        "files.question.confirm",
        "files.question.cancel",
    ] {
        assert_inside_bounds(bounds_of(cx, key), bounds_of(cx, "drawer.files.body"), key);
    }
    click(cx, "files.question.protocol.scp");
    click(cx, "files.question.confirm");
    for key in [
        "files.question.problem",
        "files.question.recursive",
        "files.question.confirm",
    ] {
        assert_inside_bounds(bounds_of(cx, key), bounds_of(cx, "files.panel"), key);
    }
    assert!(transfers.starts().is_empty());
    click(cx, "files.question.cancel");
    assert!(cx.debug_bounds("files.question").is_none());
    assert!(cx.debug_bounds("files.upload").is_some());
    assert!(cx.debug_bounds("drawer.files.body").is_some());
}

#[gpui::test]
async fn the_two_rows_the_filter_and_the_row_commands_work_by_pointer_and_keyboard(
    cx: &mut TestAppContext,
) {
    let (view, cx) = remote_view(cx);
    // As the application starts: Escape and the shortcuts are actions, answered before
    // any key listener.
    cx.update(|_, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(cx, &view);
    let remote = open_files(cx, &view, id);
    let header = bounds_of(cx, "files.header");
    let toolbar = bounds_of(cx, "files.toolbar");
    assert!(toolbar.bottom() <= header.top() + px(0.5));
    let columns = bounds_of(cx, "files.sort.name");
    assert!(
        columns.top() - header.bottom() < px(16.0),
        "nothing stands between the path row {header:?} and the columns {columns:?}"
    );
    for one_click in ["files.upload", "files.up", "files.refresh", "files.follow"] {
        assert!(cx.debug_bounds(one_click).is_some(), "{one_click}");
    }
    assert!(cx.debug_bounds("files.filter").is_none());

    // The shortcut unfolds it, an empty one folds on Escape, and one that hides names
    // stays until it is cleared.
    click(cx, "files.row.0");
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("files.filter").is_some());
    press_key(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("files.filter").is_none());
    assert_eq!(
        files_stop(cx, &view),
        Some((FileSource::Remote, FilesStop::Body))
    );
    filter_files(cx, "note");
    click(cx, "files.filter.toggle");
    assert!(cx.debug_bounds("files.filter").is_some());
    assert!(cx.debug_bounds("files.filter.count").is_some());
    press_key(cx, "escape");
    assert_eq!(column_rows(cx, &view, id, FileSource::Remote).len(), 2);
    click(cx, "files.filter.toggle");
    redraw(cx);
    assert!(cx.debug_bounds("files.filter").is_none());
    assert!(cx.update(|_, app| view.read(app).files_open_for_test(id)));

    // Commands and boxes are quiet until the pointer or the keyboard is on their row.
    click(cx, "files.row.0");
    for hidden in ["files.actions.1.hidden", "files.check.1.hidden"] {
        assert!(cx.debug_bounds(hidden).is_some(), "{hidden}");
    }
    click(cx, "files.row.1");
    for state in [
        "files.actions.1.shown",
        "files.check.1.shown",
        "files.actions.0.hidden",
        "files.check.0.hidden",
    ] {
        assert!(cx.debug_bounds(state).is_some(), "{state}");
    }
    let mut walk = Vec::new();
    for _ in 0..4 {
        press_key(cx, "tab");
        walk.push(files_stop(cx, &view).expect("a stop").1);
    }
    assert_eq!(walk, (0..4).map(FilesStop::RowAction).collect::<Vec<_>>());
    // The last command is delete: Enter asks, and the answer is still the user's.
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.question").is_some());
    click(cx, "files.question.cancel");
    click(cx, "files.row.1");
    let mut walk = Vec::new();
    for _ in 0..9 {
        press_key(cx, "tab");
        walk.push(files_stop(cx, &view).expect("a stop").1);
    }
    assert!(
        !walk.contains(&FilesStop::Filter),
        "a folded filter is not a stop: {walk:?}"
    );
    assert_eq!(
        walk[4..],
        [
            FilesStop::Follow,
            FilesStop::ToolbarUpload,
            FilesStop::FilterToggle,
            FilesStop::More,
            FilesStop::Close,
        ]
    );
    press_key(cx, "shift-tab");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.menu").is_some());
    for command in [
        "files.menu.new_file",
        "files.menu.new",
        "files.menu.goto",
        "files.menu.bookmarks",
        "files.menu.search",
        "files.menu.hidden",
        "files.menu.copy_path",
        "files.menu.cd_terminal",
    ] {
        assert!(cx.debug_bounds(command).is_some(), "{command}");
    }
    press_key(cx, "escape");
    // One mark brings every box into view, and leaves a marked row's size readable.
    click(cx, "files.mark.0");
    click(cx, "files.mark.1");
    assert!(cx.debug_bounds("files.check.1.shown").is_some());
    assert!(cx.debug_bounds("files.mark.all.shown").is_some());
    assert!(cx.debug_bounds("files.actions.0.hidden").is_some());
    assert!(cx.debug_bounds("files.actions.1.shown").is_some());
    press_key(cx, "escape");

    // Narrowing the dock folds commands into the menu instead of cutting them off.
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    for locale in [Locale::English, Locale::Chinese] {
        for width in [340.0, 400.0, 460.0, 620.0] {
            cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.workspace_mut_for_test().set_locale(locale);
                    view.set_files_dock_width_for_test(Some(width), cx);
                })
            });
            redraw(cx);
            let panel = bounds_of(cx, "files.panel");
            for control in ["files.upload", "files.filter.toggle", "files.more"] {
                let control_bounds = bounds_of(cx, control);
                assert!(
                    control_bounds.left() >= panel.left()
                        && control_bounds.right() <= panel.right(),
                    "{control} at {width} in {locale:?}: {control_bounds:?} in {panel:?}"
                );
            }
        }
    }

    every_way_out_of_a_file_menu_says_where_the_keyboard_goes(cx, &view, id, &remote);
    the_list_keeps_the_keyboard_when_the_control_that_had_it_goes(cx, &view, id, &remote);
}

/// Every way a focused control of the file view leaves the screen hands the keyboard to
/// its column's list, and nothing typed next reaches the shell. Ends disconnected.
fn the_list_keeps_the_keyboard_when_the_control_that_had_it_goes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    remote: &FileAnswers,
) {
    let pane = cx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let sent = sent_bytes(&pane, cx);
    let names: Vec<String> = (0..200).map(|index| format!("file-{index:03}")).collect();
    let entries: Vec<_> = names.iter().map(|name| (name.as_str(), File)).collect();
    let list = |cx: &mut VisualTestContext, path: &str, entries: &[(&str, _)]| {
        remote.reply(requested(remote, path), path, entries);
        pump_files(cx, view);
        redraw(cx);
    };
    let on_a_command = |cx: &mut VisualTestContext| {
        click(cx, "files.row.1");
        press_key(cx, "tab");
        assert_eq!(
            files_stop(cx, view),
            Some((FileSource::Remote, FilesStop::RowAction(0)))
        );
    };
    let on_the_list = |cx: &mut VisualTestContext, source: FileSource, why: &str| {
        redraw(cx);
        assert_eq!(
            files_stop(cx, view),
            Some((source, FilesStop::Body)),
            "{why}"
        );
        press_key(cx, "home");
        press_key(cx, "down");
        press_key(cx, "up");
        assert_eq!(sent_bytes(&pane, cx), sent, "{why}");
    };

    on_a_command(cx);
    press_key(cx, "f5");
    on_the_list(cx, FileSource::Remote, "refresh");
    list(cx, "/home/deploy", &entries);
    on_the_list(cx, FileSource::Remote, "the row did not come back");
    press_key(cx, "f2");
    assert!(cx.debug_bounds("files.question").is_some());
    press_key(cx, "escape");

    on_a_command(cx);
    let rows = bounds_of(cx, "files.list");
    cx.simulate_event(ScrollWheelEvent {
        position: rows.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-3000.0))),
        modifiers: Modifiers::default(),
        touch_phase: Default::default(),
    });
    on_the_list(cx, FileSource::Remote, "the wheel took the row out of view");

    on_a_command(cx);
    press_key(cx, "backspace");
    on_the_list(cx, FileSource::Remote, "parent folder");
    list(cx, "/home", &entries);
    on_the_list(cx, FileSource::Remote, "parent folder read");

    // Rename and delete from the row's own commands.
    on_a_command(cx);
    press_key(cx, "tab");
    press_key(cx, "tab");
    press_key(cx, "enter");
    assert!(cx.debug_bounds("files.question").is_some());
    cx.simulate_input("x");
    press_key(cx, "enter");
    on_the_list(cx, FileSource::Remote, "rename sent");
    let answer = |cx: &mut VisualTestContext| {
        let (request, action) = match remote.requests().last().cloned() {
            Some(BrowseRequest::Rename { request, from, to }) => {
                (request, shellune_core::MutationAction::Rename { from, to })
            }
            Some(BrowseRequest::Delete {
                request,
                path,
                kind,
            }) => (
                request,
                shellune_core::MutationAction::Delete { path, kind },
            ),
            other => panic!("expected a change, got {other:?}"),
        };
        let step = shellune_core::MutationStep::done("/home/file-001", Some(File));
        remote.changed(
            request,
            shellune_core::MutationOutcome::new(action, vec![step]),
        );
        pump_files(cx, view);
        list(cx, "/home", &entries);
    };
    answer(cx);
    on_the_list(cx, FileSource::Remote, "renamed");
    on_a_command(cx);
    press_key(cx, "shift-tab");
    for _ in 0..4 {
        press_key(cx, "tab");
    }
    press_key(cx, "enter");
    assert_eq!(
        files_stop(cx, view),
        Some((FileSource::Remote, FilesStop::QuestionCancel))
    );
    press_key(cx, "tab");
    press_key(cx, "enter");
    on_the_list(cx, FileSource::Remote, "delete sent");
    answer(cx);
    on_the_list(cx, FileSource::Remote, "deleted");

    // The filter goes with the list it narrows; the row it hides was its command's.
    on_a_command(cx);
    press_key(cx, "ctrl-f");
    cx.simulate_input("file-15");
    cx.run_until_parked();
    press_key(cx, "f5");
    on_the_list(cx, FileSource::Remote, "refresh from the filter");
    list(cx, "/home", &entries);
    assert!(cx.debug_bounds("files.actions.1.hidden").is_some());
    on_the_list(cx, FileSource::Remote, "filtered");
    click(cx, "files.filter.toggle");
    press_key(cx, "escape");
    press_key(cx, "escape");

    on_a_command(cx);
    cx.update(|_, app| view.update(app, |view, cx| view.toggle_files_dual_pane(cx)));
    on_the_list(cx, FileSource::Remote, "both columns");
    on_a_command(cx);
    click(cx, "files.show.local");
    on_the_list(cx, FileSource::Local, "this computer");
    click(cx, "files.show.remote");
    on_the_list(cx, FileSource::Remote, "the server");

    // Without SFTP and without room to dock, "⋯" has nothing to offer and is not drawn.
    let wide = cx.update(|window, _| window.viewport_size());
    cx.simulate_resize(size(px(720.0), px(480.0)));
    redraw(cx);
    click(cx, "files.row.1");
    while files_stop(cx, view).map(|(_, stop)| stop) != Some(FilesStop::More) {
        press_key(cx, "tab");
    }
    press_key(cx, "f5");
    redraw(cx);
    remote.fail(
        requested(remote, "/home"),
        BrowseFailure::Unavailable {
            reason: "no sftp".into(),
        },
    );
    pump_files(cx, view);
    redraw(cx);
    assert!(cx.debug_bounds("files.more").is_none());
    on_the_list(cx, FileSource::Remote, "the menu had nothing left");
    let mut walk = Vec::new();
    for _ in 0..8 {
        press_key(cx, "tab");
        walk.push(files_stop(cx, view).expect("a stop").1);
    }
    assert!(!walk.contains(&FilesStop::More), "{walk:?}");
    cx.simulate_resize(wide);
    redraw(cx);
    assert!(cx.debug_bounds("files.more").is_some());

    // The file channel goes while the session lives on: its shell gets nothing.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.simulate_files_disconnect_for_test(id, cx)
        })
    });
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    for key in ["up", "tab", "f2", "enter"] {
        press_key(cx, key);
    }
    assert_eq!(sent_bytes(&pane, cx), sent, "the file channel closed");

    for drawer in [false, true] {
        for automatic in [false, true] {
            a_lost_connection_leaves_the_keyboard_a_way_back(cx, view, id, drawer, automatic);
        }
    }
}

/// Closes the menus of the file view every way there is, and runs every line of them:
/// the keyboard ends on the list, or on what the line opened, and never in the shell.
fn every_way_out_of_a_file_menu_says_where_the_keyboard_goes(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    remote: &FileAnswers,
) {
    const LIST: Option<FilesStop> = Some(FilesStop::Body);
    const FIELD: Option<FilesStop> = Some(FilesStop::QuestionLocal);
    let pane = cx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let stop = |cx: &mut VisualTestContext| files_stop(cx, view).map(|(_, stop)| stop);
    let read_again = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.files_list_at_for_test(id, FileSource::Remote, "/home/deploy", cx)
            })
        });
        let entries = [("docs", Directory), ("notes.txt", File)];
        remote.reply(requested(remote, "/home/deploy"), "/home/deploy", &entries);
        pump_files(cx, view);
        redraw(cx);
    };
    let open = |cx: &mut VisualTestContext, from: &'static str| {
        click(cx, "files.row.1");
        if from == "files.more" {
            click(cx, from);
        } else {
            right_click(cx, from);
        }
        redraw(cx);
        assert!(cx.debug_bounds("files.menu").is_some(), "{from}");
    };
    read_again(cx);

    for from in ["files.row.0", "files.row.1", "files.list", "files.more"] {
        for way in ["Escape", "a press outside", "the palette", "the tab list"] {
            let sent = sent_bytes(&pane, cx);
            open(cx, from);
            match way {
                "Escape" => {}
                "a press outside" => {
                    cx.simulate_click(point(px(5.0), px(400.0)), Modifiers::default())
                }
                "the palette" => cx.update(|window, app| {
                    view.update(app, |view, cx| view.toggle_palette(window, cx))
                }),
                _ => cx.update(|window, app| {
                    view.update(app, |view, cx| view.toggle_tab_list(window, cx))
                }),
            }
            redraw(cx);
            if way != "a press outside" {
                press_key(cx, "escape");
            }
            redraw(cx);
            assert!(cx.debug_bounds("files.menu").is_none(), "{from}, {way}");
            assert_eq!(stop(cx), LIST, "{from}, {way}");
            press_key(cx, "up");
            press_key(cx, "enter");
            assert_eq!(sent_bytes(&pane, cx), sent, "{from}, {way}");
            read_again(cx);
        }
    }

    // What each line leaves the keyboard on. `None` is a layer of its own.
    let run = |cx: &mut VisualTestContext,
               from: &'static str,
               line: &'static str,
               lands: Option<FilesStop>| {
        let sent = sent_bytes(&pane, cx);
        open(cx, from);
        click(cx, line);
        redraw(cx);
        assert_eq!(stop(cx), lands, "{from}, {line}");
        // These two type into the shell on purpose; the keyboard still stays.
        let typed = sent_bytes(&pane, cx);
        let types = line.ends_with("_terminal");
        assert_eq!(typed != sent, types, "{from}, {line}");
        press_key(cx, "up");
        press_key(cx, "down");
        assert_eq!(sent_bytes(&pane, cx), typed, "{from}, {line}");
        if lands != LIST {
            press_key(cx, "escape");
            redraw(cx);
            assert_eq!(stop(cx), LIST, "{from}, {line}, then Escape");
            assert_eq!(sent_bytes(&pane, cx), typed, "{from}, {line}, then Escape");
        }
        read_again(cx);
    };
    let delete = Some(FilesStop::QuestionCancel);
    let search = Some(FilesStop::Filter);
    for (from, lines) in [
        (
            "files.row.0",
            &[
                ("files.menu.open", LIST),
                ("files.menu.to_local", LIST),
                ("files.menu.download", FIELD),
                ("files.menu.cd_terminal", LIST),
                ("files.menu.send_path_terminal", LIST),
                ("files.menu.rename", FIELD),
                ("files.menu.chmod", FIELD),
                ("files.menu.copy_path", LIST),
                ("files.menu.delete", delete),
            ][..],
        ),
        (
            "files.row.1",
            &[
                ("files.menu.view", LIST),
                ("files.menu.edit_external", LIST),
                ("files.menu.to_local", LIST),
                ("files.menu.download", FIELD),
                ("files.menu.send_path_terminal", LIST),
            ],
        ),
        (
            "files.list",
            &[
                ("files.menu.new_file", FIELD),
                ("files.menu.new", FIELD),
                ("files.menu.upload", FIELD),
                ("files.menu.goto", FIELD),
                ("files.menu.bookmarks", None),
                ("files.menu.search", search),
                ("files.menu.hidden", LIST),
                ("files.menu.mark_all", LIST),
                ("files.menu.refresh", LIST),
                ("files.menu.copy_path", LIST),
                ("files.menu.cd_terminal", LIST),
                ("files.menu.send_path_terminal", LIST),
            ],
        ),
        (
            "files.more",
            &[
                ("files.menu.new_file", FIELD),
                ("files.menu.goto", FIELD),
                ("files.menu.bookmarks", None),
                ("files.menu.search", search),
                ("files.menu.hidden", LIST),
                ("files.menu.mark_all", LIST),
                ("files.menu.focus", LIST),
                ("files.menu.focus", LIST),
            ],
        ),
    ] {
        for (line, lands) in lines {
            run(cx, from, line, *lands);
        }
    }

    // Attaching a file opens the assistant, which takes the keys with it.
    let sent = sent_bytes(&pane, cx);
    let wide = cx.update(|window, _| window.viewport_size());
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    open(cx, "files.row.1");
    click(cx, "files.menu.attach_ai");
    redraw(cx);
    assert!(cx.debug_bounds("ai.composer.focused").is_some());
    press_key(cx, "up");
    press_key(cx, "enter");
    assert_eq!(sent_bytes(&pane, cx), sent, "attached to the assistant");

    // Taking turns with the assistant leaves the command row the least room, so "⋯"
    // carries the panel's own controls. The tool in front hides the list, not its keys.
    let take_turns = |cx: &mut VisualTestContext| {
        click(cx, "files.row.1");
        while cx.debug_bounds("right_dock.tab.files").is_none() {
            click(cx, "right_dock.layout.toggle");
            redraw(cx);
        }
        click(cx, "right_dock.tab.files");
        redraw(cx);
    };
    take_turns(cx);
    click(cx, "files.row.1");
    click(cx, "right_dock.tab.ai");
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    press_key(cx, "up");
    press_key(cx, "enter");
    assert_eq!(sent_bytes(&pane, cx), sent, "the assistant came in front");
    click(cx, "right_dock.tab.files");
    redraw(cx);
    run(cx, "files.more", "files.menu.dock_layout", LIST);
    take_turns(cx);
    run(cx, "files.more", "files.menu.dual", LIST);
    run(cx, "files.more", "files.menu.single", LIST);
    run(cx, "files.more", "files.menu.dock", LIST);
    assert!(cx.debug_bounds("drawer.files.body").is_some());
    click(cx, "files.dock.toggle");
    redraw(cx);
    take_turns(cx);
    // Closing the panel is the one line that asks for the terminal.
    open(cx, "files.more");
    click(cx, "files.menu.close");
    redraw(cx);
    assert!(cx.debug_bounds("files.panel").is_none());
    assert!(cx.update(|window, app| pane.read(app).focus_handle().is_focused(window)));
    assert_eq!(sent_bytes(&pane, cx), sent, "closed");
    cx.update(|_, app| view.update(app, |view, cx| view.toggle_ai_side_panel(cx)));
    redraw(cx);
    assert!(cx.debug_bounds("ai.side_panel").is_none());
    click(cx, "session.files");
    read_again(cx);
    cx.simulate_resize(wide);
    redraw(cx);
}

/// The connection is lost while the keyboard is on the file list. An ended terminal
/// takes it, so Enter and Tab reach the way back; one that reconnects by itself does not,
/// so nothing is typed into the shell it comes back with. Ends connected.
fn a_lost_connection_leaves_the_keyboard_a_way_back(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    drawer: bool,
    automatic: bool,
) {
    let why = format!("drawer: {drawer}, automatic: {automatic}");
    let on_terminal = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            let pane = view.read(app).pane_of(id).cloned();
            pane.is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
        })
    };
    let come_back = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                view.script_remote_attempt(vec![shellune_ssh::RemoteEvent::Connected], cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, app| view.update(app, |view, cx| view.pump_remote_once(cx)));
        cx.run_until_parked();
        redraw(cx);
        cx.update(|_, app| view.read(app).pane_of(id).expect("a new terminal").clone())
    };
    let set_automatic = |cx: &mut VisualTestContext, enabled: bool| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                let config = shellune_core::AutoReconnectConfig {
                    enabled,
                    max_attempts: 4,
                    initial_delay_secs: 3,
                    max_delay_secs: 30,
                };
                view.set_auto_reconnect_for_test(config, cx);
            })
        });
    };
    let lose = |cx: &mut VisualTestContext| {
        if cx.debug_bounds("drawer.close").is_some() {
            click(cx, "drawer.close");
            redraw(cx);
        }
        open_files(cx, view, id);
        if drawer != cx.debug_bounds("drawer.files.body").is_some() {
            click(cx, "files.dock.toggle");
            redraw(cx);
        }
        click(cx, "files.row.1");
        press_key(cx, "tab");
        lose_pane_with(view, cx, id, "connection reset");
        redraw(cx);
        assert!(cx.debug_bounds("files.panel").is_none(), "{why}");
    };
    set_automatic(cx, automatic);
    lose(cx);
    if automatic {
        assert!(cx.debug_bounds("terminal.auto_reconnect").is_some());
        assert!(cx.debug_bounds("terminal.failure.enter").is_none());
        assert!(!on_terminal(cx), "{why}");
        press_key(cx, "enter");
        assert!(cx.debug_bounds("terminal.auto_reconnect").is_some());
        for _ in 0..4 {
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
        }
        let pane = come_back(cx);
        assert!(!on_terminal(cx), "{why}");
        let sent = sent_bytes(&pane, cx);
        press_key(cx, "up");
        press_key(cx, "enter");
        assert_eq!(sent_bytes(&pane, cx), sent, "{why}");

        // Giving the automatic reconnect up leaves an ended terminal like any other.
        lose(cx);
        assert!(!on_terminal(cx), "{why}");
        cx.update(|_, app| {
            view.update(app, |view, cx| view.cancel_auto_reconnect_for_test(id, cx))
        });
        redraw(cx);
        redraw(cx);
    }
    assert!(on_terminal(cx), "{why}");
    assert!(cx.debug_bounds("terminal.failure.enter").is_some(), "{why}");
    press_key(cx, "tab");
    assert!(!on_terminal(cx), "Tab goes to the banner, {why}");
    press_key(cx, "shift-tab");
    assert!(on_terminal(cx), "{why}");
    press_key(cx, "enter");
    assert!(
        cx.debug_bounds("terminal.failure").is_none(),
        "Enter reconnects, {why}"
    );
    come_back(cx);
    set_automatic(cx, false);
}
