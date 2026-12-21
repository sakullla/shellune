//! Monitor as its own terminal tool panel, this machine's monitor behind local tabs, and
//! the panel's readability (R1, R2, R3, R6, R7).

use super::*;
use crate::app::monitor::{MonitorDropdown, MonitorTab, ProcessSortKey};
use shellune_core::monitor::{
    DiskMountUsage, HostSystemInfo, MemoryUsage, NetInterfaceRate, ProcessAction, ProcessEntry,
    ResourceSnapshot,
};

/// A window at `window`'s size drawing `locale` at `zoom`, with one saved host, on the
/// hosts page; `before` runs on the view before anything is connected.
fn monitor_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
    zoom: Zoom,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("monitor-ux");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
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
    vcx.run_until_parked();
    redraw(vcx);
    // The directory is kept for the window's life.
    std::mem::forget(dir);
    (view, vcx)
}

/// A display-only local terminal tab, shown.
fn local_tab(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> SessionId {
    let id = vcx.update(|window, app| {
        view.update(app, |view, cx| {
            view.attach_local_session_for_test(b"$ ", Some(window), cx)
        })
    });
    vcx.run_until_parked();
    redraw(vcx);
    show_remote_terminal(vcx, view, id);
    redraw(vcx);
    id
}

fn open_monitor_from_tools(vcx: &mut VisualTestContext) {
    click(vcx, "session.more");
    click(vcx, "session.more.tools");
    click(vcx, "session.more.monitor");
    redraw(vcx);
}

fn monitor_open(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).monitor_side_panel_open_for_test())
}

fn process(pid: u32, name: &str, cpu: Option<f32>) -> ProcessEntry {
    ProcessEntry {
        pid,
        ppid: Some(1),
        user: "dev".to_owned(),
        state: "S".to_owned(),
        cpu_percent: cpu,
        mem_percent: Some(1.0),
        rss_kib: Some(4096),
        elapsed: Some("00:10".to_owned()),
        command: name.to_owned(),
        command_line: format!("/usr/bin/{name} --serve"),
    }
}

fn snapshot(at_ms: u64) -> ResourceSnapshot {
    ResourceSnapshot {
        captured_at_ms: at_ms,
        host: HostSystemInfo {
            hostname: Some("this-machine".to_owned()),
            os_name: Some("TestOS 1.0".to_owned()),
            kernel: Some("Kernel 1.0".to_owned()),
            arch: Some("arm64".to_owned()),
            uptime_secs: Some(3_600),
            load_avg: if cfg!(windows) {
                None
            } else {
                Some([0.5, 0.4, 0.3])
            },
            cpu_cores: Some(8),
        },
        cpu_percent: Some(12.5),
        cpu_breakdown: None,
        memory: Some(MemoryUsage {
            total_bytes: 16 << 30,
            used_bytes: 8 << 30,
            available_bytes: 8 << 30,
            cached_bytes: Some(2 << 30),
            usage_percent: 50.0,
        }),
        swap: None,
        disks: vec![
            DiskMountUsage {
                filesystem: "/dev/disk1".to_owned(),
                mount_point: "/System/Volumes/VM".to_owned(),
                total_bytes: 100,
                used_bytes: 10,
                available_bytes: 90,
                usage_percent: 10.0,
            },
            DiskMountUsage {
                filesystem: "/dev/disk2".to_owned(),
                mount_point: "/".to_owned(),
                total_bytes: 1000,
                used_bytes: 400,
                available_bytes: 600,
                usage_percent: 40.0,
            },
        ],
        net: vec![NetInterfaceRate {
            name: "en0".to_owned(),
            rx_bytes_total: 1000,
            tx_bytes_total: 500,
            rx_bytes_per_sec: Some(2048.0),
            tx_bytes_per_sec: None,
        }],
    }
}

/// Monitor is a Tools entry for SSH and local terminal tabs and absent for serial; it
/// opens with its own header and never as a segment of the AI/Notes header (R1).
#[gpui::test]
async fn monitor_is_a_tools_entry_for_ssh_and_local_tabs_only(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);

    // The AI/Notes header never offers Monitor, even where Monitor is available.
    let ssh = live_remote(vcx, &view);
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert!(vcx.debug_bounds("side_panel.segmented").is_some());
    assert!(vcx.debug_bounds("side.switch_monitor").is_none());
    assert!(vcx.debug_bounds("side.segment.monitor").is_none());
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();

    // SSH tab: Tools → Monitor opens it with the host as its target; repeating closes it.
    assert!(vcx.update(|_window, app| view.read(app).session_more_tools_has_monitor_for_test(ssh)));
    open_monitor_from_tools(vcx);
    assert!(monitor_open(vcx, &view));
    assert!(vcx.debug_bounds("monitor.header").is_some());
    assert!(vcx.debug_bounds("monitor.header.target").is_some());
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_source_kind_for_test(ssh)),
        Some(crate::app::monitor::MonitorSourceKind::Ssh)
    );
    open_monitor_from_tools(vcx);
    assert!(
        !monitor_open(vcx, &view),
        "the Tools entry toggles the panel"
    );

    // Local tab: the same entry monitors this machine.
    let local = local_tab(vcx, &view);
    assert!(vcx.update(|_window, app| {
        view.read(app)
            .session_more_tools_has_monitor_for_test(local)
    }));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_source_kind_for_test(local)),
        Some(crate::app::monitor::MonitorSourceKind::Local)
    );
    open_monitor_from_tools(vcx);
    assert!(monitor_open(vcx, &view));
    click(vcx, "monitor.side.close");
    assert!(!monitor_open(vcx, &view));

    // Serial tab: no entry, no palette command, no shortcut.
    let (link, _device, _peer) = scripted_serial();
    let serial = mount_scripted_serial(&view, vcx, "bench", "/dev/ttyFAKE0", false, link);
    show_remote_terminal(vcx, &view, serial);
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_source_kind_for_test(serial)),
        None
    );
    assert!(!vcx.update(|_window, app| {
        view.read(app)
            .session_more_tools_has_monitor_for_test(serial)
    }));
    assert!(!vcx.update(|_window, app| view.read(app).monitor_available_for_active_for_test()));
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    assert!(!monitor_open(vcx, &view));
}

/// Monitor, AI and Notes share the right side one at a time, and each comes back as it
/// was left: the AI draft, the notes page, and the monitor's sub-tab, filter, sort and
/// trend history (R1).
#[gpui::test]
async fn monitor_ai_and_notes_take_turns_and_keep_their_state(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    let id = live_remote(vcx, &view);
    let ai_open = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test())
    };
    let notes_open = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_side_panel_open_for_test())
    };

    // AI with a draft, then Monitor by its shortcut action: AI makes way.
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_ai_prompt_for_test("check disk usage", cx)
        });
    });
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(monitor_open(vcx, &view));
    assert!(!ai_open(vcx));

    // Leave the monitor somewhere particular.
    click(vcx, "monitor.tab.processes");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_set_filter_texts_for_test("nginx", "", cx);
            let st = v.monitor_state_mut_for_test(id);
            st.toggle_process_sort(ProcessSortKey::Mem);
            st.apply_resource_snapshot(snapshot(1_000));
            st.apply_processes(vec![process(10, "nginx", Some(1.0))]);
            cx.notify();
        });
    });
    redraw(vcx);

    // The sidebar toggle brings AI back in Monitor's place, with its draft.
    click(vcx, "session.sidebar");
    redraw(vcx);
    assert!(ai_open(vcx));
    assert!(!monitor_open(vcx, &view));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("check disk usage")
    );

    // Monitor again: the same sub-tab, filter, sort and trend history.
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(monitor_open(vcx, &view));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_active_tab_for_test()),
        Some(MonitorTab::Processes)
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_filter_texts_for_test(app))
            .0,
        "nginx"
    );
    let (sort, history) = vcx.update(|_window, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        (st.process_sort_key, st.sampler.history().len())
    });
    assert_eq!(sort, ProcessSortKey::Mem);
    assert_eq!(history, 1);

    // Notes takes its turn too, and the sidebar returns to Notes after Monitor.
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    assert!(!monitor_open(vcx, &view));
    click(vcx, "session.sidebar");
    redraw(vcx);
    assert!(ai_open(vcx));
    click(vcx, "ai.side.switch_notes");
    redraw(vcx);
    assert!(notes_open(vcx));
    open_monitor_from_tools(vcx);
    assert!(monitor_open(vcx, &view));
    assert!(!notes_open(vcx));
    click(vcx, "session.sidebar");
    redraw(vcx);
    assert!(
        notes_open(vcx),
        "the sidebar reopens the page last used: Notes"
    );
    assert!(!monitor_open(vcx, &view));
}

/// With AI and Notes both off, the bar has no sidebar toggle even though Monitor is
/// available from Tools (R1).
#[gpui::test]
async fn the_sidebar_toggle_is_absent_without_ai_and_notes(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_ai_enabled(false, cx);
            v.set_notes_enabled(false, cx);
        });
    });
    let id = live_remote(vcx, &view);
    redraw(vcx);
    assert!(vcx.debug_bounds("session.sidebar").is_none());
    assert!(vcx.update(|_window, app| view.read(app).session_more_tools_has_monitor_for_test(id)));
    open_monitor_from_tools(vcx);
    assert!(monitor_open(vcx, &view));
}

/// On a local tab: KILL (or End process) asks first, naming the PID and the name; Cancel
/// sends nothing; Confirm ends only the test's own child. Shellune itself gets an extra
/// warning even for a gentle action (R2).
#[gpui::test]
async fn local_process_actions_confirm_name_the_target_and_warn_on_shellune(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    let id = local_tab(vcx, &view);
    open_monitor_from_tools(vcx);
    assert!(monitor_open(vcx, &view));
    click(vcx, "monitor.tab.processes");

    let mut child = if cfg!(windows) {
        std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
    } else {
        std::process::Command::new("sleep").arg("60").spawn()
    }
    .expect("a child process to act on");
    let child_pid = child.id();
    let own_pid = std::process::id();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id).apply_processes(vec![
                process(child_pid, "sleep", Some(0.0)),
                process(own_pid, "shellune", Some(1.0)),
            ]);
            cx.notify();
        });
    });
    redraw(vcx);

    let row: &'static str = Box::leak(format!("monitor.process.{child_pid}").into_boxed_str());
    click(vcx, row);
    redraw(vcx);
    let destructive = if cfg!(windows) {
        assert!(vcx.debug_bounds("monitor.process.actions").is_none());
        "monitor.process.end"
    } else {
        scroll_wholly_into_view(vcx, "monitor.processes.list", "monitor.process.actions");
        click(vcx, "monitor.process.actions");
        redraw(vcx);
        assert!(vcx.debug_bounds("monitor.process.sig.term").is_some());
        assert!(vcx.debug_bounds("monitor.process.end").is_none());
        "monitor.process.sig.kill"
    };
    scroll_wholly_into_view(vcx, "monitor.processes.list", destructive);
    click(vcx, destructive);
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)));
    assert!(vcx.debug_bounds("monitor.confirm.title").is_some());
    click(vcx, "monitor.confirm.cancel");
    redraw(vcx);
    assert!(!vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_process_action_count_for_test()),
        0,
        "Cancel sends nothing"
    );
    assert!(child.try_wait().expect("child status").is_none());

    // Confirm: exactly the child ends.
    if !cfg!(windows) {
        scroll_wholly_into_view(vcx, "monitor.processes.list", "monitor.process.actions");
        click(vcx, "monitor.process.actions");
        redraw(vcx);
    }
    scroll_wholly_into_view(vcx, "monitor.processes.list", destructive);
    click(vcx, destructive);
    redraw(vcx);
    click(vcx, "monitor.confirm.proceed");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_process_action_count_for_test()),
        1
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let ended = loop {
        if let Some(status) = child.try_wait().expect("child status") {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        vcx.run_until_parked();
    };
    if ended.is_none() {
        let _ = child.kill();
    }
    assert!(
        ended.is_some(),
        "the confirmed action ended the test's child"
    );

    // Shellune itself: even the gentlest action asks, with the extra warning.
    let own_row: &'static str = Box::leak(format!("monitor.process.{own_pid}").into_boxed_str());
    click(vcx, own_row);
    redraw(vcx);
    let gentle = if cfg!(windows) {
        "monitor.process.end"
    } else {
        scroll_wholly_into_view(vcx, "monitor.processes.list", "monitor.process.actions");
        click(vcx, "monitor.process.actions");
        redraw(vcx);
        "monitor.process.sig.cont"
    };
    scroll_wholly_into_view(vcx, "monitor.processes.list", gentle);
    click(vcx, gentle);
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)));
    assert!(vcx.debug_bounds("monitor.confirm.sensitive").is_some());
    click(vcx, "monitor.confirm.cancel");
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_process_action_count_for_test()),
        1,
        "cancelling the warning sends nothing"
    );
}

/// This machine's containers: no sudo choice, a clear state when no engine is found, and
/// polling stopped; logs and shell open a new local terminal (R2).
#[gpui::test]
async fn local_containers_have_no_sudo_and_explain_a_missing_engine(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    let id = local_tab(vcx, &view);
    open_monitor_from_tools(vcx);
    click(vcx, "monitor.tab.containers");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.containers.engine.auto").is_some());
    assert!(vcx.debug_bounds("monitor.containers.priv.group").is_none());
    assert!(vcx.debug_bounds("monitor.containers.priv.sudo").is_none());

    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id).apply_failure(
                crate::app::monitor::MonitorFailure::EngineNotFound(
                    shellune_core::monitor::ContainerEnginePreference::Auto,
                ),
                1_000,
            );
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.error.stopped").is_some());
    assert!(vcx.debug_bounds("monitor.retry").is_some());
    assert!(vcx.debug_bounds("monitor.containers.switch_sudo").is_none());
    let stopped = vcx.update(|_window, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        st.polling_stopped
    });
    assert!(stopped, "a missing engine stops polling");
    let before = vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test());
    vcx.executor()
        .advance_clock(std::time::Duration::from_secs(65));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test()),
        before,
        "no probe runs after the engine was found missing"
    );

    // With an overview in place, Logs goes to a new local terminal tab, never typed into
    // the current one; where no engine is installed the reason is shown instead.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.retry();
            st.apply_containers(shellune_core::monitor::ContainerOverview {
                engine: shellune_core::monitor::ContainerEngine::Docker,
                privilege: shellune_core::monitor::ContainerPrivilege::CurrentUser,
                containers: vec![shellune_core::monitor::ContainerInfo {
                    id: "abc123def456".to_owned(),
                    name: "api".to_owned(),
                    image: "api:1".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 2 hours".to_owned(),
                    ports: String::new(),
                    created: "2 hours ago".to_owned(),
                }],
                images: Vec::new(),
                networks: Vec::new(),
                volumes: Vec::new(),
            });
            cx.notify();
        });
    });
    redraw(vcx);
    click(vcx, "monitor.ctr.logs");
    redraw(vcx);
    let (launches, notice) = vcx.update(|_window, app| {
        let v = view.read(app);
        (
            v.monitor_local_launches_for_test(),
            v.monitor_state_for_test(id)
                .and_then(|st| st.container_notice.clone()),
        )
    });
    match launches.as_slice() {
        [shell] => {
            assert!(shell.args().iter().any(|arg| arg == "logs"), "{shell:?}");
            assert!(shell.args().iter().any(|arg| arg == "abc123def456"));
        }
        [] => assert!(
            matches!(notice, Some((Tone::Danger, _))),
            "without an engine the reason is shown: {notice:?}"
        ),
        more => panic!("one click opened {} terminals", more.len()),
    }
}

/// Polling stops when the window goes to the background, when the panel closes and when
/// monitoring is switched off; it comes back with the window (R2).
#[gpui::test]
async fn local_polling_follows_the_window_panel_and_switch(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    let id = local_tab(vcx, &view);
    let probes = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test())
    };
    let timer = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test())
    };
    open_monitor_from_tools(vcx);
    assert!(probes(vcx) >= 1, "opening samples at once");
    assert_eq!(timer(vcx), Some(id));

    // Background: no timer, no probe.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_window_activation_for_test(false, cx));
    });
    redraw(vcx);
    assert_eq!(timer(vcx), None);
    let before = probes(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_dispatch_probe_for_test(id, cx));
    });
    redraw(vcx);
    assert_eq!(probes(vcx), before, "nothing is sampled in the background");

    // Front again: an immediate sample and the timer.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_window_activation_for_test(true, cx));
    });
    redraw(vcx);
    assert_eq!(probes(vcx), before + 1);
    assert_eq!(timer(vcx), Some(id));

    // Master switch off: the panel closes and nothing more is sampled.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.set_monitor_enabled_for_test(false, cx));
    });
    redraw(vcx);
    assert!(!monitor_open(vcx, &view));
    assert_eq!(timer(vcx), None);
    let before = probes(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_dispatch_probe_for_test(id, cx));
    });
    assert_eq!(probes(vcx), before);
    assert!(!vcx.update(|_window, app| view.read(app).session_more_tools_has_monitor_for_test(id)));
}

/// The header says what is watched, its state and when it last updated; a stopped
/// monitor marks its data stale and explains once; long lists say they are capped; the
/// selection survives a refresh (R3).
#[gpui::test]
async fn the_panel_reports_state_caps_lists_and_keeps_the_selection(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::Chinese, Zoom::Regular);
    let id = local_tab(vcx, &view);
    open_monitor_from_tools(vcx);
    assert!(
        vcx.debug_bounds("monitor.placeholder").is_some(),
        "first load shows placeholders"
    );

    let now = shellune_core::monitor::now_unix_ms();
    let many: Vec<ProcessEntry> = (1..=250)
        .map(|pid| process(pid, "worker", (pid != 7).then_some(pid as f32 / 10.0)))
        .collect();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.apply_resource_snapshot(snapshot(now));
            st.apply_processes(many.clone());
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.header.status").is_some());
    assert!(vcx.debug_bounds("monitor.header.updated").is_some());
    assert!(vcx.debug_bounds("monitor.host").is_some());
    // The macOS system volume is not the one shown first.
    assert_eq!(
        vcx.update(|_window, app| view
            .read(app)
            .monitor_state_for_test(id)
            .and_then(|st| st.selected_disk_mount.clone())),
        Some("/".to_owned())
    );

    click(vcx, "monitor.tab.processes");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.processes.header").is_some());
    assert!(vcx.debug_bounds("monitor.processes.cap").is_some());
    // Unreadable CPU sorts last both ways.
    for _ in 0..2 {
        let last = vcx.update(|_window, app| {
            let st = view.read(app).monitor_state_for_test(id).expect("state");
            st.filtered_processes().last().map(|p| p.pid)
        });
        assert_eq!(last, Some(7));
        click(vcx, "monitor.processes.sort.cpu");
    }

    // A refresh keeps the selected PID and its open menu.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.selected_pid = Some(42);
            st.open_dropdown = Some(MonitorDropdown::ProcessActions);
            st.apply_processes(many.clone());
            cx.notify();
        });
    });
    let kept = vcx.update(|_window, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        (st.selected_pid, st.open_dropdown)
    });
    assert_eq!(kept, (Some(42), Some(MonitorDropdown::ProcessActions)));
    // Sorted by CPU, PID 42 sits past the 200-row cap, yet its row and details stay drawn.
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.processes.cap").is_some());
    assert!(vcx.debug_bounds("monitor.process.42").is_some());
    assert!(vcx.debug_bounds("monitor.process.details").is_some());

    // One transient failure says it is retrying; three stop polling and mark data stale.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id).apply_failure(
                crate::app::monitor::MonitorFailure::Transient("timed out".to_owned()),
                now,
            );
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.error.transient").is_some());
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            for _ in 0..2 {
                st.apply_failure(
                    crate::app::monitor::MonitorFailure::Transient("timed out".to_owned()),
                    now,
                );
            }
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.error.stopped").is_some());
    assert!(vcx.debug_bounds("monitor.stale").is_some());
}

/// The monitor fits the smallest and the regular window in both languages at every text
/// size, with every sub-tab drawn (R3, R6).
#[gpui::test]
async fn the_monitor_fits_every_window_language_and_text_size(cx: &mut TestAppContext) {
    for window in [narrow_window(), size(px(1120.0), px(720.0))] {
        for locale in [Locale::English, Locale::Chinese] {
            for zoom in Zoom::ALL {
                let (view, vcx) = monitor_window(cx, window, locale, zoom);
                let id = local_tab(vcx, &view);
                vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
                vcx.run_until_parked();
                vcx.update(|_window, app| {
                    view.update(app, |v, cx| {
                        let st = v.monitor_state_mut_for_test(id);
                        st.apply_resource_snapshot(snapshot(1_000));
                        st.apply_processes(vec![
                            process(4242, "a-process-with-a-rather-long-name", Some(99.0)),
                            process(1, "launchd", None),
                        ]);
                        st.selected_pid = Some(4242);
                        cx.notify();
                    });
                });
                redraw(vcx);
                let what = format!("{window:?} {locale:?} {zoom:?}");
                let viewport = vcx.update(|window, _app| window.viewport_size());
                for tab in ["monitor.tab.resources", "monitor.tab.processes"] {
                    click(vcx, tab);
                    redraw(vcx);
                    let panel = bounds_of(vcx, "monitor.side_panel");
                    assert_fits_inside(panel, viewport, &format!("{what} {tab} panel"));
                    for part in ["monitor.header", "monitor.tabs", "monitor.side.close"] {
                        let bounds = bounds_of(vcx, part);
                        assert!(
                            bounds.left() >= panel.left() - px(0.5)
                                && bounds.right() <= panel.right() + px(0.5),
                            "{what} {tab}: {part} {bounds:?} leaves the panel {panel:?}"
                        );
                    }
                }
                let header = bounds_of(vcx, "monitor.processes.header");
                let panel = bounds_of(vcx, "monitor.side_panel");
                assert!(
                    header.right() <= panel.right() + px(0.5),
                    "{what}: the process table header fits the panel"
                );
            }
        }
    }
}

/// The new shortcut is rebindable and ships unbound (R1, R6).
#[test]
fn the_monitor_shortcut_is_in_the_catalogue_unbound() {
    let spec = crate::app::keymap::ACTIONS
        .iter()
        .find(|spec| spec.id == "monitor.toggle_panel")
        .expect("monitor.toggle_panel is in the catalogue");
    assert!(spec.defaults.is_empty());
    assert!(!spec.name_en.is_empty() && !spec.name_zh.is_empty());
}

/// The process action list a platform offers: Windows only End process (R2).
#[test]
fn local_process_actions_follow_the_platform() {
    let actions = shellune_core::monitor::ProcessPlatform::current().process_actions();
    if cfg!(windows) {
        assert_eq!(actions, &[ProcessAction::Terminate]);
    } else {
        assert!(!actions.contains(&ProcessAction::Terminate));
        assert_eq!(actions.len(), 5);
    }
}
