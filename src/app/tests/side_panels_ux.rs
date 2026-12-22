//! The AI and Notes panels' short heads, the notes' filters behind one button, the saved
//! state of a note, and the way through all of it from the keyboard (R7, R9).

use super::*;
use crate::app::notes::{NotesFilter, NotesSort};
use shellune_core::{GroupPath, HostId, NoteScope};

/// A window at `window`'s size with a host in a group, a local terminal and four notes:
/// global, on the host, on the group and on a host that is gone.
fn panel_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    window: Size<Pixels>,
    locale: Locale,
    zoom: Zoom,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", Some("prod"))],
    );
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
    workspace.set_zoom(zoom);
    workspace.select(Destination::Hosts);
    let store = HostStore::at(dir.path());
    let trust = TrustStore::at(dir.path());
    let (view, vcx) = cx.add_window_view(move |_window, cx| {
        ShelluneView::with_store_and_trust(cx, workspace, store, trust)
    });
    vcx.simulate_resize(window);
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    vcx.run_until_parked();
    redraw(vcx);
    let id = vcx.update(|window, app| {
        view.update(app, |view, cx| {
            let host = view.book_for_test().hosts()[0].id();
            for (title, tag, scope) in [
                ("Everywhere", "ops", NoteScope::Global),
                ("On web", "nginx", NoteScope::Host { host_id: host }),
                (
                    "On prod",
                    "deploy",
                    NoteScope::Group {
                        group_path: GroupPath::parse("prod").expect("group"),
                    },
                ),
                (
                    "Orphan",
                    "ops",
                    NoteScope::Host {
                        host_id: HostId::new(),
                    },
                ),
            ] {
                view.notes_create_for_test(title, vec![tag.to_owned()], scope, "Run `uptime`.", cx)
                    .expect("note created");
            }
            view.attach_local_session_for_test(b"$ ", Some(window), cx)
        })
    });
    vcx.run_until_parked();
    redraw(vcx);
    show_remote_terminal(vcx, &view, id);
    redraw(vcx);
    (view, vcx)
}

fn design() -> Size<Pixels> {
    size(px(1120.0), px(720.0))
}

fn open_notes(vcx: &mut VisualTestContext) {
    vcx.dispatch_action(crate::app::keymap::NotesTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
}

fn open_ai(vcx: &mut VisualTestContext) {
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
}

/// A key pressed and let go, as a keyboard does it.
fn stroke(vcx: &mut VisualTestContext, key: &str) {
    press_key(vcx, key);
    redraw(vcx);
    let keystroke = gpui::Keystroke::parse(key).expect("a key");
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    vcx.run_until_parked();
    redraw(vcx);
}

fn drawn(vcx: &mut VisualTestContext, selector: &'static str) -> bool {
    vcx.debug_bounds(selector).is_some()
}

fn scope(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> NotesFilter {
    vcx.update(|_window, app| view.read(app).notes_scope_filter_for_test())
}

fn picker_open(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).picker_open_for_test())
}

fn shown(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> usize {
    vcx.update(|_window, app| view.read(app).notes_visible_ids_for_test())
        .len()
}

/// The side panel's list starts with the search, the filter and New note alone. The
/// filters open on demand with every scope, group, host, tag and order; put away, the
/// button and a line under it say what still narrows the list, and clear it (R7).
#[gpui::test]
async fn the_notes_filters_wait_behind_one_button(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-filters");
    let (view, vcx) = panel_window(cx, &dir, design(), Locale::English, Zoom::Regular);
    open_notes(vcx);
    let row = bounds_of(vcx, "notes.search");
    for selector in ["notes.side.filter", "notes.new"] {
        let button = bounds_of(vcx, selector);
        assert!(
            (button.center().y - row.center().y).abs() < px(1.0),
            "{selector} is on the search's row"
        );
    }
    for selector in [
        "notes.filters",
        "notes.import",
        "notes.filter.sort.trigger",
        "notes.side.focus_reading",
        "notes.side.filter_summary",
    ] {
        assert!(!drawn(vcx, selector), "{selector} is not on the first row");
    }

    click(vcx, "notes.side.filter");
    for selector in [
        "notes.filters",
        "notes.filter.session",
        "notes.filter.all",
        "notes.filter.global",
        "notes.import",
    ] {
        assert!(drawn(vcx, selector), "{selector} is in the filters");
    }
    click(vcx, "notes.filter.combined.trigger");
    for selector in [
        "notes.filter.dangling",
        "notes.filter.group.0",
        "notes.filter.host.0",
        "notes.tag.0",
    ] {
        assert!(drawn(vcx, selector), "{selector} is a choice");
    }
    click(vcx, "notes.filter.group.0");
    assert!(matches!(scope(vcx, &view), NotesFilter::Group(_)));
    assert_eq!(shown(vcx, &view), 1);
    click(vcx, "notes.filter.sort.trigger");
    click(vcx, "notes.sort.title");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_sort_for_test()),
        NotesSort::Title
    );

    // Put away, the filter goes on and says so.
    click(vcx, "notes.side.filter");
    assert!(!vcx.update(|_window, app| view.read(app).notes_filters_open_for_test()));
    assert!(drawn(vcx, "notes.side.filter_summary"));
    assert_eq!(shown(vcx, &view), 1);

    // Neither the AI tab, the full screen nor the search touches it.
    click(vcx, "notes.side.switch_ai");
    click(vcx, "ai.side.switch_notes");
    assert!(drawn(vcx, "notes.side.filter_summary"));
    click(vcx, "notes.side.expand");
    redraw(vcx);
    assert!(matches!(scope(vcx, &view), NotesFilter::Group(_)));
    assert!(drawn(vcx, "notes.filter.clear_all"));
    click(vcx, "notes.fullscreen.dock");
    redraw(vcx);
    vcx.update(|_window, app| {
        view.update(app, |view, cx| view.notes_search_for_test("prod", cx));
    });
    vcx.run_until_parked();
    redraw(vcx);
    // Docking opened the selected note; the list is one step back.
    click(vcx, "notes.detail.back");
    redraw(vcx);
    click(vcx, "notes.side.filter_clear");
    assert_eq!(scope(vcx, &view), NotesFilter::Session);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_search_text_for_test(app))
            .as_deref(),
        Some("prod"),
        "the search has its own way to clear"
    );
}

/// Under the editor stands whether the note is on disk: a new one is not, an opened one
/// is, an edit is not until undone, and a failed save is not and says why (R7).
#[gpui::test]
async fn the_editor_says_whether_the_note_is_saved(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-saved");
    let (view, vcx) = panel_window(cx, &dir, design(), Locale::English, Zoom::Regular);
    // A selector stays known after its element is gone, so the state is read from the view
    // and its label is looked for where it is first due.
    let saved = |vcx: &mut VisualTestContext| {
        redraw(vcx);
        vcx.update(|_window, app| view.read(app).notes_editor_saved_for_test(app))
    };
    let set_body = |vcx: &mut VisualTestContext, text: &str| {
        vcx.update(|_window, app| {
            view.update(app, |view, cx| {
                view.notes_set_editor_body_for_test(text, cx)
            });
        });
        vcx.run_until_parked();
    };
    open_notes(vcx);
    click(vcx, "notes.new");
    assert_eq!(saved(vcx), Some(false), "a new note is not on disk");
    assert!(drawn(vcx, "notes.editor.unsaved") && !drawn(vcx, "notes.editor.saved"));
    click(vcx, "notes.editor.cancel");

    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    assert_eq!(saved(vcx), Some(true));
    assert!(drawn(vcx, "notes.editor.saved"));
    set_body(vcx, "Run `df -h`.");
    assert_eq!(saved(vcx), Some(false));
    set_body(vcx, "Run `uptime`.");
    assert_eq!(saved(vcx), Some(true), "undone, it is what is on disk");

    // A directory in the file's place: the save fails, the draft stays.
    let file = dir.path().join("notes.json");
    let kept = std::fs::read(&file).expect("notes.json");
    std::fs::remove_file(&file).expect("moved away");
    std::fs::create_dir(&file).expect("a directory in its place");
    set_body(vcx, "Run `df -h`.");
    click(vcx, "notes.editor.save");
    assert_eq!(saved(vcx), Some(false));
    assert!(drawn(vcx, "notes.editor.problem"), "the reason is given");
    assert!(
        !drawn(vcx, "notes.write_error"),
        "and given once, beside Save"
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_editor_body_for_test(app))
            .as_deref(),
        Some("Run `df -h`.")
    );

    std::fs::remove_dir(&file).expect("removed");
    std::fs::write(&file, kept).expect("put back");
    click(vcx, "notes.editor.save");
    assert_eq!(saved(vcx), None, "saved, the note opens for reading");
    click(vcx, "notes.detail.edit");
    assert_eq!(saved(vcx), Some(true));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_editor_body_for_test(app))
            .as_deref(),
        Some("Run `df -h`.")
    );
}

/// Notes that cannot be read say so and are read again on request; the file is left as
/// it was found (R7).
#[gpui::test]
async fn notes_that_cannot_be_read_are_read_again_on_request(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-read");
    let file = dir.path().join("notes.json");
    std::fs::write(&file, b"{ not json").expect("a broken file");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    click(vcx, "nav.notes");
    redraw(vcx);
    assert!(drawn(vcx, "notes.read_error"));
    click(vcx, "notes.read_error.retry");
    redraw(vcx);
    let problem = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_read_problem_for_test().is_some())
    };
    assert!(problem(vcx), "still broken");
    assert_eq!(std::fs::read(&file).expect("the file"), b"{ not json");
    std::fs::remove_file(&file).expect("removed");
    click(vcx, "notes.read_error.retry");
    redraw(vcx);
    assert!(!problem(vcx));
    click(vcx, "notes.empty.new");
    assert!(vcx.update(|_window, app| view.read(app).notes_editor_open_for_test()));
}

/// Every control the notes put behind a button is reached and pressed without a pointer,
/// and Enter on a button does not open the selected note (R9).
#[gpui::test]
async fn the_notes_panel_works_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-keys");
    let (view, vcx) = panel_window(cx, &dir, design(), Locale::English, Zoom::Regular);
    open_notes(vcx);
    // From the list: the filter button, then into the filters it opened.
    stroke(vcx, "tab");
    stroke(vcx, "enter");
    assert!(drawn(vcx, "notes.filters"));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_side_detail_for_test()),
        None,
        "Enter pressed the button, not the selected note"
    );
    stroke(vcx, "tab"); // New note
    stroke(vcx, "tab"); // Session
    stroke(vcx, "tab"); // All
    stroke(vcx, "space");
    assert_eq!(scope(vcx, &view), NotesFilter::All);
    assert_eq!(shown(vcx, &view), 4);
    stroke(vcx, "tab"); // Global
    stroke(vcx, "tab"); // The drop-down
    stroke(vcx, "enter");
    assert!(picker_open(vcx, &view), "letting go of Enter keeps it open");
    stroke(vcx, "enter");
    assert!(
        !picker_open(vcx, &view),
        "the Enter that took a choice does not open the list again"
    );
    assert_eq!(scope(vcx, &view), NotesFilter::Dangling);
    // Past the last control the list has the keyboard again.
    for _ in 0..4 {
        stroke(vcx, "tab");
    }
    stroke(vcx, "enter");
    assert!(
        vcx.update(|_window, app| view.read(app).notes_side_detail_for_test())
            .is_some(),
        "Enter on the list opens its note"
    );
    // On the note's page the first control in its head is Back.
    stroke(vcx, "tab");
    stroke(vcx, "enter");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_side_detail_for_test()),
        None
    );
    // Backwards from the list: Close, then Expand.
    stroke(vcx, "shift-tab");
    stroke(vcx, "shift-tab");
    stroke(vcx, "enter");
    assert_eq!(destination_of(&view, vcx), Destination::Notes);
}

/// The AI's head keeps the conversation, New, More and the way out; the rest is in More,
/// reached from the composer without a pointer, and a click leaves the keyboard in the
/// composer (R7, R9).
#[gpui::test]
async fn the_ai_head_is_short_and_works_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-ai-head");
    let (view, vcx) = panel_window(cx, &dir, design(), Locale::English, Zoom::Regular);
    open_ai(vcx);
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let conversation = view.ai_conversation_id_for_test();
            view.ai_push_history_for_test(
                &conversation,
                shellune_storage::AiMessageRole::User,
                "why is it slow",
                cx,
            );
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    let composing = |vcx: &mut VisualTestContext| {
        vcx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app))
    };
    let send_on_enter = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).ai_send_on_enter_for_test())
    };
    assert!(composing(vcx));
    click(vcx, "ai.more");
    for selector in [
        "ai.more.find",
        "ai.export.markdown",
        "ai.export.note",
        "ai.thread.rename",
        "ai.thread.delete",
        "ai.clear_chat",
        "ai.more.send_on_enter",
        "ai.more.settings",
    ] {
        assert!(drawn(vcx, selector), "{selector} is in More");
    }
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(
        composing(vcx),
        "a click on More leaves the composer the keyboard"
    );

    // Composer, transcript, More.
    stroke(vcx, "shift-tab");
    stroke(vcx, "shift-tab");
    stroke(vcx, "enter");
    assert!(picker_open(vcx, &view));
    let before = send_on_enter(vcx);
    for _ in 0..6 {
        stroke(vcx, "down");
    }
    stroke(vcx, "enter");
    assert!(!picker_open(vcx, &view));
    assert_ne!(send_on_enter(vcx), before);
    // Past the head's last control is the composer.
    stroke(vcx, "tab");
    assert!(composing(vcx));

    click(vcx, "ai.side.expand");
    redraw(vcx);
    assert!(!drawn(vcx, "ai.fullscreen.find"));
    let more = bounds_of(vcx, "ai.more");
    let dock = bounds_of(vcx, "ai.fullscreen.dock");
    assert!(more.right() <= dock.left(), "the way back is last");
    stroke(vcx, "shift-tab");
    stroke(vcx, "shift-tab");
    stroke(vcx, "enter");
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(drawn(vcx, "ai.side_panel"));
}

/// The heads and first rows fit the panel at its least and usual widths, beside the
/// terminal and in full screen, in both languages at every text size (R7, R9).
#[gpui::test]
async fn the_panels_first_rows_fit_every_width_language_and_text_size(cx: &mut TestAppContext) {
    fn fits(vcx: &mut VisualTestContext, outer: &'static str, row: &[&'static str], what: &str) {
        let outer_bounds = bounds_of(vcx, outer);
        let mut last: Option<gpui::Bounds<Pixels>> = None;
        for selector in row {
            let bounds = bounds_of(vcx, selector);
            assert!(bounds.size.width > px(0.0), "{what}: {selector} is empty");
            assert_inside_bounds(bounds, outer_bounds, &format!("{what}: {selector}"));
            if let Some(last) = last {
                assert!(
                    last.right() <= bounds.left() + px(0.5),
                    "{what}: {selector} overlaps what is before it"
                );
            }
            last = Some(bounds);
        }
    }
    for window in [size(px(720.0), px(480.0)), design()] {
        for locale in [Locale::English, Locale::Chinese] {
            for zoom in Zoom::ALL {
                let what = format!("{window:?} {locale:?} {zoom:?}");
                let dir = TempDir::new("side-fit");
                let (view, vcx) = panel_window(cx, &dir, window, locale, zoom);
                vcx.update(|_window, app| {
                    view.update(app, |view, cx| view.set_side_panel_width_for_test(1.0, cx));
                });
                open_notes(vcx);
                let head = [
                    "side_panel.segmented",
                    "notes.side.expand",
                    "notes.side.close",
                ];
                let first = ["notes.search", "notes.side.filter", "notes.new"];
                fits(vcx, "notes.side_panel", &head, &what);
                fits(vcx, "notes.side_panel", &first, &what);
                click(vcx, "notes.side.filter");
                redraw(vcx);
                fits(
                    vcx,
                    "notes.side_panel",
                    &[
                        "notes.filter.session",
                        "notes.filter.all",
                        "notes.filter.global",
                        "notes.filter.combined.trigger",
                        "notes.import",
                        "notes.filter.sort.trigger",
                    ],
                    &what,
                );
                click(vcx, "notes.new");
                redraw(vcx);
                fits(vcx, "notes.side_panel", &["notes.editor.unsaved"], &what);
                fits(
                    vcx,
                    "notes.side_panel",
                    &["notes.editor.cancel", "notes.editor.save"],
                    &what,
                );
                click(vcx, "notes.editor.cancel");
                redraw(vcx);
                click(vcx, "notes.side.switch_ai");
                redraw(vcx);
                fits(
                    vcx,
                    "ai.side_panel",
                    &["side_panel.segmented", "ai.side.expand", "ai.side.close"],
                    &what,
                );
                let bar = ["ai.thread.trigger", "ai.thread.new", "ai.more"];
                fits(vcx, "ai.side_panel", &bar, &what);
                click(vcx, "ai.side.expand");
                redraw(vcx);
                fits(
                    vcx,
                    "ai.fullscreen",
                    &["ai.more", "ai.fullscreen.dock"],
                    &what,
                );
                vcx.dispatch_action(crate::app::keymap::GoToNotes);
                vcx.run_until_parked();
                redraw(vcx);
                fits(
                    vcx,
                    "notes.fullscreen",
                    &["notes.search", "notes.new", "notes.bulk.menu"],
                    &what,
                );
                if drawn(vcx, "notes.fullscreen.nav_toggle") {
                    fits(
                        vcx,
                        "notes.fullscreen",
                        &["notes.search", "notes.fullscreen.nav_toggle", "notes.new"],
                        &what,
                    );
                }
                fits(vcx, "notes.fullscreen", &["notes.fullscreen.dock"], &what);
                close_test_windows(cx);
            }
        }
    }
}
