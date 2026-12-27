//! The AI and Notes panels' short heads, the notes' filters behind one button, the saved
//! state of a note, and the way through all of it from the keyboard (R7, R9).

use super::*;
use crate::app::notes::{NoteEditorMode, NotesFilter, NotesSort};
use shellune_core::{GroupPath, HostId, NoteScope};

/// A window at `window`'s size with a host in a group, a local terminal and four notes:
/// global, on the host, on the group and on a host that is gone.
fn panel_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    window: Size<Pixels>,
    locale: Locale,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext) {
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", Some("prod"))],
    );
    let mut workspace = Workspace::new();
    workspace.set_locale(locale);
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

/// The side panel's list starts with the search and the filter alone. The
/// filters open on demand with every scope, group, host, tag and order; put away, the
/// button and a line under it say what still narrows the list, and clear it (R7).
#[gpui::test]
async fn the_notes_filters_wait_behind_one_button(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-filters");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    open_notes(vcx);
    let row = bounds_of(vcx, "notes.search");
    let button = bounds_of(vcx, "notes.side.filter");
    assert!(
        (button.center().y - row.center().y).abs() < px(1.0),
        "the filter is on the search's row"
    );
    for selector in [
        "notes.filters",
        "notes.filter.sort.trigger",
        "notes.side.focus_reading",
        "notes.side.filter_summary",
    ] {
        assert!(!drawn(vcx, selector), "{selector} is not on the first row");
    }

    // A row is a title and a time over one line of the body; only the note whose host is
    // gone carries a mark (R6).
    click(vcx, "notes.side.filter");
    click(vcx, "notes.filter.all");
    redraw(vcx);
    let ids = vcx.update(|_window, app| view.read(app).notes_visible_ids_for_test());
    assert_eq!(ids.len(), 4);
    for (selector, id) in [
        "notes.row.0.dangling",
        "notes.row.1.dangling",
        "notes.row.2.dangling",
        "notes.row.3.dangling",
    ]
    .into_iter()
    .zip(ids)
    {
        let dangling = vcx.update(|_window, app| view.read(app).note_is_dangling_for_test(id));
        assert_eq!(drawn(vcx, selector), dangling, "{selector}");
    }
    click(vcx, "notes.filter.session");
    click(vcx, "notes.side.filter");

    // What works on the library is in the head's menu.
    click(vcx, "notes.side.more");
    for selector in [
        "notes.bulk.import",
        "notes.bulk.export_visible",
        "notes.bulk.templates",
    ] {
        assert!(drawn(vcx, selector), "{selector} is in the menu");
    }
    press_key(vcx, "escape");
    redraw(vcx);
    assert!(
        list_has_keys(vcx, &view),
        "the closed menu leaves the list the keys"
    );

    click(vcx, "notes.side.filter");
    for selector in [
        "notes.filters",
        "notes.filter.session",
        "notes.filter.all",
        "notes.filter.global",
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

    // Neither the AI, the full screen nor the search touches it. From the bar's icons or
    // the shortcuts, the panel that takes the other's place takes the keyboard with it, so
    // nothing is typed into the terminal; an unsent question waits (R6).
    let session = vcx
        .update(|_window, app| view.read(app).active_session())
        .expect("a session");
    let sent = snippet_sent(vcx, &view, session);
    click(vcx, "session.sidebar.ai");
    redraw(vcx);
    type_here(vcx, "unsent question");
    click(vcx, "session.sidebar.notes");
    redraw(vcx);
    assert!(drawn(vcx, "notes.side.filter_summary"));
    assert!(
        list_has_keys(vcx, &view),
        "the notes took the composer's keys"
    );
    stroke(vcx, "x");
    stroke(vcx, "secondary-shift-i");
    assert!(vcx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("unsent question")
    );
    stroke(vcx, "secondary-shift-n");
    assert!(list_has_keys(vcx, &view));
    assert_eq!(snippet_sent(vcx, &view, session), sent);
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
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    // Check the editor's actual saved state as well as the visible label.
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

/// The first note opened in the side panel's editor, with its id.
fn edit_first_note(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) -> shellune_core::NoteId {
    open_notes(vcx);
    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    redraw(vcx);
    vcx.update(|_window, app| view.read(app).notes_side_detail_for_test())
        .expect("the open note")
}

fn editor_saved(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<bool> {
    redraw(vcx);
    vcx.update(|_window, app| view.read(app).notes_editor_saved_for_test(app))
}

fn editor_body(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> String {
    vcx.update(|_window, app| view.read(app).notes_editor_body_for_test(app))
        .expect("an open editor")
}

fn type_body(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>, text: &str) {
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_set_editor_body_for_test(text, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
}

fn append_from_ai(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: shellune_core::NoteId,
    text: &str,
) {
    vcx.update(|_window, app| {
        view.update(app, |view, cx| view.append_ai_reply_to_note(id, text, cx))
    })
    .expect("appended");
    vcx.run_until_parked();
    redraw(vcx);
}

/// The bodies in `notes.json` as another reader finds them.
fn stored_body(dir: &TempDir, id: shellune_core::NoteId) -> Option<String> {
    shellune_storage::NoteStore::at(dir.path())
        .load()
        .expect("notes.json")
        .get(id)
        .map(|note| note.body().to_owned())
}

/// Changes `notes.json` behind the window and has it read the stores again, as a sync,
/// an import or another window does.
fn change_elsewhere(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    dir: &TempDir,
    change: impl FnOnce(&mut shellune_core::NoteBook),
) {
    let store = shellune_storage::NoteStore::at(dir.path());
    let mut book = store.load().expect("notes.json");
    change(&mut book);
    store.save(&book).expect("saved");
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.apply_hub_broadcast(crate::app::hub::HubBroadcast::Stores, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
}

/// An AI reply appended to the note open in the editor: an unchanged draft takes it, an
/// edited one stays unsaved and its save asks which version to keep (R7).
#[gpui::test]
async fn a_note_the_ai_adds_to_is_never_overwritten_unasked(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-append");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    assert_eq!(editor_saved(vcx, &view), Some(true));

    append_from_ai(vcx, &view, id, "ADDED");
    assert!(editor_body(vcx, &view).contains("ADDED"), "taken as it is");
    assert_eq!(editor_saved(vcx, &view), Some(true));
    assert!(!drawn(vcx, "notes.editor.changed_elsewhere"));

    type_body(vcx, &view, "mine");
    append_from_ai(vcx, &view, id, "SECOND");
    assert_eq!(editor_body(vcx, &view), "mine", "the draft is kept");
    assert_eq!(editor_saved(vcx, &view), Some(false));
    assert!(drawn(vcx, "notes.editor.changed_elsewhere"));

    // Save asks; asked again it still only asks; Escape and Keep editing change nothing.
    let holds_theirs = || stored_body(&dir, id).expect("the note").contains("SECOND");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    assert!(drawn(vcx, "notes.overwrite_confirm_bar"));
    press_key(vcx, "secondary-s");
    redraw(vcx);
    assert!(holds_theirs());
    press_key(vcx, "escape");
    redraw(vcx);
    assert_eq!(editor_body(vcx, &view), "mine");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    click(vcx, "notes.overwrite.keep");
    redraw(vcx);
    assert_eq!(editor_body(vcx, &view), "mine");
    assert!(holds_theirs());

    // The other version is loaded on request, and is what is saved.
    click(vcx, "notes.editor.save");
    redraw(vcx);
    click(vcx, "notes.overwrite.load");
    redraw(vcx);
    assert!(editor_body(vcx, &view).contains("SECOND"));
    assert_eq!(editor_saved(vcx, &view), Some(true));

    // Or replaced, once that was chosen.
    type_body(vcx, &view, "mine again");
    append_from_ai(vcx, &view, id, "THIRD");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    click(vcx, "notes.overwrite.confirm");
    assert_eq!(editor_saved(vcx, &view), None, "saved and left");
    assert_eq!(stored_body(&dir, id).as_deref(), Some("mine again"));
}

/// Whether the note editor's title, tags or body has the keyboard, by its place.
fn editing_field(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<usize> {
    vcx.update(|window, app| {
        view.read(app)
            .notes_editor_focused_field_for_test(window, app)
    })
}

/// The question which version of a note to keep, asked and answered without a pointer:
/// it takes the keyboard on Keep editing, Tab stays on its buttons, no key reaches the
/// draft, and the field that was being edited has the keyboard again (R9).
#[gpui::test]
async fn the_overwrite_question_is_answered_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-question-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    for fullscreen in [false, true] {
        let what = if fullscreen {
            "full screen"
        } else {
            "side panel"
        };
        if fullscreen {
            click(vcx, "notes.detail.edit");
            redraw(vcx);
            click(vcx, "notes.side.expand");
            redraw(vcx);
            assert_eq!(destination_of(&view, vcx), Destination::Notes);
        }
        let asked = |vcx: &mut VisualTestContext| {
            redraw(vcx);
            vcx.update(|_window, app| view.read(app).notes_asks_overwrite_for_test())
        };
        let ask = |vcx: &mut VisualTestContext, keys: &str| {
            press_key(vcx, keys);
            assert!(asked(vcx), "{what}: {keys} asks");
            assert_eq!(editing_field(vcx, &view), None, "{what}: off the draft");
        };
        let focus_body = |vcx: &mut VisualTestContext| {
            vcx.update(|window, app| {
                view.update(app, |view, cx| {
                    view.focus_notes_editor_body_for_test(window, cx);
                });
            });
            redraw(vcx);
        };
        let mine = format!("mine {what}");
        let theirs = format!("THEIRS {what}");
        type_body(vcx, &view, &mine);
        append_from_ai(vcx, &view, id, &theirs);
        focus_body(vcx);

        // Keep editing has the keyboard. Letting go of the keys that asked, a letter, or
        // an Enter still held from before answers nothing.
        ask(vcx, "secondary-enter");
        let enter = gpui::Keystroke::parse("enter").expect("a key");
        vcx.simulate_event(gpui::KeyDownEvent {
            keystroke: enter.clone(),
            is_held: true,
        });
        vcx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
        for key in ["x", "backspace", "down"] {
            stroke(vcx, key);
        }
        assert!(asked(vcx), "{what}: still asked");
        // Round the three buttons, both ways.
        for key in ["tab", "tab", "tab", "shift-tab", "shift-tab", "shift-tab"] {
            stroke(vcx, key);
            assert!(asked(vcx) && editing_field(vcx, &view).is_none(), "{what}");
        }
        stroke(vcx, "enter");
        assert!(!asked(vcx), "{what}: Enter on Keep editing");
        assert_eq!(editing_field(vcx, &view), Some(2), "{what}: the body again");
        assert_eq!(editor_body(vcx, &view), mine);

        // Escape is Keep editing, and goes back to whichever field it was.
        for field in [2, 0, 1] {
            if field != 2 {
                stroke(vcx, if field == 0 { "shift-tab" } else { "tab" });
                if field == 0 {
                    stroke(vcx, "shift-tab");
                }
            }
            assert_eq!(editing_field(vcx, &view), Some(field), "{what}");
            ask(vcx, "secondary-s");
            stroke(vcx, "escape");
            assert!(!asked(vcx));
            assert_eq!(editing_field(vcx, &view), Some(field), "{what}");
        }
        assert_eq!(editor_body(vcx, &view), mine);
        assert!(stored_body(&dir, id).expect("stored").contains(&theirs));

        // Space on Load latest, one step back.
        focus_body(vcx);
        ask(vcx, "secondary-s");
        stroke(vcx, "shift-tab");
        stroke(vcx, "space");
        assert!(!asked(vcx));
        assert!(editor_body(vcx, &view).ends_with(&theirs), "{what}: theirs");
        assert_eq!(editing_field(vcx, &view), Some(2), "{what}");
        assert_eq!(editor_saved(vcx, &view), Some(true));

        // Keep mine, one step on, saves and leaves as every save does.
        type_body(vcx, &view, &mine);
        append_from_ai(vcx, &view, id, "AGAIN");
        focus_body(vcx);
        ask(vcx, "secondary-s");
        stroke(vcx, "tab");
        stroke(vcx, "enter");
        assert_eq!(editor_saved(vcx, &view), None, "{what}: saved and left");
        assert_eq!(stored_body(&dir, id).as_deref(), Some(mine.as_str()));
    }
}

/// Gives the keyboard to the editor's body.
fn focus_body(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_notes_editor_body_for_test(window, cx);
        });
    });
    redraw(vcx);
}

/// Gives the keyboard to the editor's title.
fn focus_title(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_notes_editor_title_for_test(window, cx);
        });
    });
    redraw(vcx);
}

fn panel_drawn(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).notes_side_panel_drawn_for_test())
}

fn finding(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).notes_find_open_for_test())
}

fn dialog_open(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).tool_for_test().is_some())
}

fn leaving(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) -> Option<crate::app::notes::LeaveEditor> {
    redraw(vcx);
    vcx.update(|_window, app| view.read(app).notes_leave_question_for_test())
}

fn list_has_keys(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|window, app| view.read(app).notes_list_focused_for_test(window))
}

fn terminal_has_keys(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|window, app| {
        let view = view.read(app);
        view.active_session()
            .and_then(|id| view.pane_for_test(id))
            .is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
    })
}

/// The question before a draft is dropped, answered without a pointer beside the
/// terminal, in full screen and in the notes dialog: it takes the keyboard on Keep
/// editing, no key reaches the draft, and Discard goes on to the list, or from full
/// screen to the terminal that Escape was leading to (R8, R9).
#[gpui::test]
async fn the_leave_question_is_answered_from_the_keyboard(cx: &mut TestAppContext) {
    use crate::app::notes::LeaveEditor;

    let dir = TempDir::new("side-notes-leave-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    for surface in ["side panel", "full screen", "dialog"] {
        match surface {
            "full screen" => {
                click(vcx, "notes.detail.edit");
                redraw(vcx);
                click(vcx, "notes.side.expand");
                redraw(vcx);
                assert_eq!(destination_of(&view, vcx), Destination::Notes);
            }
            "dialog" => {
                click(vcx, "nav.hosts");
                vcx.update(|_window, app| {
                    view.update(app, |view, cx| view.open_notes_dialog_for_test(cx));
                });
                vcx.run_until_parked();
                redraw(vcx);
                assert!(dialog_open(vcx, &view));
                click(vcx, "notes.detail.edit");
                redraw(vcx);
            }
            _ => {}
        }
        let to = if surface == "full screen" {
            LeaveEditor::ToTerminal
        } else {
            LeaveEditor::ToList
        };
        type_body(vcx, &view, "mine");
        focus_body(vcx, &view);

        // Neither letters nor an Enter still held answer or reach the draft, and Tab
        // stays within the question's buttons.
        stroke(vcx, "escape");
        assert_eq!(leaving(vcx, &view), Some(to.clone()), "{surface}");
        let enter = gpui::Keystroke::parse("enter").expect("a key");
        vcx.simulate_event(gpui::KeyDownEvent {
            keystroke: enter.clone(),
            is_held: true,
        });
        vcx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
        for key in ["x", "backspace", "tab", "tab", "shift-tab", "shift-tab"] {
            stroke(vcx, key);
            assert_eq!(editing_field(vcx, &view), None, "{surface}: {key}");
            assert_eq!(leaving(vcx, &view), Some(to.clone()), "{surface}: {key}");
        }
        for key in ["enter", "space", "escape"] {
            if leaving(vcx, &view).is_none() {
                stroke(vcx, "escape");
            }
            assert!(leaving(vcx, &view).is_some());
            stroke(vcx, key);
            assert_eq!(leaving(vcx, &view), None, "{surface}: {key} keeps");
            assert_eq!(editing_field(vcx, &view), Some(2), "{surface}: {key}");
            assert_eq!(editor_body(vcx, &view), "mine", "{surface}: {key}");
        }

        // With the find bar open the question is still what Escape answers first.
        if surface != "dialog" {
            press_key(vcx, "secondary-f");
            redraw(vcx);
            assert!(finding(vcx, &view), "{surface}");
            click(vcx, "notes.editor.cancel");
            assert_eq!(leaving(vcx, &view), Some(LeaveEditor::ToList));
            assert_eq!(editing_field(vcx, &view), None);
            stroke(vcx, "escape");
            assert_eq!(leaving(vcx, &view), None, "{surface}");
            assert!(finding(vcx, &view), "{surface}: still open");
            assert_eq!(editing_field(vcx, &view), Some(2), "{surface}");
            stroke(vcx, "escape");
            assert!(!finding(vcx, &view), "{surface}");
        }

        stroke(vcx, "escape");
        stroke(vcx, "tab");
        stroke(vcx, "enter");
        assert_eq!(editor_saved(vcx, &view), None, "{surface}: discarded");
        assert_eq!(stored_body(&dir, id).as_deref(), Some("Run `uptime`."));
        match surface {
            "full screen" => {
                assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
                assert!(panel_drawn(vcx, &view));
                assert!(terminal_has_keys(vcx, &view));
            }
            _ => assert!(list_has_keys(vcx, &view), "{surface}"),
        }
        if surface == "dialog" {
            stroke(vcx, "escape");
            assert!(!dialog_open(vcx, &view), "then Escape closes the dialog");
        }
    }
}

fn preview_has_keys(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|window, app| {
        view.read(app)
            .notes_preview_focus_for_test()
            .is_focused(window)
    })
}

fn mode(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<NoteEditorMode> {
    vcx.update(|_window, app| view.read(app).notes_editor_mode_for_test())
}

/// Switching the draft between writing and preview, by the pointer and by the shortcut:
/// the keyboard stays in the editor, so nothing typed goes to the terminal beside it,
/// and it is back in the text when the text is back (R9).
#[gpui::test]
async fn switching_to_the_preview_keeps_the_keyboard_in_the_note(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-mode-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    edit_first_note(vcx, &view);
    type_body(vcx, &view, "mine");

    for by_pointer in [true, false] {
        let switch = |vcx: &mut VisualTestContext, to: &'static str| {
            if by_pointer {
                click(vcx, to);
            } else {
                vcx.dispatch_action(crate::app::keymap::NotesTogglePreview);
            }
            vcx.run_until_parked();
            redraw(vcx);
        };
        focus_body(vcx, &view);
        for round in 0..2 {
            let what = format!("pointer {by_pointer}, round {round}");
            switch(vcx, "notes.editor.mode.preview");
            assert_eq!(mode(vcx, &view), Some(NoteEditorMode::Preview), "{what}");
            assert!(preview_has_keys(vcx, &view), "{what}");
            for key in ["x", "enter", "down"] {
                stroke(vcx, key);
                assert!(!terminal_has_keys(vcx, &view), "{what}: {key}");
                assert!(preview_has_keys(vcx, &view), "{what}: {key}");
            }
            assert_eq!(editor_body(vcx, &view), "mine", "{what}");

            switch(vcx, "notes.editor.mode.edit");
            assert_eq!(mode(vcx, &view), Some(NoteEditorMode::Edit), "{what}");
            assert_eq!(editing_field(vcx, &view), Some(2), "{what}");
        }
        // The title is on screen either way and keeps the keyboard.
        focus_title(vcx, &view);
        assert_eq!(editing_field(vcx, &view), Some(0));
        switch(vcx, "notes.editor.mode.preview");
        assert_eq!(editing_field(vcx, &view), Some(0), "pointer {by_pointer}");
        switch(vcx, "notes.editor.mode.edit");
        assert_eq!(editing_field(vcx, &view), Some(0), "pointer {by_pointer}");
    }

    // A question asked from the preview gives the keyboard back to it.
    focus_body(vcx, &view);
    click(vcx, "notes.editor.mode.preview");
    redraw(vcx);
    stroke(vcx, "escape");
    assert!(leaving(vcx, &view).is_some());
    stroke(vcx, "enter");
    assert_eq!(leaving(vcx, &view), None);
    assert!(preview_has_keys(vcx, &view));

    // From the terminal the shortcut changes the note and leaves the keyboard there.
    vcx.update(|window, app| {
        let view = view.read(app);
        let pane = view
            .active_session()
            .and_then(|id| view.pane_for_test(id))
            .expect("a terminal");
        window.focus(pane.read(app).focus_handle());
    });
    redraw(vcx);
    vcx.dispatch_action(crate::app::keymap::NotesTogglePreview);
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(mode(vcx, &view), Some(NoteEditorMode::Edit));
    assert!(terminal_has_keys(vcx, &view));
}

/// The question of leaving is one row where the panel has the width, and in the
/// narrowest panel its buttons go under the text with neither cut off (R9).
#[gpui::test]
async fn the_leave_question_lies_in_one_row_when_it_fits(cx: &mut TestAppContext) {
    for (locale, wide) in [
        (Locale::English, true),
        (Locale::Chinese, true),
        (Locale::English, false),
        (Locale::Chinese, false),
    ] {
        let what = format!("expanded={wide} {locale:?}");
        {
            let dir = TempDir::new("side-notes-leave-row");
            let (view, vcx) = panel_window(cx, &dir, design_window(), locale);
            edit_first_note(vcx, &view);
            type_body(vcx, &view, "mine");
            if wide {
                click(vcx, "notes.side.expand");
            } else {
                vcx.update(|_window, app| {
                    view.update(app, |view, cx| view.set_side_panel_width_for_test(1.0, cx));
                });
            }
            redraw(vcx);
            stroke(vcx, "escape");
            assert!(leaving(vcx, &view).is_some(), "{what}");
            let bar = bounds_of(vcx, "notes.discard_confirm_bar");
            let prompt = bounds_of(vcx, "notes.discard.prompt");
            let discard = bounds_of(vcx, "notes.discard.confirm");
            let keep = bounds_of(vcx, "notes.discard.keep");
            for (name, part) in [("prompt", prompt), ("discard", discard), ("keep", keep)] {
                assert_inside_bounds(part, bar, &format!("{what}: {name}"));
            }
            assert!(discard.right() <= keep.left() + px(0.5), "{what}");
            assert!(prompt.size.width > px(60.0), "{what}: {prompt:?}");
            if wide {
                assert!(prompt.right() <= discard.left() + px(0.5), "{what}");
                assert!(
                    (prompt.center().y - discard.center().y).abs() <= px(1.0),
                    "{what}: {prompt:?} {discard:?}"
                );
            }
        }
        close_test_windows(cx);
    }
}

/// Switching tabs, pages, or toggling the Runbook side panel never blocks behind a
/// dirty-draft modal: silent debounced auto-save preserves edits and Revert restores
/// the pre-edit snapshot (R8).
#[gpui::test]
async fn switching_away_from_a_draft_is_answered_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-switch-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let first = vcx
        .update(|_window, app| view.read(app).active_session())
        .expect("a session");
    let second = vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(b"$ ", Some(window), cx)
        })
    });
    vcx.run_until_parked();
    show_remote_terminal(vcx, &view, first);
    let note_id = edit_first_note(vcx, &view);
    let original_body = editor_body(vcx, &view);
    type_body(vcx, &view, "mine");
    focus_body(vcx, &view);
    let active =
        |vcx: &mut VisualTestContext| vcx.update(|_window, app| view.read(app).active_session());

    // Switching terminal tabs flushes auto-save silently without a blocking discard modal.
    vcx.dispatch_action(crate::app::actions::NextTab);
    vcx.run_until_parked();
    assert_eq!(leaving(vcx, &view), None);
    assert_eq!(active(vcx), Some(second));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_autosave_status_for_test()),
        "saved"
    );
    assert_eq!(stored_body(&dir, note_id).as_deref(), Some("mine"));

    // Switching back and to Hosts also never blocks, preserving the editor draft.
    show_remote_terminal(vcx, &view, first);
    assert_eq!(editor_body(vcx, &view), "mine");
    vcx.dispatch_action(crate::app::actions::GoToHosts);
    vcx.run_until_parked();
    assert_eq!(leaving(vcx, &view), None);
    assert_eq!(destination_of(&view, vcx), Destination::Hosts);

    // Returning to the terminal keeps the draft and allows 1-click Revert.
    show_remote_terminal(vcx, &view, first);
    assert!(panel_drawn(vcx, &view));
    assert!(drawn(vcx, "notes.editor.autosave_status"));
    assert!(drawn(vcx, "notes.editor.revert"));
    click(vcx, "notes.editor.revert");
    redraw(vcx);
    assert_eq!(editor_body(vcx, &view), original_body);

    // Toggling the side panel closed also does not lock behind a modal.
    open_notes(vcx);
    assert!(!panel_drawn(vcx, &view));
    assert!(terminal_has_keys(vcx, &view));
}

/// One question giving way to the other keeps the keyboard on Keep editing, and only
/// the last one's answer gives it back; a draft left by a deletion elsewhere can be
/// dropped from the keyboard too (R7, R9).
#[gpui::test]
async fn the_notes_questions_follow_each_other_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-two-questions");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    type_body(vcx, &view, "mine");
    append_from_ai(vcx, &view, id, "THEIRS");
    focus_body(vcx, &view);
    let overwriting = |vcx: &mut VisualTestContext| {
        redraw(vcx);
        vcx.update(|_window, app| view.read(app).notes_asks_overwrite_for_test())
    };
    // Save asks; the keyboard moves on to Keep mine; then opening a blank Runbook asks instead.
    stroke(vcx, "secondary-s");
    stroke(vcx, "tab");
    assert!(overwriting(vcx));
    vcx.update(|_window, app| {
        view.update(app, |view, cx| view.open_new_note_tool(cx));
    });
    vcx.run_until_parked();
    assert!(leaving(vcx, &view).is_some() && !overwriting(vcx));
    assert_eq!(editing_field(vcx, &view), None);
    // And the other way round: Save while leaving asks.
    stroke(vcx, "tab");
    stroke(vcx, "secondary-s");
    assert!(leaving(vcx, &view).is_none() && overwriting(vcx));
    assert_eq!(editing_field(vcx, &view), None);
    stroke(vcx, "enter");
    assert!(!overwriting(vcx), "Enter was on Keep editing");
    assert_eq!(leaving(vcx, &view), None);
    assert_eq!(editing_field(vcx, &view), Some(2));
    assert_eq!(editor_body(vcx, &view), "mine");
    assert!(stored_body(&dir, id).expect("stored").contains("THEIRS"));

    change_elsewhere(vcx, &view, &dir, |book| {
        book.remove(id).expect("removed");
    });
    stroke(vcx, "escape");
    assert!(leaving(vcx, &view).is_some());
    stroke(vcx, "tab");
    stroke(vcx, "enter");
    assert_eq!(editor_saved(vcx, &view), None, "dropped");
    assert_eq!(stored_body(&dir, id), None);
    assert!(list_has_keys(vcx, &view));
}

/// The editor's own keys, and the controls around it that can be reached: a note deleted
/// elsewhere is saved again with the shortcut, Escape asks and takes the question back,
/// and Shift+Tab from the title goes to the buttons above the editor (R9).
#[gpui::test]
async fn the_notes_editor_is_left_and_saved_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-editor-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    assert_eq!(editing_field(vcx, &view), Some(0));
    // Close, then Expand, which shows the same editor in full screen.
    stroke(vcx, "shift-tab");
    assert_eq!(editing_field(vcx, &view), None, "off the title");
    stroke(vcx, "tab");
    assert_eq!(editing_field(vcx, &view), Some(0), "and back");
    stroke(vcx, "shift-tab");
    stroke(vcx, "shift-tab");
    stroke(vcx, "enter");
    assert_eq!(destination_of(&view, vcx), Destination::Notes);
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_notes_editor_title_for_test(window, cx);
        });
    });
    redraw(vcx);
    // The nearest control before the title is the one that docks it back.
    stroke(vcx, "shift-tab");
    stroke(vcx, "enter");
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(drawn(vcx, "notes.side_panel"));

    change_elsewhere(vcx, &view, &dir, |book| {
        book.remove(id).expect("removed");
    });
    vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.focus_notes_editor_body_for_test(window, cx);
        });
    });
    redraw(vcx);
    let leaving = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_leave_question_for_test().is_some())
    };
    stroke(vcx, "escape");
    assert!(leaving(vcx));
    stroke(vcx, "escape");
    assert!(!leaving(vcx));
    assert_eq!(editing_field(vcx, &view), Some(2));
    assert_eq!(editor_body(vcx, &view), "Run `uptime`.");
    stroke(vcx, "secondary-s");
    assert_eq!(editor_saved(vcx, &view), None, "added back and left");
}

/// The stores read again from disk: a change to the open note is followed or asked
/// about, line breaks written another way are not a change, and a note deleted while
/// open stays as an unsaved draft that Save adds back as a new note (R7).
#[gpui::test]
async fn a_note_changed_or_deleted_on_disk_is_handled_safely_by_its_editor(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("side-notes-reload-and-delete");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let id = edit_first_note(vcx, &view);
    let rewrite = |book: &mut shellune_core::NoteBook, body: &str| {
        let note = book.get(id).expect("the note").clone();
        book.update(
            id,
            note.title(),
            note.tags().to_vec(),
            note.scope().clone(),
            body,
            note.updated_unix() + 1,
        )
        .expect("updated");
    };
    change_elsewhere(vcx, &view, &dir, |book| rewrite(book, "one\r\ntwo"));
    assert_eq!(editor_body(vcx, &view), "one\ntwo");
    assert_eq!(editor_saved(vcx, &view), Some(true));

    type_body(vcx, &view, "mine");
    change_elsewhere(vcx, &view, &dir, |book| rewrite(book, "one\ntwo"));
    assert!(
        !drawn(vcx, "notes.editor.changed_elsewhere"),
        "only the line breaks differ"
    );
    change_elsewhere(vcx, &view, &dir, |book| rewrite(book, "theirs"));
    assert!(drawn(vcx, "notes.editor.changed_elsewhere"));
    assert_eq!(editor_body(vcx, &view), "mine");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    assert!(drawn(vcx, "notes.overwrite_confirm_bar"));
    assert_eq!(stored_body(&dir, id).as_deref(), Some("theirs"));

    // The same text arriving from elsewhere leaves nothing to ask or save.
    change_elsewhere(vcx, &view, &dir, |book| rewrite(book, "mine"));
    assert_eq!(editor_saved(vcx, &view), Some(true));

    // Deleting the open note elsewhere keeps it as an unsaved draft; Save adds it back.
    change_elsewhere(vcx, &view, &dir, |book| {
        book.remove(id).expect("removed");
    });
    assert_eq!(editor_saved(vcx, &view), Some(false));
    assert!(drawn(vcx, "notes.editor.removed_elsewhere"));
    assert_eq!(editor_body(vcx, &view), "mine");
    click(vcx, "notes.editor.cancel");
    redraw(vcx);
    assert!(drawn(vcx, "notes.discard_confirm_bar"));
    click(vcx, "notes.discard.keep");
    redraw(vcx);
    click(vcx, "notes.editor.save");
    assert_eq!(editor_saved(vcx, &view), None);
    assert_eq!(stored_body(&dir, id), None);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_book_for_test().notes().len()),
        4,
        "three left and the one added back"
    );
}

/// Unreadable notes report the error without overwriting the file, recover on retry,
/// and keep saves held when a sync/import holds data writes (R7).
#[gpui::test]
async fn unreadable_notes_retry_cleanly_and_respect_held_writes(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-read-and-held");
    let file = dir.path().join("notes.json");
    std::fs::write(&file, b"{ not json").expect("a broken file");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    click(vcx, "nav.notes");
    redraw(vcx);
    assert!(drawn(vcx, "notes.read_error"));
    assert!(!drawn(vcx, "notes.empty"));
    click(vcx, "notes.read_error.retry");
    redraw(vcx);
    let problem = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_read_problem_for_test().is_some())
    };
    assert!(problem(vcx), "still broken");
    assert_eq!(std::fs::read(&file).expect("the file"), b"{ not json");

    // Hold writes, remove corrupt file, retry: error clears and new notes stay held.
    vcx.update(|_window, app| view.update(app, |view, _cx| view.hold_data_writes_for_test()));
    std::fs::remove_file(&file).expect("removed");
    click(vcx, "notes.read_error.retry");
    redraw(vcx);
    assert!(!problem(vcx));
    assert!(drawn(vcx, "notes.empty"));
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test("Held", Vec::new(), NoteScope::Global, "x", cx)
                .expect("created");
            assert!(view.held_writes_pending_for_test());
        });
    });
    assert!(!file.exists(), "nothing is written while writes are held");
}

/// Every control the notes put behind a button is reached and pressed without a pointer,
/// and Enter on a button does not open the selected note (R9).
#[gpui::test]
async fn the_notes_panel_works_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-keys");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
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
    for _ in 0..3 {
        stroke(vcx, "tab");
    }
    stroke(vcx, "enter");
    assert!(
        vcx.update(|_window, app| view.read(app).notes_side_detail_for_test())
            .is_some(),
        "Enter on the list opens its note"
    );
    // On the note's page the head is Back, Edit, More, Expand and Close.
    for _ in 0..5 {
        stroke(vcx, "shift-tab");
    }
    stroke(vcx, "enter");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_side_detail_for_test()),
        None
    );
    // Backwards from the list: Close, Expand, then the menu, whose Import asks for files.
    for _ in 0..3 {
        stroke(vcx, "shift-tab");
    }
    let asked = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_import_prompts_for_test())
    };
    let before = asked(vcx);
    stroke(vcx, "enter");
    assert!(picker_open(vcx, &view));
    stroke(vcx, "enter");
    assert_eq!(asked(vcx), before + 1, "Enter on Import asks for files");
    stroke(vcx, "tab");
    stroke(vcx, "tab");
    stroke(vcx, "tab");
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
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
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

    // Composer, transcript, Close, Expand, More.
    for _ in 0..4 {
        stroke(vcx, "shift-tab");
    }
    stroke(vcx, "enter");
    assert!(picker_open(vcx, &view));
    let before = send_on_enter(vcx);
    for _ in 0..6 {
        stroke(vcx, "down");
    }
    stroke(vcx, "enter");
    assert!(!picker_open(vcx, &view));
    assert_ne!(send_on_enter(vcx), before);
    // Expand, Close, the transcript, and the composer again.
    for _ in 0..4 {
        stroke(vcx, "tab");
    }
    assert!(composing(vcx));

    // The usage button holds the keyboard when the chat that needed it is replaced: the
    // composer has it next, not the terminal.
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let conversation = view.ai_conversation_id_for_test();
            let mut reply = shellune_storage::AiHistoryMessage::new(
                shellune_storage::AiMessageRole::Assistant,
                "Long.",
                1,
            );
            reply.usage = Some(shellune_storage::AiStoredUsage {
                input_units: 99_000,
                output_units: 1_000,
                total_units: 100_000,
            });
            view.ai_push_message_for_test(&conversation, reply, cx);
        });
    });
    redraw(vcx);
    let at = bounds_of(vcx, "ai.context.budget").center();
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    redraw(vcx);
    assert!(!composing(vcx), "the button has the keyboard");
    vcx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_clear_current_conversation(cx));
    });
    redraw(vcx);
    redraw(vcx);
    assert!(!drawn(vcx, "ai.context.budget"));
    assert!(composing(vcx), "the composer took the keys");
    let session = vcx
        .update(|_window, app| view.read(app).active_session())
        .expect("a session");
    assert!(snippet_sent(vcx, &view, session).is_empty());

    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let conversation = view.ai_conversation_id_for_test();
            view.ai_push_history_for_test(
                &conversation,
                shellune_storage::AiMessageRole::User,
                "and now",
                cx,
            );
        });
    });
    click(vcx, "ai.side.expand");
    redraw(vcx);
    let find = bounds_of(vcx, "ai.fullscreen.find");
    assert!(find.right() <= bounds_of(vcx, "ai.more").left());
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
async fn side_panel_actions_fit_in_both_languages(cx: &mut TestAppContext) {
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
    for (window, locale) in [
        (design_window(), Locale::English),
        (design_window(), Locale::Chinese),
        (wide_representative_window(), Locale::English),
        (wide_representative_window(), Locale::Chinese),
    ] {
        let what = format!("{window:?} {locale:?}");
        {
            let dir = TempDir::new("side-fit");
            let (view, vcx) = panel_window(cx, &dir, window, locale);
            vcx.update(|_window, app| {
                view.update(app, |view, cx| view.set_side_panel_width_for_test(1.0, cx));
            });
            open_notes(vcx);
            let head = [
                "notes.side.title",
                "notes.new",
                "notes.side.more",
                "notes.side.expand",
                "notes.side.close",
            ];
            let first = ["notes.search", "notes.side.filter"];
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
                    "notes.filter.sort.trigger",
                ],
                &what,
            );
            click(vcx, "notes.new");
            redraw(vcx);
            fits(
                vcx,
                "side_panel.header",
                &[
                    "notes.editor.mode.edit",
                    "notes.editor.mode.preview",
                    "notes.plaintext_warning",
                    "notes.editor.find",
                    "notes.side.expand",
                    "notes.side.close",
                ],
                &what,
            );
            fits(vcx, "notes.side_panel", &["notes.editor.unsaved"], &what);
            fits(
                vcx,
                "notes.side_panel",
                &["notes.editor.cancel", "notes.editor.save"],
                &what,
            );
            click(vcx, "notes.editor.cancel");
            redraw(vcx);
            let id = vcx.update(|_window, app| view.read(app).notes_visible_ids_for_test()[0]);
            click(vcx, "notes.row.0");
            redraw(vcx);
            fits(
                vcx,
                "side_panel.header",
                &[
                    "notes.detail.back",
                    "notes.detail.edit",
                    "notes.detail.more",
                    "notes.side.expand",
                    "notes.side.close",
                ],
                &what,
            );
            click(vcx, "notes.detail.edit");
            redraw(vcx);
            fits(
                vcx,
                "notes.editor.meta",
                &[
                    "notes.editor.scope.trigger",
                    "notes.editor.tag_chips",
                    "notes.editor.tags_input",
                ],
                &what,
            );
            type_body(vcx, &view, "mine");
            append_from_ai(vcx, &view, id, "ADDED");
            for selector in ["notes.editor.changed_elsewhere", "notes.editor.save"] {
                fits(vcx, "notes.side_panel", &[selector], &what);
            }
            click(vcx, "notes.editor.cancel");
            redraw(vcx);
            for selector in ["notes.discard.confirm", "notes.discard.keep"] {
                fits(vcx, "notes.side_panel", &[selector], &what);
            }
            click(vcx, "notes.discard.keep");
            redraw(vcx);
            click(vcx, "notes.editor.save");
            redraw(vcx);
            for selector in [
                "notes.overwrite.confirm",
                "notes.overwrite.load",
                "notes.overwrite.keep",
            ] {
                fits(vcx, "notes.side_panel", &[selector], &what);
            }
            click(vcx, "notes.overwrite.load");
            redraw(vcx);
            click(vcx, "notes.editor.cancel");
            redraw(vcx);
            assert_eq!(mode(vcx, &view), None, "{what}: Cancel closed the editor");
            let back = bounds_of(vcx, "notes.detail.back");
            let toast = bounds_of(vcx, "toasts");
            assert!(
                !toast.intersects(&back),
                "{what}: the appended-note notification {toast:?} obscures Back {back:?}"
            );
            click(vcx, "notes.detail.back");
            redraw(vcx);
            assert_eq!(
                vcx.update(|_, app| view.read(app).notes_side_detail_for_test()),
                None,
                "{what}: Back returned to the notes list"
            );
            click(vcx, "session.sidebar.ai");
            redraw(vcx);
            fits(
                vcx,
                "side_panel.header",
                &[
                    "ai.thread.trigger",
                    "ai.thread.new",
                    "ai.more",
                    "ai.side.expand",
                    "ai.side.close",
                ],
                &what,
            );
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
        }
        close_test_windows(cx);
    }
}

/// R8: Narrow right-dock Runbook reader collapses bulky tags & multi-step Runbook
/// stepper into one compact summary strip above Markdown so prose and executable code
/// blocks appear immediately above the fold, while keeping host-mismatch guardrails visible.
#[gpui::test]
async fn t6_runbooks_compact_narrow_header_preserves_host_mismatch_guardrail(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("side-notes-compact-narrow");
    let other_host =
        shellune_core::HostConfig::new("db-prod", "10.0.0.99", 22, "ops").expect("other host");
    let other_id = other_host.id();
    seed(&dir.store(), vec![other_host]);
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let _runbook_id = vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test(
                "DB Failover Runbook",
                vec![
                    "postgres".to_owned(),
                    "failover".to_owned(),
                    "sre".to_owned(),
                ],
                shellune_core::NoteScope::Host { host_id: other_id },
                "## Step 1\n```sh\npg_isready\n```\n## Step 2\n```sh\nsystemctl status postgresql\n```",
                cx,
            )
            .expect("create runbook")
        })
    });
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.set_side_panel_width_for_test(1.0, cx);
        });
    });
    open_notes(vcx);
    click(vcx, "notes.side.filter");
    redraw(vcx);
    click(vcx, "notes.filter.all");
    redraw(vcx);
    click(vcx, "notes.row.0");
    redraw(vcx);

    assert!(
        !vcx.update(|_window, app| view.read(app).notes_side_header_expanded_for_test()),
        "narrow side-panel Runbook header starts collapsed"
    );
    assert!(
        drawn(vcx, "notes.side.summary_strip"),
        "compact collapsible summary strip is rendered"
    );
    assert!(
        drawn(vcx, "notes.detail.host_mismatch"),
        "host-mismatch guardrail remains unconditionally visible even when collapsed"
    );
    assert!(
        drawn(vcx, "notes.detail.body"),
        "Markdown body & executable code blocks are visible above the fold"
    );
    assert!(
        !drawn(vcx, "notes.detail.tag.0"),
        "bulky tag pills stay tucked inside Details while collapsed"
    );

    // The step count opens the details from the keyboard. It is gone once they are open,
    // and the note keeps the keys it had: they are not typed into the terminal.
    let session = vcx
        .update(|_window, app| view.read(app).active_session())
        .expect("a session");
    let sent = snippet_sent(vcx, &view, session);
    stroke(vcx, "tab");
    stroke(vcx, "enter");
    redraw(vcx);
    assert!(drawn(vcx, "notes.detail.tag.0"));
    assert!(!drawn(vcx, "notes.side.summary_strip.steps"));
    assert!(list_has_keys(vcx, &view));
    stroke(vcx, "x");
    assert_eq!(snippet_sent(vcx, &view, session), sent);

    // Everything the reader no longer keeps on show is in its menu.
    click(vcx, "notes.detail.more");
    for selector in [
        "notes.detail.find",
        "notes.detail.outline.toggle",
        "notes.side.details",
        "notes.side.focus_reading",
        "notes.detail.attach_ai",
        "notes.detail.pin",
        "notes.detail.copy_md",
        "notes.detail.duplicate",
        "notes.detail.export",
        "notes.detail.delete",
    ] {
        assert!(drawn(vcx, selector), "{selector} is in the menu");
    }
    press_key(vcx, "escape");
}

/// R8 (T6-A2 regression): Unpersisted new Runbook drafts report `draft` status (not
/// `saved`), and tag-chip / scope mutations schedule debounced auto-save on existing notes.
#[gpui::test]
async fn t6_a2_runbook_autosave_draft_status_and_metadata_scheduling(cx: &mut TestAppContext) {
    let dir = TempDir::new("side-notes-autosave-draft");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let existing_id = vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test(
                "Deploy Runbook",
                vec!["deploy".to_owned(), "prod".to_owned()],
                shellune_core::NoteScope::Global,
                "## Check\n```sh\nuptime\n```",
                cx,
            )
            .expect("create runbook")
        })
    });

    // 1. Brand-new unsaved Runbook draft reports `draft` (never `saved`) after debounce.
    open_notes(vcx);
    click(vcx, "notes.new");
    redraw(vcx);
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_set_editor_body_for_test("draft body only", cx);
        });
    });
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_autosave_status_for_test()),
        "draft",
        "unpersisted new Runbook draft must report 'draft', not 'saved'"
    );

    // 2. Existing Runbook: removing a tag chip immediately schedules auto-save (`saving`)
    // and persists silently (`saved`) after the debounce window.
    click(vcx, "notes.editor.cancel");
    redraw(vcx);
    if vcx.debug_bounds("notes.discard.confirm").is_some() {
        click(vcx, "notes.discard.confirm");
        redraw(vcx);
    }
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.notes_select_for_test(existing_id, cx);
        });
    });
    redraw(vcx);
    click(vcx, "notes.detail.edit");
    redraw(vcx);
    click(vcx, "notes.editor.tag_chip.0.remove");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_autosave_status_for_test()),
        "saving",
        "removing a tag chip must schedule debounced auto-save"
    );
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).notes_autosave_status_for_test()),
        "saved",
        "tag chip removal persists silently to disk after debounce"
    );
    let remaining_tags = vcx.update(|_window, app| {
        view.read(app)
            .notes_book_for_test()
            .get(existing_id)
            .expect("saved note")
            .tags()
            .to_vec()
    });
    assert_eq!(remaining_tags, vec!["prod".to_owned()]);
}

/// While the list remains beside the editor, another row is a real navigation
/// request. The autosave timer must not answer a pending discard question.
#[gpui::test]
async fn notes_switching_rows_preserves_the_draft_and_resumes_the_requested_action(
    cx: &mut TestAppContext,
) {
    use crate::app::notes::LeaveEditor;

    let dir = TempDir::new("notes-switch-row");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    go(vcx, crate::app::keymap::GoToNotes);
    redraw(vcx);
    let ids = vcx.update(|_, app| view.read(app).notes_visible_ids_for_test());
    let first = ids[0];
    let second = ids[1];
    let active =
        |vcx: &mut VisualTestContext| vcx.update(|_, app| view.read(app).shown_note_for_test());
    let original = stored_body(&dir, first);
    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "unsaved body");
    click(vcx, "notes.row.1");
    click(vcx, "notes.row.2");
    assert_eq!(leaving(vcx, &view), Some(LeaveEditor::RevealNote(second)));
    assert_eq!(active(vcx), Some(first));
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    vcx.run_until_parked();
    assert_eq!(stored_body(&dir, first), original);
    assert_eq!(leaving(vcx, &view), Some(LeaveEditor::RevealNote(second)));
    click(vcx, "notes.discard.keep");
    assert_eq!(leaving(vcx, &view), None);
    assert_eq!(editor_body(vcx, &view), "unsaved body");

    click(vcx, "notes.row.1");
    click(vcx, "notes.discard.confirm");
    redraw(vcx);
    assert_eq!(active(vcx), Some(second));
    assert_eq!(mode(vcx, &view), None);
    assert_eq!(stored_body(&dir, first), original);

    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "saved before switching");
    click(vcx, "notes.row.1");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    assert_eq!(
        stored_body(&dir, first).as_deref(),
        Some("saved before switching")
    );
    assert_eq!(active(vcx), Some(second));
    assert_eq!(mode(vcx, &view), None);

    // An external edit made while the question is visible requires a second
    // decision. Keeping our version still opens the original destination.
    click(vcx, "notes.row.0");
    assert_eq!(active(vcx), Some(first));
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "my version");
    click(vcx, "notes.row.1");
    append_from_ai(vcx, &view, first, "external change");
    assert_eq!(leaving(vcx, &view), Some(LeaveEditor::RevealNote(second)));
    let toast = bounds_of(vcx, "toasts");
    let save = bounds_of(vcx, "notes.editor.save");
    assert!(!toast.intersects(&save), "{toast:?} covers Save {save:?}");
    click(vcx, "notes.editor.save");
    redraw(vcx);
    assert!(vcx.update(|_, app| view.read(app).notes_asks_overwrite_for_test()));
    let overwrite = bounds_of(vcx, "notes.overwrite.confirm");
    assert!(
        !toast.intersects(&overwrite),
        "{toast:?} covers Keep mine {overwrite:?}"
    );
    assert!(
        stored_body(&dir, first)
            .unwrap()
            .ends_with("external change")
    );
    click(vcx, "notes.overwrite.confirm");
    redraw(vcx);
    assert_eq!(stored_body(&dir, first).as_deref(), Some("my version"));
    assert_eq!(active(vcx), Some(second));
    assert_eq!(mode(vcx, &view), None);
}

/// Leaving the reader returns to the same query inside the terminal's notes panel.
#[gpui::test]
async fn notes_side_search_enter_edit_and_back_keep_the_same_result(cx: &mut TestAppContext) {
    let dir = TempDir::new("notes-search-navigation");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::Chinese);
    open_notes(vcx);
    let destination = destination_of(&view, vcx);
    assert!(list_has_keys(vcx, &view));
    stroke(vcx, "secondary-f");
    type_here(vcx, "Everywhere");
    redraw(vcx);
    assert_eq!(shown(vcx, &view), 1);
    let id = vcx.update(|_, app| view.read(app).notes_visible_ids_for_test()[0]);
    stroke(vcx, "enter");
    assert_eq!(
        vcx.update(|_, app| view.read(app).notes_side_detail_for_test()),
        Some(id)
    );
    let header = bounds_of(vcx, "side_panel.header");
    assert_inside_bounds(bounds_of(vcx, "notes.detail.back"), header, "Back");
    assert_inside_bounds(
        bounds_of(vcx, "notes.detail.scope"),
        bounds_of(vcx, "notes.side.summary_strip"),
        "scope visible before opening the reading details",
    );
    click(vcx, "notes.detail.more");
    click(vcx, "notes.side.details");
    assert_inside_bounds(
        bounds_of(vcx, "notes.detail.scope"),
        bounds_of(vcx, "notes.side.summary_strip"),
        "scope stays in place when the reading details are expanded",
    );
    assert!(drawn(vcx, "notes.detail.metadata"));
    click(vcx, "notes.detail.more");
    click(vcx, "notes.side.details");
    let assert_results = |vcx: &mut VisualTestContext| {
        assert_eq!(destination_of(&view, vcx), destination);
        assert_eq!(
            vcx.update(|_, app| view.read(app).notes_side_detail_for_test()),
            None
        );
        assert_eq!(
            vcx.update(|_, app| view.read(app).notes_search_text_for_test(app))
                .as_deref(),
            Some("Everywhere")
        );
        assert_eq!(shown(vcx, &view), 1);
        assert!(list_has_keys(vcx, &view));
    };
    stroke(vcx, "escape");
    assert_results(vcx);
    stroke(vcx, "enter");
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "命令输出");
    focus_body(vcx, &view);
    stroke(vcx, "secondary-s");
    assert_eq!(stored_body(&dir, id).as_deref(), Some("命令输出"));
    assert_eq!(
        vcx.update(|_, app| view.read(app).notes_side_detail_for_test()),
        Some(id)
    );
    click(vcx, "notes.detail.back");
    redraw(vcx);
    assert_results(vcx);
}

/// A matching H1 is already the title and must not count as a result. The
/// matched Markdown paragraph should enter the viewport in either direction.
#[gpui::test]
async fn notes_find_scrolls_the_reader_and_preview_without_moving_the_find_bar(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("notes-long-find");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::Chinese);
    let title = "诊断记录";
    let body = format!(
        "# {title}\n\n{title} 第一处\n\n{}{title} 最后一处",
        "检查服务状态\n\n".repeat(50)
    );
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test(title, vec![], NoteScope::Global, &body, cx)
                .expect("long note")
        })
    });
    go(vcx, crate::app::keymap::GoToNotes);
    redraw(vcx);
    for (surface, first, last) in [
        ("notes.detail", "notes.md.0", "notes.md.51"),
        (
            "notes.editor.preview",
            "notes.preview.md.0",
            "notes.preview.md.51",
        ),
    ] {
        if surface == "notes.editor.preview" {
            click(vcx, "notes.detail.edit");
            focus_body(vcx, &view);
            let (offset, max, _) = vcx
                .update(|_, app| view.read(app).notes_editor_body_scroll_for_test(app))
                .expect("source editor");
            assert!(max > px(100.) && offset.abs() < px(1.), "start at the top");
            click(vcx, "notes.editor.mode.preview");
            redraw(vcx);
            assert!(preview_has_keys(vcx, &view));
        }
        stroke(vcx, "secondary-f");
        assert!(finding(vcx, &view));
        type_here(vcx, title);
        redraw(vcx);
        let bar = bounds_of(vcx, "notes.find_bar");
        let visible = |vcx: &mut VisualTestContext, selector| {
            redraw(vcx);
            let viewport = bounds_of(vcx, surface);
            let hit = bounds_of(vcx, selector);
            assert!(
                hit.top() >= viewport.top() - px(1.) && hit.bottom() <= viewport.bottom() + px(1.),
                "{selector} at {hit:?} should fit vertically in {viewport:?}"
            );
            assert_eq!(bounds_of(vcx, "notes.find_bar"), bar);
            assert!(bar.bottom() <= viewport.top() + px(0.5));
        };
        visible(vcx, first);
        stroke(vcx, "enter");
        visible(vcx, last);
        stroke(vcx, "shift-enter");
        visible(vcx, first);
        click(vcx, "notes.find.prev");
        visible(vcx, last);
        click(vcx, "notes.find.next");
        visible(vcx, first);
        stroke(vcx, "escape");
        assert!(!finding(vcx, &view));
    }

    // The same spot survives mode changes even when source and preview have
    // very different line heights, wrapping and numbers of rendered lines.
    assert!(preview_has_keys(vcx, &view));
    stroke(vcx, "end");
    click(vcx, "notes.editor.mode.edit");
    redraw(vcx);
    let (offset, max, _) = vcx
        .update(|_, app| view.read(app).notes_editor_body_scroll_for_test(app))
        .expect("source editor");
    assert!(
        max > px(100.) && (max + offset).abs() <= px(1.),
        "source resumed at {offset:?} in a {max:?} document"
    );
    for selector in ["notes.editor.mode.split", "notes.editor.mode.preview"] {
        click(vcx, selector);
        redraw(vcx);
        assert_inside_bounds(
            bounds_of(vcx, "notes.preview.md.51"),
            bounds_of(vcx, "notes.editor.preview"),
            "last paragraph after switching mode",
        );
    }
    stroke(vcx, "home");
    assert_inside_bounds(
        bounds_of(vcx, "notes.preview.md.0"),
        bounds_of(vcx, "notes.editor.preview"),
        "first paragraph after Home",
    );
}

/// Every result and tag can be reached by mouse even without a wheel.
#[gpui::test]
async fn notes_list_and_navigation_scrollbars_reach_both_ends(cx: &mut TestAppContext) {
    let dir = TempDir::new("notes-long-navigation");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    vcx.update(|_, app| {
        view.update(app, |view, cx| {
            for index in 0..20 {
                view.notes_create_for_test(
                    &format!("Procedure {index:02}"),
                    vec![format!("tag{index:02}")],
                    NoteScope::Global,
                    "Long list",
                    cx,
                )
                .expect("note");
            }
        })
    });
    go(vcx, crate::app::keymap::GoToNotes);
    redraw(vcx);
    for (container, first, last) in [
        ("notes.list", "notes.row.0", "notes.row.23"),
        ("notes.nav.rail", "notes.nav.tag.0", "notes.nav.tag.22"),
    ] {
        let bounds = bounds_of(vcx, container);
        for (selector, y) in [
            (last, bounds.bottom() - px(8.)),
            (first, bounds.top() + px(8.)),
        ] {
            vcx.simulate_click(point(bounds.right() - px(5.), y), Modifiers::default());
            vcx.run_until_parked();
            redraw(vcx);
            assert_inside_bounds(bounds_of(vcx, selector), bounds, selector);
        }
    }
}

/// A wrapped list of tags can be taller than the entire metadata area.
/// The focused input stays visible and keyboard removals are persisted.
#[gpui::test]
async fn notes_wrapped_tags_keep_the_focused_field_visible_and_backspace_saves(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("notes-many-tags");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    let tags: Vec<_> = (0..shellune_core::MAX_NOTE_TAGS)
        .map(|i| format!("production-maintenance-{i:02}"))
        .collect();
    open_notes(vcx);
    let id = vcx.update(|_, app| {
        view.update(app, |view, cx| {
            let id = view
                .notes_create_for_test("Deployment", tags.clone(), NoteScope::Global, "Steps", cx)
                .expect("note with long tags");
            view.notes_select_for_test(id, cx);
            id
        })
    });
    redraw(vcx);
    click(vcx, "notes.detail.edit");
    let check_input = |vcx: &mut VisualTestContext, selector| {
        redraw(vcx);
        assert_inside_bounds(
            bounds_of(vcx, selector),
            bounds_of(vcx, "notes.editor.fields"),
            selector,
        );
    };
    check_input(vcx, "notes.editor.title");
    stroke(vcx, "tab");
    assert_eq!(editing_field(vcx, &view), Some(1));
    check_input(vcx, "notes.editor.tags_input");
    stroke(vcx, "backspace");
    check_input(vcx, "notes.editor.tags_input");
    stroke(vcx, "shift-tab");
    check_input(vcx, "notes.editor.title");
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    vcx.run_until_parked();
    let stored = shellune_storage::NoteStore::at(dir.path())
        .load()
        .expect("stored library");
    assert_eq!(stored.get(id).unwrap().tags(), &tags[..tags.len() - 1]);
}

/// The second dock column can be narrower than a single side panel. All
/// formatting tools and all three answers must stay within that width.
#[gpui::test]
async fn notes_smallest_dock_keeps_editor_controls_and_decisions_inside_at_every_density(
    cx: &mut TestAppContext,
) {
    use crate::app::theme::UiDensity;
    use crate::app::workbench::RightDockState;
    use gpui::MouseButton;

    let dir = TempDir::new("notes-smallest-dock");
    let window = size(px(1728.), px(864.));
    let (view, vcx) = panel_window(cx, &dir, window, Locale::English);
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    open_notes(vcx);
    assert!(drawn(vcx, "right_dock.side_by_side"));
    let start = bounds_of(vcx, "right_dock.divider.secondary").center();
    let end = gpui::point(window.width - px(1.), start.y);
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "draft");

    for density in [
        UiDensity::Compact,
        UiDensity::Regular,
        UiDensity::Comfortable,
    ] {
        for locale in [Locale::English, Locale::Chinese] {
            vcx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.set_ui_density_for_test(density, cx);
                    view.set_capture_locale(locale, cx);
                });
            });
            vcx.run_until_parked();
            redraw(vcx);
            let metrics = vcx.update(|_, app| view.read(app).metrics_for_test());
            let panel = bounds_of(vcx, "notes.side_panel");
            let minimum = metrics.scale(RightDockState::PANEL_MIN_WIDTH);
            let what = format!("{density:?} {locale:?}");
            assert!(
                (panel.size.width - minimum).abs() <= px(1.),
                "{what} {panel:?} {minimum:?}"
            );
            let check = |vcx: &mut VisualTestContext, parent, selectors: &[&'static str]| {
                let bounds = bounds_of(vcx, parent);
                assert_inside_bounds(bounds, panel, &format!("{what} {parent}"));
                for &selector in selectors {
                    assert_inside_bounds(
                        bounds_of(vcx, selector),
                        bounds,
                        &format!("{what} {selector}"),
                    );
                }
            };
            check(
                vcx,
                "side_panel.header",
                &["notes.editor.find", "notes.editor.mode.preview"],
            );
            check(
                vcx,
                "notes.editor.toolbar",
                &[
                    "notes.editor.fmt.bold",
                    "notes.editor.fmt.code",
                    "notes.editor.fmt.code_block",
                    "notes.editor.fmt.checklist",
                    "notes.editor.fmt.more",
                    "notes.editor.templates.trigger",
                    "notes.editor.insert_snippet",
                    "notes.editor.fmt.mono",
                ],
            );
            if drawn(vcx, "notes.editor.fmt.h2") {
                check(vcx, "notes.editor.toolbar", &["notes.editor.fmt.h2"]);
            } else {
                click(vcx, "notes.editor.fmt.more");
                assert!(drawn(vcx, "notes.editor.fmt.h2"), "{what}");
                stroke(vcx, "escape");
            }
            check(
                vcx,
                "notes.editor.footer",
                &["notes.editor.cancel", "notes.editor.save"],
            );
            click(vcx, "notes.editor.cancel");
            check(
                vcx,
                "notes.discard_confirm_bar",
                &[
                    "notes.discard.confirm",
                    "notes.editor.save",
                    "notes.discard.keep",
                ],
            );
            click(vcx, "notes.discard.keep");
        }
    }
}

/// A failed Save must return focus to the invalid field, preserve both the
/// unsaved text and the stored note, and forget the abandoned navigation.
#[gpui::test]
async fn notes_fixing_a_failed_save_stays_on_the_corrected_note(cx: &mut TestAppContext) {
    let dir = TempDir::new("notes-failed-save");
    let (view, vcx) = panel_window(cx, &dir, design_window(), Locale::English);
    go(vcx, crate::app::keymap::GoToNotes);
    redraw(vcx);
    let id = vcx.update(|_, app| view.read(app).notes_visible_ids_for_test()[0]);
    let original = stored_body(&dir, id);
    click(vcx, "notes.row.0");
    click(vcx, "notes.detail.edit");
    type_body(vcx, &view, "safe draft");
    vcx.update(|_, app| {
        view.update(app, |view, cx| view.notes_set_editor_title_for_test("", cx));
    });
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "notes.row.1");
    assert!(leaving(vcx, &view).is_some());
    stroke(vcx, "secondary-s");
    assert!(drawn(vcx, "notes.editor.title_problem"));
    assert_eq!(editing_field(vcx, &view), Some(0));
    assert_eq!(leaving(vcx, &view), None);
    assert_eq!(editor_body(vcx, &view), "safe draft");
    assert_eq!(stored_body(&dir, id), original);
    focus_body(vcx, &view);
    stroke(vcx, "secondary-s");
    assert_eq!(editing_field(vcx, &view), Some(0));
    type_here(vcx, "Corrected title");
    stroke(vcx, "secondary-s");
    assert_eq!(mode(vcx, &view), None);
    assert_eq!(
        vcx.update(|_, app| view.read(app).shown_note_for_test()),
        Some(id)
    );
    let notes = shellune_storage::NoteStore::at(dir.path())
        .load()
        .expect("stored library");
    let saved = notes.get(id).expect("corrected note");
    assert_eq!(saved.title(), "Corrected title");
    assert_eq!(saved.body(), "safe draft");
}

#[gpui::test]
async fn runbook_tables_keep_their_own_source_and_scroll_both_axes(cx: &mut TestAppContext) {
    let dir = TempDir::new("notes-table-reader");
    let (view, cx) = panel_window(cx, &dir, design_window(), Locale::Chinese);
    let title = "诊断记录";
    let heading = format!("|{}|", "Column |".repeat(10).trim_end_matches('|'));
    let mut table = format!("{heading}\n|{}", "---|".repeat(10));
    for n in 0..42 {
        table.push_str(&format!(
            "\n|{}",
            format!("build-{n:02}.somewhere.example.net|").repeat(10)
        ));
    }
    let body = format!("# {title}\n\n| One | Two |\n| --- | --- |\n| a | b |\n\n{table}");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.notes_create_for_test(title, vec![], NoteScope::Global, &body, cx)
                .unwrap();
        });
    });
    go(cx, crate::app::keymap::GoToNotes);
    redraw(cx);
    stroke(cx, "secondary-f");
    type_here(cx, "build-41");
    tap(cx, "shift-enter");
    redraw(cx);
    tap(cx, "escape");
    redraw(cx);
    let detail = bounds_of(cx, "notes.detail");
    scroll_fully_into_view(cx, "notes.detail", "notes.md.1.table.expand");
    let before = bounds_of(cx, "notes.md.1.table.expand");
    assert_inside_bounds(before, detail, "second table expand button");
    click(cx, "notes.md.1.table.expand");
    let initial_size = bounds_of(cx, "table.reader").size;
    let sessions = cx.update(|_, app| view.read(app).tab_sessions_for_test());
    assert_eq!(sessions.len(), 1);
    stroke(cx, Platform::current().close_tab_keystroke());
    assert!(!cx.update(|_, app| view.read(app).question_open()));
    assert_eq!(
        cx.update(|_, app| view.read(app).tab_sessions_for_test()),
        sessions
    );
    stroke(cx, Platform::current().palette_keystroke());
    assert!(!cx.update(|_, app| view.read(app).palette_open()));
    let dialog = bounds_of(cx, "table.reader");
    assert_eq!(dialog.size, initial_size);
    let first = bounds_of(cx, "table.reader.md.0.tr.0.0");
    assert_inside_bounds(first, dialog, "top left");
    let rows = bounds_of(cx, "table.reader.md.0.table.rows");
    assert!(first.top() >= rows.top());
    tap(cx, "end");
    for _ in 0..6 {
        tap(cx, "right");
    }
    redraw(cx);
    let last = bounds_of(cx, "table.reader.md.0.tr.41.9");
    let heading = bounds_of(cx, "table.reader.md.0.th.9");
    assert_inside_bounds(last, dialog, "bottom right");
    assert_inside_bounds(heading, dialog, "last heading stays pinned");
    assert_eq!(last.left(), heading.left());
    assert_eq!(last.right(), heading.right());
    assert!(heading.bottom() <= bounds_of(cx, "table.reader.md.0.table.rows").top());
    click(cx, "table.reader.copy");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
        Some(table)
    );
    click(cx, "table.reader.close");
    redraw(cx);
    assert_eq!(bounds_of(cx, "notes.md.1.table.expand"), before);
    assert!(!cx.update(|_, app| view.read(app).notes_editor_open_for_test()));
    stroke(cx, Platform::current().palette_keystroke());
    assert!(cx.update(|_, app| view.read(app).palette_open()));
}
