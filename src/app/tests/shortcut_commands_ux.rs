//! End-to-end checks for the command library and its hand-offs.
use super::*;
use shellune_core::SnippetBook;

fn terminal_library<'a>(
    cx: &'a mut TestAppContext,
    dir: &TempDir,
    book: &SnippetBook,
) -> (Entity<ShelluneView>, &'a mut VisualTestContext, SessionId) {
    seed_snippet_book(dir, book);
    let (view, cx) = snippet_view(cx, dir);
    cx.simulate_resize(design_window());
    let session = cx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_shell_for_test(LocalShell::new("dev", "dev"), b"$ ", Some(window), cx)
        })
    });
    cx.run_until_parked();
    (view, cx, session)
}

fn open_library(cx: &mut VisualTestContext, view: &Entity<ShelluneView>) {
    cx.update(|_, app| view.update(app, |view, cx| view.open_snippets(false, cx)));
    cx.run_until_parked();
}

#[gpui::test]
async fn a_menu_choice_never_activates_the_underlying_command(cx: &mut TestAppContext) {
    let dir = TempDir::new("snippet-filter-focus");
    let mut book = SnippetBook::new();
    for i in 0..18 {
        let id = book
            .create(format!("service {i:02}"), format!("echo number-{i}"))
            .unwrap();
        book.set_labels(
            id,
            [format!("group-{i:02}")],
            Some(GroupPath::parse(&format!("ops/target{i:02}")).unwrap()),
        )
        .unwrap();
    }
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    let search = bounds_of(cx, "snippets.search");
    click(cx, "snippets.tags");
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippets.tag.17").is_some());
    assert!(cx.update(|_, app| view.read(app).snippet_panel().tag_filter().is_none()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(search, bounds_of(cx, "snippets.search"));
    assert_eq!(
        cx.update(|_, app| {
            let view = view.read(app);
            view.snippet_panel().results(view.snippets())
        }),
        [17]
    );
    assert!(cx.debug_bounds("snippet.insert.17").is_some());
    assert!(snippet_sent(cx, &view, session).is_empty());
    click(cx, "snippets.folders");
    cx.simulate_keystrokes("down escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippets.dialog").is_some());
    assert!(cx.debug_bounds("snippets.folder.all").is_none());
    click(cx, "snippets.clear.filters");
    cx.simulate_input("service 00");
    cx.run_until_parked();
    cx.simulate_keystrokes("home delete");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).snippet_panel().query().to_string()),
        "ervice 00"
    );
    assert!(cx.debug_bounds("snippet.delete.question").is_none());
    assert_eq!(search, bounds_of(cx, "snippets.search"));
    cx.simulate_input("missing");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippets.search.empty").is_some());
    assert_eq!(search, bounds_of(cx, "snippets.search"));
    click(cx, "snippets.reset");
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    let selected = cx.update(|_, app| view.read(app).snippet_panel().selected());
    assert!(selected > 1);
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn deletion_defaults_to_keep_and_requires_an_explicit_choice(cx: &mut TestAppContext) {
    let dir = TempDir::new("snippet-deletion");
    let mut book = SnippetBook::new();
    let first = book.create("same name", "echo A").unwrap();
    let second = book.create("same name", "echo B").unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    click(cx, "snippet.delete.0");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.delete.question").is_none());
    assert!(snippet_sent(cx, &view, session).is_empty());
    assert_eq!(
        cx.update(|_, app| view.read(app).snippets().snippets().len()),
        2
    );
    click(cx, "snippet.row.1");
    click(cx, "snippet.delete.1");
    cx.simulate_keystrokes("right enter");
    cx.run_until_parked();
    let saved = shellune_storage::SnippetStore::at(dir.path())
        .load()
        .unwrap();
    assert!(saved.get(first).is_some());
    assert!(saved.get(second).is_none());
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn cancel_filling_returns_to_the_filter_and_reconnect_cannot_receive_old_values(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-target-changed");
    let mut book = SnippetBook::new();
    book.create("other", "echo status").unwrap();
    book.create("service", "echo {{service}}").unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    cx.simulate_input("service");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.fill").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.insert.1").is_some());
    assert_eq!(
        cx.update(|_, app| view.read(app).snippet_panel().query().to_owned()),
        "service"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_input("sample");
    cx.run_until_parked();
    cx.update(|_, app| {
        let pane = view.read(app).pane_of(session).unwrap().clone();
        pane.update(app, |p, cx| {
            let mut tag = p.tag();
            tag.generation += 1;
            p.retag(tag);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        fill_values(cx, &view),
        Some(vec![("service".into(), "sample".into())])
    );
    assert!(snippet_sent(cx, &view, session).is_empty());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "snippet.insert.1");
    assert!(cx.debug_bounds("snippet.fill").is_none());
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn retrying_a_failed_read_preserves_the_open_draft_and_recovered_commands(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-recover");
    let store = shellune_storage::SnippetStore::at(dir.path());
    std::fs::write(store.path(), b"{").unwrap();
    let (view, cx) = snippet_view(cx, &dir);
    cx.update(|_, app| view.update(app, |v, cx| v.open_snippets(true, cx)));
    cx.run_until_parked();
    type_into(cx, "snippet.editor.name", "test");
    type_into(cx, "snippet.editor.body", "echo test");
    click(cx, "snippets.retry");
    assert_eq!(std::fs::read(store.path()).unwrap(), b"{");
    assert!(cx.debug_bounds("snippets.unreadable").is_some());
    let mut book = SnippetBook::new();
    let first = book.create("saved", "echo saved").unwrap();
    store.save(&book).unwrap();
    click(cx, "snippets.retry");
    assert!(cx.debug_bounds("snippets.unreadable").is_none());
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .snippet_panel()
            .editor()
            .unwrap()
            .body
            .read(app)
            .text()
            .to_string()),
        "echo test"
    );
    click(cx, "snippet.editor.save");
    let saved = store.load().unwrap();
    assert_eq!(saved.len(), 2);
    assert!(saved.get(first).is_some());
}

#[gpui::test]
async fn the_editor_focuses_invalid_input_and_visits_the_optional_delay(cx: &mut TestAppContext) {
    let dir = TempDir::new("snippet-edit-keys");
    let (view, cx, session) = terminal_library(cx, &dir, &SnippetBook::new());
    open_library(cx, &view);
    click(cx, "snippets.new");
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            let editor = view.read(app).snippet_panel().editor().unwrap();
            editor
                .focus_order(app)
                .iter()
                .position(|h| h.is_focused(window))
        })
    };
    let shortcut = |key: &str| format!("{}-{key}", Platform::current().keystroke_modifier());
    click(cx, "snippet.editor.save");
    assert_eq!(focused(cx), Some(0));
    cx.simulate_input("check");
    cx.run_until_parked();
    cx.simulate_keystrokes(&shortcut("s"));
    cx.run_until_parked();
    assert_eq!(focused(cx), Some(1));
    cx.simulate_input("echo ");
    cx.run_until_parked();
    click(cx, "snippet.editor.add-variable");
    assert_eq!(focused(cx), Some(1));
    cx.simulate_input("service");
    cx.simulate_keystrokes("end enter");
    cx.simulate_input("pwd");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .snippet_panel()
            .editor()
            .unwrap()
            .body
            .read(app)
            .text()
            .to_owned()),
        "echo {{service}}\npwd"
    );
    cx.simulate_keystrokes("tab tab tab");
    cx.run_until_parked();
    assert_eq!(focused(cx), Some(4));
    cx.simulate_keystrokes("right tab");
    cx.run_until_parked();
    assert_eq!(focused(cx), Some(5));
    assert!(cx.debug_bounds("snippet.editor.line_delay").is_some());
    cx.simulate_input("10001");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(focused(cx), Some(0));
    click(cx, "snippet.editor.save");
    assert_eq!(focused(cx), Some(5));
    assert!(cx.debug_bounds("snippet.editor.limit").is_some());
    clear_field(cx, "snippet.editor.line_delay", 10);
    cx.simulate_input("280");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.editor.limit").is_none());
    cx.simulate_keystrokes(&shortcut("s"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.editor").is_none());
    let book = shellune_storage::SnippetStore::at(dir.path())
        .load()
        .unwrap();
    assert_eq!(book.len(), 1);
    assert_eq!(book.snippets()[0].line_delay_ms(), 280);
    assert_eq!(
        book.snippets()[0].send_mode(),
        shellune_core::SnippetSendMode::LineByLine
    );
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn escape_close_and_cancel_keep_changed_command_drafts_until_discard(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-edit-cancel");
    let mut book = SnippetBook::new();
    let id = book.create("check", "pwd").unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    click(cx, "snippet.edit.0");
    cx.simulate_keystrokes("end");
    cx.simulate_input(" updated");
    cx.run_until_parked();
    for action in ["escape", "snippet.editor.cancel", "snippets.dialog.close"] {
        if action == "escape" {
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        } else {
            click(cx, action);
        }
        assert!(cx.debug_bounds("snippet.discard").is_some());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("snippet.editor").is_some());
        assert_eq!(
            cx.update(|_, app| view
                .read(app)
                .snippet_panel()
                .editor()
                .unwrap()
                .name
                .read(app)
                .text()
                .to_owned()),
            "check updated"
        );
    }
    click(cx, "snippet.editor.cancel");
    click(cx, "snippet.discard.confirm");
    assert!(cx.debug_bounds("snippet.edit.0").is_some());
    let saved = shellune_storage::SnippetStore::at(dir.path())
        .load()
        .unwrap();
    assert_eq!(saved.get(id).unwrap().name(), "check");
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn template_focus_follows_the_last_required_field_and_its_preview_line(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-long-form");
    let mut book = SnippetBook::new();
    let mut body = (0..13)
        .map(|i| format!("echo {{{{v{i}:test}}}}\n"))
        .collect::<String>();
    body.push_str(&"echo next\n".repeat(20));
    body.push_str("echo {{end}}\n");
    book.create("long", &body).unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let visible = |cx: &mut VisualTestContext, viewport: &'static str, element: &'static str| {
        let area = bounds_of(cx, viewport);
        let field = bounds_of(cx, element);
        assert!(
            field.top() >= area.top() - px(1.) && field.bottom() <= area.bottom() + px(1.),
            "{element} {field:?} outside {area:?}"
        );
    };
    assert_eq!(fill_focus(cx, &view), Some(13));
    visible(cx, "snippet.fill.fields", "snippet.fill.field.13");
    visible(cx, "snippet.fill.preview", "snippet.fill.line.33");
    click(cx, "snippet.fill.confirm");
    assert!(cx.debug_bounds("snippet.fill.missing").is_some());
    cx.simulate_input("测试");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.fill.missing").is_none());
    click(cx, "snippet.fill.copy");
    let mut expected = "echo test\n".repeat(13);
    expected.push_str(&"echo next\n".repeat(20));
    expected.push_str("echo 测试");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(expected)
    );
    assert!(snippet_sent(cx, &view, session).is_empty());
    cx.simulate_keystrokes("tab tab");
    cx.run_until_parked();
    assert_eq!(fill_focus(cx, &view), Some(0));
    visible(cx, "snippet.fill.fields", "snippet.fill.field.0");
    visible(cx, "snippet.fill.preview", "snippet.fill.line.0");
    cx.simulate_keystrokes("end");
    cx.simulate_input(" new");
    cx.run_until_parked();
    click(cx, "snippet.fill.default.0");
    assert_eq!(fill_values(cx, &view).unwrap()[0].1, "test");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.detail").is_some());
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn the_picker_restores_the_query_on_cancel_and_writes_escaped_text_once(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-quick-pick");
    let mut book = SnippetBook::new();
    book.create("template", "echo {{param}}").unwrap();
    book.create("literal", "echo \\{{hidden}}").unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    cx.update(|_, app| view.update(app, |v, cx| v.open_snippet_picker(cx)));
    cx.run_until_parked();
    cx.simulate_input("template");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("snippet.fill").is_some());
    click(cx, "snippet.fill.cancel");
    assert_eq!(
        cx.update(|_, app| view.read(app).snippet_picker_names_for_test()),
        ["template"]
    );
    assert!(snippet_sent(cx, &view, session).is_empty());
    clear_field(cx, "snippet.picker.search", 10);
    cx.simulate_input("literal");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(snippet_sent(cx, &view, session), b"echo {{hidden}}");
}

#[gpui::test]
async fn picker_pages_without_moving_the_query_and_preserves_its_selection_on_reload(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("snippet-picker-reload");
    let mut book = SnippetBook::new();
    let first = book.create("first", "echo first").unwrap();
    for i in 1..25 {
        book.create(format!("check {i:02}"), format!("echo {i}"))
            .unwrap();
    }
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    cx.update(|_, app| view.update(app, |v, cx| v.open_snippet_picker(cx)));
    cx.run_until_parked();
    let search = bounds_of(cx, "snippet.picker.search");
    let rows = bounds_of(cx, "snippet.picker.list");
    let row = bounds_of(cx, "snippet.picker.row.0");
    let page = (rows.size.height / row.size.height).floor() as usize;
    assert_eq!(page, 7);
    cx.simulate_keystrokes("pagedown pagedown pageup");
    cx.run_until_parked();
    let selected = bounds_of(cx, "snippet.picker.row.7");
    assert!(selected.top() >= rows.top() && selected.bottom() <= rows.bottom());
    assert_eq!(search, bounds_of(cx, "snippet.picker.search"));
    // Sync removes the first entry while the chooser is open. Accepting the
    // selection should still insert the command we saw, not its successor.
    book.remove(first).unwrap();
    seed_snippet_book(&dir, &book);
    cx.update(|_, app| view.update(app, |v, cx| v.reload_commands_for_test(cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        snippet_sent(cx, &view, session),
        format!("echo {page}").as_bytes()
    );
}

#[gpui::test]
async fn composition_and_empty_search_do_not_send_or_move_to_another_row(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let dir = TempDir::new("snippet-picker-ime");
    let mut book = SnippetBook::new();
    book.create("查询", "echo first").unwrap();
    book.create("运行", "echo second").unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    cx.update(|_, app| view.update(app, |v, cx| v.open_snippet_picker(cx)));
    cx.run_until_parked();
    let field = cx.update(|_, app| view.read(app).snippet_picker_search().unwrap());
    let search = bounds_of(cx, "snippet.picker.search");
    cx.simulate_input("missing");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(bounds_of(cx, "snippet.picker.search"), search);
    click(cx, "snippet.picker.reset");
    assert!(cx.update(|window, app| field.read(app).focus_handle().is_focused(window)));
    assert_eq!(bounds_of(cx, "snippet.picker.search"), search);
    cx.simulate_keystrokes("down");
    cx.update(|window, app| {
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "cha", None, window, cx);
        });
    });
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    assert!(snippet_sent(cx, &view, session).is_empty());
    assert_eq!(
        cx.update(|_, app| view.read(app).snippet_picker_names_for_test()),
        ["查询", "运行"]
    );
    cx.update(|window, app| field.update(app, |f, cx| f.unmark_text(window, cx)));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(snippet_sent(cx, &view, session), b"echo second");
}

#[gpui::test]
async fn empty_picker_opens_a_new_draft_and_cannot_type_into_the_session(cx: &mut TestAppContext) {
    let dir = TempDir::new("snippet-picker-create");
    let (view, cx, session) = terminal_library(cx, &dir, &SnippetBook::new());
    cx.update(|_, app| view.update(app, |v, cx| v.open_snippet_picker(cx)));
    cx.run_until_parked();
    click(cx, "snippet.picker.create");
    assert!(cx.debug_bounds("snippet.picker").is_none());
    assert!(cx.debug_bounds("snippet.editor.name").is_some());
    cx.simulate_input("new command");
    assert!(snippet_sent(cx, &view, session).is_empty());
}

#[gpui::test]
async fn many_labels_scroll_separately_and_leave_room_for_the_script(cx: &mut TestAppContext) {
    let dir = TempDir::new("snippet-many-tags");
    let mut book = SnippetBook::new();
    let id = book
        .create("Release", "echo {{service}}\n".repeat(20))
        .unwrap();
    let tag = |i: usize| format!("工作空间服务诊断工具与执行记录验证检查-{i:02}");
    book.set_labels(
        id,
        (0..16).map(tag),
        Some(
            shellune_core::GroupPath::parse(
                "Engineering/Production environment/Applications/Deployment",
            )
            .unwrap(),
        ),
    )
    .unwrap();
    let (view, cx, session) = terminal_library(cx, &dir, &book);
    open_library(cx, &view);
    let code = bounds_of(cx, "snippet.detail.code");
    let marks = bounds_of(cx, "snippet.marks.0");
    assert!(
        code.size.height >= marks.size.height * 2.,
        "preview {code:?} labels {marks:?}"
    );
    assert!(code.top() > marks.bottom());
    scroll_fully_into_view(cx, "snippet.marks.0", "snippet.detail.tag.15");
    let visible = bounds_of(cx, "snippet.detail.tag.15");
    assert!(visible.left() >= marks.left() && visible.right() <= marks.right());
    assert!(
        cx.update(|_, app| view.read(app).snippet_panel().preview.offset().y == gpui::Pixels::ZERO)
    );
    click(cx, "snippet.detail.tag.15");
    assert_eq!(
        cx.update(|_, app| view
            .read(app)
            .snippet_panel()
            .tag_filter()
            .map(str::to_owned)),
        Some(tag(15))
    );
    assert!(snippet_sent(cx, &view, session).is_empty());
}
