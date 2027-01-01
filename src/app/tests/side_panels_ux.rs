//! Notes with unsaved text or a file that changed underneath.

use super::*;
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

/// Whether the note editor's title, tags or body has the keyboard, by its place.
fn editing_field(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> Option<usize> {
    vcx.update(|window, app| {
        view.read(app)
            .notes_editor_focused_field_for_test(window, app)
    })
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

/// A control of the panel that is gone while it has the keyboard, and one panel taking the
/// other's place, leave the keyboard in the panel: nothing typed next reaches the shell
/// beside it. Ends with the panel closed.
fn the_panel_keeps_the_keyboard_when_the_control_that_had_it_goes(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
) {
    let composing = |vcx: &mut VisualTestContext| {
        vcx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app))
    };
    let sent = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| {
            let view = view.read(app);
            let pane = view.active_session().and_then(|id| view.pane_for_test(id));
            pane.expect("a terminal").read(app).sent().to_vec()
        })
    };
    let before = sent(vcx);
    click(vcx, "session.sidebar.ai");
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
    let usage = bounds_of(vcx, "ai.context.budget").center();
    vcx.simulate_mouse_down(usage, MouseButton::Left, Modifiers::default());
    redraw(vcx);
    assert!(!composing(vcx), "the usage button has the keyboard");
    vcx.update(|_window, app| {
        view.update(app, |view, cx| view.ai_clear_current_conversation(cx));
    });
    redraw(vcx);
    redraw(vcx);
    assert!(!drawn(vcx, "ai.context.budget"), "the usage button is gone");
    assert!(composing(vcx), "the composer took its keys");
    stroke(vcx, "x");
    assert_eq!(sent(vcx), before, "typed after the button went");

    click(vcx, "session.sidebar.notes");
    redraw(vcx);
    assert!(
        list_has_keys(vcx, view),
        "the notes took the composer's keys"
    );
    stroke(vcx, "x");
    assert_eq!(sent(vcx), before, "typed after the notes took over");
    open_notes(vcx);
    assert!(!panel_drawn(vcx, view), "the shortcut closes the panel");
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
    the_panel_keeps_the_keyboard_when_the_control_that_had_it_goes(vcx, &view);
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
            assert!(leaving(vcx, &view).is_some(), "{surface}: before {key}");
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
            assert_eq!(leaving(vcx, &view), Some(LeaveEditor::ToList), "{surface}");
            assert_eq!(editing_field(vcx, &view), None, "{surface}: asking");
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
        assert_eq!(
            stored_body(&dir, id).as_deref(),
            Some("Run `uptime`."),
            "{surface}: nothing was written"
        );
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

    // R5: in-note replace (one/all) updates the body while auto-save and the
    // unsaved-close guard keep working.
    if !panel_drawn(vcx, &view) {
        open_notes(vcx);
    }
    if vcx.debug_bounds("notes.detail.edit").is_none() {
        click(vcx, "notes.row.0");
    }
    click(vcx, "notes.detail.edit");
    redraw(vcx);
    let replace_id = vcx
        .update(|_window, app| view.read(app).notes_side_detail_for_test())
        .expect("a note open in the editor");
    let before_replace = editor_body(vcx, &view);
    type_body(vcx, &view, "foo foo\nFoo");
    click(vcx, "notes.editor.find");
    redraw(vcx);
    assert!(finding(vcx, &view), "the find bar opens in the editor");
    assert!(
        drawn(vcx, "notes.find_bar") && drawn(vcx, "notes.replace_row"),
        "the editor find bar shows the replace row"
    );
    let find_field = vcx
        .update(|_window, app| view.read(app).notes_find_field_for_test())
        .expect("notes find field");
    let replace_field = vcx
        .update(|_window, app| view.read(app).notes_replace_field_for_test())
        .expect("notes replace field");
    vcx.update(|_window, app| {
        find_field.update(app, |field, cx| field.set_text("foo", cx));
        replace_field.update(app, |field, cx| field.set_text("bar", cx));
    });
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "notes.find.replace");
    redraw(vcx);
    assert_eq!(editor_body(vcx, &view), "bar foo\nFoo");
    assert_eq!(
        editor_saved(vcx, &view),
        Some(false),
        "a replacement leaves the draft dirty"
    );
    assert_eq!(
        stored_body(&dir, replace_id).as_deref(),
        Some(before_replace.as_str()),
        "replacement has not bypassed auto-save debounce"
    );
    click(vcx, "notes.editor.cancel");
    redraw(vcx);
    assert!(
        drawn(vcx, "notes.discard_confirm_bar"),
        "replacing still protects an unsaved close"
    );
    click(vcx, "notes.discard.keep");
    redraw(vcx);
    assert_eq!(editor_body(vcx, &view), "bar foo\nFoo");
    click(vcx, "notes.find.replace_all");
    redraw(vcx);
    assert_eq!(
        editor_body(vcx, &view),
        "bar bar\nbar",
        "replace-all updates every match in the note body"
    );
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(
        stored_body(&dir, replace_id).as_deref(),
        Some("bar bar\nbar"),
        "auto-save still persists the replaced note body"
    );
    assert_eq!(editor_saved(vcx, &view), Some(true));
}
