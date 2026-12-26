//! Editing, filtering and confirming SSH tunnels inside the bottom drawer.
use super::*;

#[gpui::test]
async fn a_tunnel_keeps_invalid_input_visible_and_preserves_the_draft_during_host_selection(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-picker-draft");
    seed(
        &dir.store(),
        (0..144)
            .map(|index| {
                stored_host(
                    &format!("build-{index:03}"),
                    &format!("10.0.1.{index}"),
                    2222,
                    "deploy",
                    None,
                )
            })
            .collect(),
    );
    let (view, cx) = hosts_view(cx, dir.store());
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    cx.run_until_parked();
    right_click(cx, "hosts.row.0");
    click(cx, "host.menu.forwards");
    click(cx, "forwards.new");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_forward_label_for_test("City report", cx);
            view.set_forward_listen_for_test("127.0.0.1", "65536", cx);
            view.set_forward_target_for_test("reports.internal", "443", cx);
            view.save_forward_for_test(cx);
        })
    });
    cx.run_until_parked();
    assert_inside_bounds(
        bounds_of(cx, "forwards.error"),
        bounds_of(cx, "drawer.forwards"),
        "validation",
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_forward_label_for_test("New label", cx)
        })
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("forwards.error").is_some(),
        "renaming does not repair the port"
    );
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_forward_listen_for_test("0.0.0.0", "8443", cx)
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("forwards.error").is_none());
    assert!(cx.debug_bounds("forwards.preview.exposure").is_some());
    let draft = cx.update(|_, app| view.read(app).forward_editor_fields_for_test(app));
    click(cx, "forwards.host");
    assert_inside_bounds(
        bounds_of(cx, "forwards.host.picker"),
        bounds_of(cx, "drawer.forwards"),
        "all host options",
    );
    assert!(cx.debug_bounds("forwards.host.option.100").is_none());
    assert!(cx.debug_bounds("forwards.save_start").is_none());
    tap(cx, "pagedown");
    tap(cx, "pagedown");
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_host_picker_for_test(app))
            .unwrap()
            .1,
        12
    );
    assert_inside_bounds(
        bounds_of(cx, "forwards.host.option.12"),
        bounds_of(cx, "forwards.host.options"),
        "keyboard selection",
    );
    cx.simulate_input("deploy 2222 build-130");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_host_picker_for_test(app))
            .unwrap()
            .2,
        1
    );
    tap(cx, "escape");
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_editor_fields_for_test(app)),
        draft
    );
    click(cx, "forwards.kind.2");
    assert!(cx.debug_bounds("forwards.target").is_none());
    assert!(cx.debug_bounds("forwards.preview.exposure").is_some());
    click(cx, "forwards.kind.1");
    assert!(cx.debug_bounds("forwards.preview.exposure").is_none());
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_editor_fields_for_test(app)),
        draft
    );
    click(cx, "forwards.form.close");
    assert!(cx.debug_bounds("forwards.form").is_none());
}

#[gpui::test]
async fn many_tunnels_share_filters_with_keyboard_selection_and_only_confirm_the_selected_id(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-many");
    let hosts = seed(
        &dir.store(),
        (0..12)
            .map(|i| {
                stored_host(
                    &format!("internal-{i:02}"),
                    &format!("10.1.1.{i}"),
                    22,
                    "ops",
                    None,
                )
            })
            .collect(),
    );
    let mut book = ForwardBook::new();
    let host = hosts.hosts()[4].clone();
    for n in 0..360 {
        let saved = &hosts.hosts()[n % 12];
        let rule = ForwardRule::local(
            saved.id(),
            Endpoint::loopback((41000 + n) as u16).unwrap(),
            Endpoint::new("warehouse.internal", 5432).unwrap(),
        )
        .with_label(Some(format!("Warehouse reports {n:03}")));
        book.insert(rule).unwrap();
    }
    ForwardStore::at(dir.store().root()).save(&book).unwrap();
    let (view, cx) = hosts_view(cx, dir.store());
    cx.simulate_resize(size(px(1120.0), px(720.0)));
    cx.run_until_parked();
    go(cx, GoToForwards);
    let search = bounds_of(cx, "forwards.search");
    assert!(cx.debug_bounds("forwards.row.0").is_some());
    assert!(cx.debug_bounds("forwards.row.100").is_none());
    tap(cx, "end");
    assert_inside_bounds(
        bounds_of(cx, "forwards.row.359"),
        bounds_of(cx, "forwards.list"),
        "end of tunnels",
    );
    assert_eq!(bounds_of(cx, "forwards.search"), search);
    tap(cx, "delete");
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_confirm_for_test())
            .unwrap()
            .0,
        book.rules()[359].id()
    );
    assert_inside_bounds(
        bounds_of(cx, "forwards.confirm.yes"),
        bounds_of(cx, "drawer.forwards"),
        "confirmation",
    );
    tap(cx, "escape");
    assert!(cx.debug_bounds("forwards.confirm").is_none());
    assert_inside_bounds(
        bounds_of(cx, "forwards.row.359"),
        bounds_of(cx, "forwards.list"),
        "restored position",
    );
    click(cx, "forwards.host_filter.choose");
    cx.simulate_input(host.name());
    cx.run_until_parked();
    tap(cx, "enter");
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_visible_count_for_test(app)),
        30
    );
    assert!(cx.debug_bounds("forwards.host.start_all").is_some());
    click(cx, "forwards.search");
    cx.simulate_input("REPORTS 41004");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).forward_visible_count_for_test(app)),
        1
    );
    assert!(cx.debug_bounds("forwards.host.start_all").is_none());
    click(cx, "forwards.mapping.0");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().and_then(|c| c.text()))
            .as_deref(),
        Some("127.0.0.1:41004")
    );
    assert_eq!(
        ForwardStore::at(dir.store().root())
            .load()
            .unwrap()
            .rules()
            .len(),
        360
    );
}

#[gpui::test]
async fn tunnel_batch_waits_for_each_address_and_starts_the_original_group_once(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-review");
    let host = stored_host("edge", "192.0.2.14", 22, "ops", None);
    seed(&dir.store(), vec![host.clone()]);
    let rule = |bind, port| {
        ForwardRule::local(
            host.id(),
            Endpoint::new(bind, port).unwrap(),
            Endpoint::new("orders.internal", 8443).unwrap(),
        )
    };
    let mut book = ForwardBook::new();
    for (listen, port) in [("0.0.0.0", 10001), ("127.0.0.1", 10002), ("::", 10003)] {
        book.insert(rule(listen, port)).unwrap();
    }
    ForwardStore::at(dir.store().root()).save(&book).unwrap();
    let (view, cx) = hosts_view_with_trust(cx, &dir);
    let session = live_remote(cx, &view);
    let mut observed = cx.update(|_, app| {
        view.update(app, |view, _| {
            view.install_listening_forward_for_test(
                session,
                rule("127.0.0.1", 10004),
                "127.0.0.1",
                10004,
            )
        })
    });
    go(cx, GoToForwards);
    click(cx, "forwards.host.start_all");
    assert!(cx.debug_bounds("forwards.exposure.progress").is_some());
    click(cx, "forwards.exposure.confirm");
    assert!(cx.debug_bounds("forwards.exposure").is_some());
    assert!(observed.commands().is_empty());
    click(cx, "drawer.tab.transfers");
    click(cx, "drawer.tab.forwards");
    assert!(cx.debug_bounds("forwards.exposure").is_none());
    assert!(observed.commands().is_empty());
    click(cx, "forwards.host.start_all");
    click(cx, "forwards.exposure.confirm");
    assert!(observed.commands().is_empty());
    click(cx, "forwards.exposure.confirm");
    assert!(cx.debug_bounds("forwards.exposure").is_none());
    assert_eq!(
        observed
            .commands()
            .into_iter()
            .map(|command| match command {
                shellune_ssh::ForwardCommand::Start(spec) => spec.id,
                _ => panic!("unexpected command"),
            })
            .collect::<Vec<_>>(),
        book.rules().iter().map(ForwardRule::id).collect::<Vec<_>>()
    );
}

#[gpui::test]
async fn tunnel_stop_all_leaves_a_new_listener_alone(cx: &mut TestAppContext) {
    let dir = TempDir::new("forward-stop-subset");
    let host = stored_host("reports", "192.0.2.24", 22, "ops", None);
    seed(&dir.store(), vec![host.clone()]);
    let (view, cx) = hosts_view(cx, dir.store());
    let listen = |port| ForwardRule::dynamic(host.id(), Endpoint::loopback(port).unwrap());
    let first = listen(10100);
    let first_id = first.id();
    let second = listen(10101);
    let second_id = second.id();
    let mut first_link = cx.update(|_, app| {
        view.update(app, |view, _| {
            view.install_listening_forward_for_test(SessionId::new(), first, "127.0.0.1", 10100)
        })
    });
    go(cx, GoToForwards);
    click(cx, "forwards.host.stop_all");
    let mut later_link = cx.update(|_, app| {
        view.update(app, |view, cx| {
            cx.notify();
            view.install_listening_forward_for_test(SessionId::new(), second, "127.0.0.1", 10101)
        })
    });
    cx.run_until_parked();
    click(cx, "forwards.stop_all.yes");
    assert_eq!(
        first_link.commands(),
        vec![shellune_ssh::ForwardCommand::Stop { id: first_id }]
    );
    assert!(later_link.commands().is_empty());
    assert!(cx.update(|_, app| view.read(app).forward_listening_for_test(second_id)));
}

#[gpui::test]
async fn moving_a_tab_keeps_its_tunnel_live_and_stoppable_in_the_destination(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("forward-tab-move");
    let host = stored_host("analytics", "192.0.2.25", 22, "ops", None);
    seed(&dir.store(), vec![host.clone()]);
    let rule = ForwardRule::dynamic(host.id(), Endpoint::loopback(15080).unwrap());
    let id = rule.id();
    let mut book = ForwardBook::new();
    book.insert(rule.clone()).unwrap();
    ForwardStore::at(dir.store().root()).save(&book).unwrap();
    let source = cx.add_window(|_, cx| {
        ShelluneView::with_secrets_for_test(
            cx,
            Workspace::new(),
            dir.store(),
            Arc::new(shellune_storage::MemorySecrets::new()),
        )
    });
    let mut first = gpui::VisualTestContext::from_window(source.into(), cx);
    first.simulate_resize(design_window());
    first.run_until_parked();
    let view = source.root(&mut first).unwrap();
    let session = live_remote(&mut first, &view);
    let mut observed = first.update(|_, app| {
        view.update(app, |view, cx| {
            let link = view.install_listening_forward_for_test(session, rule, "127.0.0.1", 15080);
            let tab = view.workspace().tab_of_session(session).unwrap();
            view.move_tab_to_new_window_for_test(tab, cx);
            link
        })
    });
    first.run_until_parked();
    let target = first.update(|_, app| {
        assert!(!view.read(app).forward_listening_for_test(id));
        crate::app::AppHub::sibling_windows(view.read(app).window_id_for_test(), &dir.path(), app)
            [0]
        .2
    });
    let mut second = gpui::VisualTestContext::from_window(target.into(), cx);
    second.simulate_resize(design_window());
    second.run_until_parked();
    let moved = target.root(&mut second).unwrap();
    assert!(second.update(|_, app| moved.read(app).forward_listening_for_test(id)));
    assert!(observed.commands().is_empty());
    go(&mut second, GoToForwards);
    click(&mut second, "forwards.start.0");
    assert_eq!(
        observed.commands(),
        vec![shellune_ssh::ForwardCommand::Stop { id }]
    );
}
