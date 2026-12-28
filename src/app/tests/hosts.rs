//! The saved hosts and groups: nothing is lost by a refused write, an import or a delete.

use super::*;

/// A configuration with one plain host, one host with an unapplied directive and one
/// host that would need a jump host.
const IMPORT_CONFIG: &str = "\
Host web
    HostName web.example.org
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_ed25519

Host db
    HostName 10.0.0.6
    User postgres
    ServerAliveInterval 30

Host through-bastion
    HostName internal.example.org
    User root
    ProxyJump bastion.example.org
";

/// A text file as Windows tools save it: UTF-16LE with a byte-order mark.
fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// The rows the open import dialog reviews: name, target, group, chosen.
fn review_rows(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, String, Option<String>, bool)> {
    cx.update(|_window, app| {
        view.read(app)
            .import_state()
            .review()
            .expect("the source was read")
            .rows()
            .iter()
            .map(|row| {
                let candidate = row.candidate();
                (
                    candidate.name().to_owned(),
                    candidate.target(),
                    candidate.group().map(ToString::to_string),
                    row.is_selected(),
                )
            })
            .collect()
    })
}

/// Opens the import dialog on a client's file and reads it.
fn preview_client(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    client: shellune_storage::ImportClient,
    path: &std::path::Path,
) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_client_import_for_test(client, &path.display().to_string(), cx);
        });
    });
    cx.run_until_parked();
    click(cx, "hosts.import.preview");
}

fn refused_toast(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).toast_entries())
        .iter()
        .any(|(tone, title)| *tone == Tone::Danger && title == copy::ENGLISH_GUARD.refused_title)
}

#[gpui::test]
async fn a_write_that_the_platform_refuses_keeps_the_list_and_reports_the_reason(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("write-fail");
    let store = dir.store();
    seed(
        &store,
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );

    let (view, cx) = hosts_view(cx, store);

    // The data directory becomes a file: the next save cannot even create the
    // directory it would write into.
    std::fs::remove_dir_all(dir.path()).expect("the directory is removed");
    std::fs::write(dir.path(), "not a directory").expect("the path becomes a file");

    click(cx, "hosts.new");
    type_into(cx, "hosts.field.name", "db");
    type_into(cx, "hosts.field.address", "10.0.0.6");
    type_into(cx, "hosts.field.user", "postgres");
    click(cx, "hosts.save");

    cx.update(|_window, app| {
        let view = view.read(app);
        assert_eq!(
            view.book().hosts().len(),
            1,
            "a failed write must not add the host to the list"
        );
        assert_eq!(view.book().hosts()[0].name(), "web");
        let message = view
            .hosts_state()
            .message()
            .expect("the failure is explained");
        assert!(message.failed());
        assert!(
            message.text().contains("could not be created")
                || message.text().contains("could not be written"),
            "the reason comes from the layer that failed: {}",
            message.text()
        );
        assert_eq!(
            view.workspace().state(Destination::Hosts),
            SectionState::Populated,
            "the list still shows what the file really holds"
        );
    });
    assert!(cx.debug_bounds("hosts.message").is_some());
}

#[gpui::test]
async fn deleting_a_host_asks_first_and_the_file_follows(cx: &mut TestAppContext) {
    let dir = TempDir::new("delete");
    let store = dir.store();
    seed(
        &store,
        vec![
            stored_host("web", "10.0.0.5", 22, "deploy", None),
            stored_host("db", "10.0.0.6", 22, "postgres", None),
        ],
    );

    let (view, cx) = hosts_view(cx, store);

    click(cx, "hosts.more.0");
    click(cx, "host.menu.delete");
    assert!(
        cx.debug_bounds("hosts.confirm").is_some(),
        "deleting asks first"
    );
    cx.update(|_window, app| {
        assert_eq!(
            view.read(app).book().hosts().len(),
            2,
            "a question deletes nothing"
        );
    });

    click(cx, "hosts.confirm.cancel");
    assert!(
        cx.update(|_window, app| view.read(app).hosts_state().pending_delete().is_none()),
        "cancelling drops the question"
    );
    assert!(
        cx.debug_bounds("hosts.list.2").is_some(),
        "cancelling keeps both hosts listed"
    );

    // The question is the shared dialog over a dimmed page: the way out comes first and
    // the removal last, and Escape is a way out that deletes nothing (R5).
    click(cx, "hosts.more.0");
    click(cx, "host.menu.delete");
    assert!(
        cx.debug_bounds("hosts.confirm.backdrop").is_some(),
        "the deletion question dims the page behind it"
    );
    let keep = bounds_of(cx, "hosts.confirm.cancel");
    let remove = bounds_of(cx, "hosts.confirm.delete");
    assert!(
        keep.origin.x < remove.origin.x || keep.origin.y < remove.origin.y,
        "the removal is the last action: keep {keep:?}, delete {remove:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).hosts_state().pending_delete().is_none()),
        "Escape drops the question"
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).book().hosts().len()),
        2,
        "Escape deletes nothing"
    );

    click(cx, "hosts.more.0");
    click(cx, "host.menu.delete");
    click(cx, "hosts.confirm.delete");
    cx.update(|_window, app| {
        let view = view.read(app);
        assert_eq!(view.book().hosts().len(), 1);
        assert_eq!(view.workspace().item_count(Destination::Hosts), 1);
        let message = view.hosts_state().message().expect("the result is stated");
        assert!(!message.failed());
    });
    assert!(
        cx.debug_bounds("hosts.list.1").is_some(),
        "one host is left in the list"
    );
    let reloaded = HostStore::at(dir.path()).load().expect("the file loads");
    assert_eq!(reloaded.hosts().len(), 1, "the deletion reached the file");

    // The boundary: the last host can be deleted too, and an empty book is a real
    // result, not a missing capability.
    click(cx, "hosts.more.0");
    click(cx, "host.menu.delete");
    click(cx, "hosts.confirm.delete");
    cx.update(|_window, app| {
        let workspace = view.read(app).workspace();
        assert_eq!(workspace.state(Destination::Hosts), SectionState::Empty);
        assert_eq!(workspace.item_count(Destination::Hosts), 0);
    });
    assert!(
        cx.debug_bounds("hosts.empty").is_some(),
        "an empty book explains itself instead of listing nothing"
    );
    let reloaded = HostStore::at(dir.path())
        .load()
        .expect("an empty book loads");
    assert_eq!(reloaded.hosts().len(), 0);
}

#[gpui::test]
async fn each_client_source_previews_the_sessions_as_its_file_holds_them(cx: &mut TestAppContext) {
    use shellune_storage::ImportClient;
    let dir = TempDir::new("import-clients");
    let source = TempDir::new("import-clients-src");
    let (view, cx) = hosts_view(cx, dir.store());

    // PuTTY: a .reg export, as regedit writes it (UTF-16LE).
    let reg = source.path().join("putty.reg");
    std::fs::write(
        &reg,
        utf16le(
            "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\db%20primary]\r\n\
\"HostName\"=\"db1.example.com\"\r\n\
\"PortNumber\"=dword:00000d3d\r\n\
\"Protocol\"=\"ssh\"\r\n\
\"UserName\"=\"postgres\"\r\n\
\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\router]\r\n\
\"HostName\"=\"192.168.0.1\"\r\n\
\"PortNumber\"=dword:00000017\r\n\
\"Protocol\"=\"telnet\"\r\n\
\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\raw]\r\n\
\"HostName\"=\"10.0.0.1\"\r\n\
\"Protocol\"=\"raw\"\r\n",
        ),
    )
    .expect("the export is written");
    preview_client(&view, cx, ImportClient::Putty, &reg);
    assert_eq!(
        review_rows(&view, cx),
        vec![
            (
                "db primary".to_owned(),
                "postgres@db1.example.com:3389".to_owned(),
                None,
                true
            ),
            ("router".to_owned(), "192.168.0.1:23".to_owned(), None, true),
        ]
    );
    assert!(
        cx.debug_bounds("hosts.import.skipped").is_some(),
        "the raw session is listed as not imported, with why"
    );

    // Xshell: a session folder whose sub-folders become groups.
    let xshell = source.path().join("xshell");
    std::fs::create_dir_all(xshell.join("Prod").join("Web")).expect("folders");
    std::fs::write(
        xshell.join("Prod").join("Web").join("web-1.xsh"),
        utf16le("[CONNECTION]\r\nHost=10.0.1.1\r\nPort=2222\r\nProtocol=SSH\r\n[CONNECTION:AUTHENTICATION]\r\nUserName=deploy\r\nPassword=ENCRYPTED\r\n"),
    )
    .expect("a session");
    preview_client(&view, cx, ImportClient::Xshell, &xshell);
    assert_eq!(
        review_rows(&view, cx),
        vec![(
            "web-1".to_owned(),
            "deploy@10.0.1.1:2222".to_owned(),
            Some("Prod/Web".to_owned()),
            true
        )]
    );

    // MobaXterm: SubRep folders, and a session type that is not imported.
    let moba = source.path().join("export.mxtsessions");
    std::fs::write(
        &moba,
        b"[Bookmarks]\r\nSubRep=\r\nImgNum=42\r\n\r\n[Bookmarks_1]\r\nSubRep=Clients\\Acme\r\nImgNum=41\r\nacme-ssh=#109#0%203.0.113.5%2022%acme%%-1%-1%%%%%0%0%0%%%-1%0%0%0%%1080%%0%0%1#MobaFont%10#0# #-1\r\nacme-rdp=#91#4%203.0.113.6%3389%admin%%-1%0#MobaFont#0# #-1\r\nacme-ftp=#130#6%203.0.113.7%21%%#MobaFont#0# #-1\r\n",
    )
    .expect("the export is written");
    preview_client(&view, cx, ImportClient::MobaXterm, &moba);
    assert_eq!(
        review_rows(&view, cx),
        vec![
            (
                "acme-ssh".to_owned(),
                "acme@203.0.113.5:2022".to_owned(),
                Some("Clients/Acme".to_owned()),
                true
            ),
            (
                "acme-rdp".to_owned(),
                "admin@203.0.113.6:3389".to_owned(),
                Some("Clients/Acme".to_owned()),
                true
            ),
        ]
    );

    // SecureCRT: a session folder; the default session and folder data are not hosts.
    let crt = source.path().join("crt");
    std::fs::create_dir_all(crt.join("Core")).expect("folders");
    std::fs::write(
        crt.join("Default.ini"),
        b"S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=\r\n",
    )
    .expect("default");
    std::fs::write(
        crt.join("Core").join("gw.ini"),
        b"S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=gw.example\r\nS:\"Username\"=net\r\nD:\"[SSH2] Port\"=00000016\r\nS:\"Password V2\"=02:abcdef\r\n",
    )
    .expect("a session");
    preview_client(&view, cx, ImportClient::SecureCrt, &crt);
    assert_eq!(
        review_rows(&view, cx),
        vec![(
            "gw".to_owned(),
            "net@gw.example:22".to_owned(),
            Some("Core".to_owned()),
            true
        )]
    );

    // CSV, chosen and typed the way a person does.
    let csv = source.path().join("hosts.csv");
    std::fs::write(
        &csv,
        "name,protocol,host,port,user,group,tags,identity_file\n\
         lab-vnc,vnc,192.168.1.30,5901,,Lab,,\n\
         console,serial,COM3,115200,,Lab,,\n",
    )
    .expect("the file is written");
    click(cx, "hosts.import.source.csv");
    assert!(
        cx.update(|_window, app| view.read(app).import_state().review().is_none()),
        "another source drops what the last one showed"
    );
    assert!(
        cx.debug_bounds("hosts.import.csv").is_some(),
        "the columns are named"
    );
    type_into(cx, "hosts.import.path", &csv.display().to_string());
    click(cx, "hosts.import.preview");
    assert_eq!(
        review_rows(&view, cx),
        vec![
            (
                "lab-vnc".to_owned(),
                "192.168.1.30:5901".to_owned(),
                Some("Lab".to_owned()),
                true
            ),
            (
                "console".to_owned(),
                "COM3".to_owned(),
                Some("Lab".to_owned()),
                true
            ),
        ]
    );
    assert!(
        cx.update(|_window, app| view.read(app).book().records().is_empty()),
        "a preview writes nothing"
    );
    assert!(!dir.file().exists(), "a preview creates no host file");
}

#[gpui::test]
async fn a_client_import_whose_write_fails_puts_every_file_back(cx: &mut TestAppContext) {
    let dir = TempDir::new("import-client-fail");
    let source = TempDir::new("import-client-fail-src");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    let before = std::fs::read(dir.file()).expect("the host file reads");
    let csv = source.path().join("hosts.csv");
    std::fs::write(
        &csv,
        "name,host,user,group\nnew-1,10.0.0.2,ops,New/Sub\nnew-2,10.0.0.3,ops,\n",
    )
    .expect("the file is written");
    let (view, cx) = hosts_view(cx, dir.store());
    preview_client(&view, cx, shellune_storage::ImportClient::Csv, &csv);

    // The groups file cannot be written: the import touches hosts and groups, and
    // neither may change without the other.
    let groups = dir.path().join(shellune_storage::GROUP_FILE_NAME);
    let _ = std::fs::remove_file(&groups);
    std::fs::create_dir(&groups).expect("the groups path blocks the write");
    click(cx, "hosts.import.apply");
    cx.update(|_window, app| {
        let view = view.read(app);
        let error = view.import_state().error().expect("the failure is shown");
        assert!(error.contains("Nothing was imported"), "{error}");
        assert!(
            view.import_state().keeps_preview(),
            "the same rows can be imported again"
        );
        assert_eq!(view.book().records().len(), 1, "nothing was added");
        assert!(
            !view
                .groups()
                .contains(&GroupPath::parse("New/Sub").expect("a path"))
        );
    });
    assert_eq!(
        std::fs::read(dir.file()).expect("reads"),
        before,
        "the host file is as it was"
    );

    std::fs::remove_dir(&groups).expect("the blocker is removed");
    click(cx, "hosts.import.apply");
    assert_eq!(dir.store().load().expect("reads").records().len(), 3);
    assert!(
        shellune_storage::GroupStore::at(dir.path())
            .load()
            .expect("the groups read")
            .contains(&GroupPath::parse("New/Sub").expect("a path"))
    );
}

#[gpui::test]
async fn deleting_a_group_moves_its_hosts_and_never_deletes_one(cx: &mut TestAppContext) {
    let dir = TempDir::new("group-delete");
    let store = dir.store();
    seed_many(&store, 20);
    let (view, cx) = hosts_view(cx, store);

    // Its menu holds the keys while it is open, and Escape gives them back to what had
    // them: the search with its text, or the list.
    click(cx, "hosts.search");
    let search = cx.update(|window, app| window.focused(app).expect("the search"));
    let list = cx.update(|_, app| {
        let view = view.read(app);
        view.destination_focus(Destination::Hosts).clone()
    });
    for (before, name) in [(search, "the search"), (list, "the list")] {
        cx.update(|window, _| window.focus(&before));
        redraw(cx);
        right_click(cx, "hosts.tree.0");
        for key in ["x", "down", "enter"] {
            press_key(cx, key);
        }
        assert!(cx.debug_bounds("hosts.group.menu").is_some(), "{name}");
        press_key(cx, "escape");
        redraw(cx);
        assert!(cx.debug_bounds("hosts.group.menu").is_none(), "{name}");
        assert!(cx.update(|window, _| before.is_focused(window)), "{name}");
        assert_eq!(destination_of(&view, cx), Destination::Hosts, "{name}");
    }
    assert_eq!(
        cx.update(|_, app| view.read(app).hosts_state().search().to_owned()),
        ""
    );

    // The keyboard reaches the row's "⋯" with Tab, sees it there, and gets back to it.
    hover(cx, "hosts.search");
    assert!(cx.debug_bounds("hosts.tree.0.actions.hidden").is_some());
    click(cx, "hosts.search");
    press_key(cx, "shift-tab");
    assert!(cx.debug_bounds("hosts.tree.0.actions.shown").is_some());
    press_key(cx, "tab");
    tap(cx, "enter");
    assert!(cx.debug_bounds("hosts.group.menu").is_some());
    press_key(cx, "escape");
    assert!(cx.debug_bounds("hosts.group.menu").is_none());
    press_key(cx, "shift-tab");
    press_key(cx, "f2");
    assert!(cx.debug_bounds("hosts.group.name").is_some());
    click(cx, "hosts.group.cancel");

    // A group is renamed or deleted from its own right-click menu (ADR-3).
    right_click(cx, "hosts.tree.0");
    assert!(cx.debug_bounds("hosts.group.menu").is_some());
    click(cx, "hosts.group.delete.open");
    assert!(
        cx.debug_bounds("hosts.group.delete").is_some(),
        "deleting a group asks where the hosts go first"
    );
    assert!(
        cx.debug_bounds("hosts.group.destination").is_some(),
        "the confirmation has a destination field"
    );
    type_into(cx, "hosts.group.destination", "Staging");
    click(cx, "hosts.group.confirm");

    cx.update(|_window, app| {
        let view = view.read(app);
        assert_eq!(view.book().hosts().len(), 20, "no host was deleted");
        let deleted = GroupPath::parse("Prod").expect("a valid path");
        assert!(
            !view.groups().contains(&deleted),
            "the group is gone from the tree"
        );
        let destination = GroupPath::parse("Staging").expect("a valid path");
        assert_eq!(
            view.book().hosts_under_group(&destination).len(),
            16,
            "the twelve hosts under the deleted branch moved to a destination that already held four"
        );
    });
}

#[gpui::test]
async fn a_newer_group_file_refuses_every_save_and_only_a_real_read_lifts_it(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("guard-groups");
    let alpha = stored_host("alpha", "10.0.0.1", 22, "root", None);
    seed(&dir.store(), vec![alpha.clone()]);
    let rule = ForwardRule::local(
        alpha.id(),
        Endpoint::new("127.0.0.1", 15_432).expect("listen"),
        Endpoint::loopback(5432).expect("target"),
    );
    let rule_id = rule.id();
    let mut rules = ForwardBook::new();
    rules.insert(rule).expect("rule");
    ForwardStore::at(dir.path()).save(&rules).expect("rules");
    // A newer Shellune wrote the group tree.
    std::fs::write(
        dir.path().join(shellune_storage::GROUP_FILE_NAME),
        r#"{"version":99,"groups":[],"something_new":true}"#,
    )
    .expect("the newer file is written");
    let config = dir.path().join("config");
    std::fs::write(&config, IMPORT_CONFIG).expect("the test writes the configuration");
    let before = guarded_files(&dir);

    let (view, cx) = hosts_view(cx, dir.store());
    let reason = refusal(&view, cx).expect("saving is refused while the tree is unreadable");
    assert!(
        reason.contains("groups"),
        "the reason names the data set: {reason}"
    );
    assert!(
        cx.debug_bounds("hosts.guard").is_some(),
        "the list says why and offers to read again"
    );
    assert!(cx.debug_bounds("hosts.guard.retry").is_some());
    assert_eq!(
        host_names(&view, cx),
        vec!["alpha"],
        "the hosts are still listed"
    );

    // A new host.
    click(cx, "hosts.new");
    assert!(
        cx.debug_bounds("hosts.guard.form").is_some(),
        "the form says it before anything is typed"
    );
    type_into(cx, "hosts.field.name", "beta");
    type_into(cx, "hosts.field.address", "10.0.0.2");
    type_into(cx, "hosts.field.user", "root");
    click(cx, "hosts.save");
    assert!(
        cx.debug_bounds("hosts.editor").is_some(),
        "the form stays with what was typed"
    );
    assert!(refused_toast(&view, cx), "the refusal is said");
    assert_eq!(host_names(&view, cx), vec!["alpha"]);
    cx.update(|_window, app| view.update(app, |view, cx| view.close_host_editor_for_test(cx)));
    cx.run_until_parked();

    // An edit of a saved host.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.edit_connection_for_test(alpha.id(), cx)
        });
    });
    cx.run_until_parked();
    clear_field(cx, "hosts.field.address", "10.0.0.1".len());
    type_into(cx, "hosts.field.address", "10.0.0.9");
    click(cx, "hosts.save");
    assert!(cx.debug_bounds("hosts.editor").is_some());
    cx.update(|_window, app| view.update(app, |view, cx| view.close_host_editor_for_test(cx)));
    cx.run_until_parked();

    // A favourite, which writes the host file too.
    toggle_favorite(&view, cx, alpha.id());
    assert!(
        !cx.update(|_window, app| view.read(app).book().is_favorite(alpha.id())),
        "the mark is not taken on while the file is not written"
    );

    // A new group.
    click(cx, "hosts.group.new");
    assert!(cx.debug_bounds("hosts.group.guard").is_some());
    type_into(cx, "hosts.group.name", "Prod");
    click(cx, "hosts.group.confirm");
    let group_error = cx.update(|_window, app| {
        view.read(app)
            .hosts_state()
            .group_editor()
            .and_then(|editor| editor.error().map(str::to_owned))
    });
    assert!(
        group_error
            .as_deref()
            .is_some_and(|error| error.contains("groups")),
        "the dialog says why: {group_error:?}"
    );
    click(cx, "hosts.group.cancel");

    // A forwarding rule.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.edit_forward_for_test(rule_id, cx);
            view.set_forward_listen_for_test("127.0.0.1", "15433", cx);
            view.save_forward_for_test(cx);
        });
    });
    cx.run_until_parked();
    right_click(cx, "hosts.row.0");
    click(cx, "host.menu.forwards");
    assert!(
        cx.debug_bounds("forwards.guard").is_some(),
        "the forwarding list says why too"
    );
    click(cx, "drawer.close");

    // An import.
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.open_import_for_test(&config.display().to_string(), cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("hosts.import.guard").is_some());
    click(cx, "hosts.import.preview");
    // The notifications of the refusals above sit over the panel's corner until
    // they go.
    for _ in 0..3 {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();
    }
    click(cx, "hosts.import.apply");
    let import_error =
        cx.update(|_window, app| view.read(app).import_state().error().map(str::to_owned));
    assert!(
        import_error
            .as_deref()
            .is_some_and(|error| error.contains("groups")),
        "the import says why: {import_error:?}"
    );
    assert_eq!(host_names(&view, cx), vec!["alpha"]);

    assert_eq!(
        guarded_files(&dir),
        before,
        "no data file was written while one could not be read"
    );

    // Retrying while the file is still newer keeps the refusal.
    cx.update(|_window, app| view.update(app, |view, cx| view.close_import_for_test(cx)));
    cx.run_until_parked();
    click(cx, "hosts.guard.retry");
    assert!(refusal(&view, cx).is_some());

    // A tree this build reads lifts it, and saving works again.
    std::fs::remove_file(dir.path().join(shellune_storage::GROUP_FILE_NAME))
        .expect("the newer file is removed");
    click(cx, "hosts.guard.retry");
    assert_eq!(refusal(&view, cx), None);
    toggle_favorite(&view, cx, alpha.id());
    assert!(
        dir.store()
            .load()
            .expect("the hosts read")
            .is_favorite(alpha.id()),
        "the next save reaches the file"
    );
}
