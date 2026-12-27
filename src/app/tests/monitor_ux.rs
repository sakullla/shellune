//! Monitor as its own terminal tool panel, this machine's monitor behind local tabs, and
//! the panel's readability (R1, R2, R3, R6, R7).

use super::*;
use crate::app::monitor::{MonitorDropdown, MonitorTab, ProcessSortKey};
use shellune_core::monitor::{
    DiskMountUsage, HostSystemInfo, MemoryUsage, NetInterfaceRate, ProcessAction, ProcessEntry,
    ResourceSnapshot,
};

/// A window at `window`'s size drawing `locale`, with one saved host on the hosts page.
fn monitor_window(
    cx: &mut TestAppContext,
    window: Size<Pixels>,
    locale: Locale,
) -> (Entity<ShelluneView>, &mut VisualTestContext) {
    let dir = TempDir::new("monitor-ux");
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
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

fn assert_fits_inside_bounds(part: gpui::Bounds<Pixels>, whole: gpui::Bounds<Pixels>, what: &str) {
    assert!(
        part.size.width > px(0.0)
            && part.left() >= whole.left() - px(0.5)
            && part.right() <= whole.right() + px(0.5)
            && part.top() >= whole.top() - px(0.5)
            && part.bottom() <= whole.bottom() + px(0.5),
        "{what}: {part:?} leaves {whole:?}"
    );
}

fn toggle_monitor_from_bar(vcx: &mut VisualTestContext) {
    click(vcx, "session.monitor");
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

/// Opens the details of one resource section.
fn open_section(vcx: &mut VisualTestContext, section: &str) {
    let head: &'static str = format!("monitor.section.{section}").leak();
    scroll_wholly_into_view(vcx, "monitor.resources", head);
    click(vcx, head);
    redraw(vcx);
}

/// Monitor is a Tools entry for SSH and local terminal tabs and absent for serial; it
/// opens with its own header (R1).
#[gpui::test]
async fn monitor_is_a_tools_entry_for_ssh_and_local_tabs_only(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);

    // First verify: with AI and Notes both off, the bar omits `session.sidebar` while Monitor stays available.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_ai_enabled(false, cx);
            v.set_notes_enabled(false, cx);
        });
    });
    let ssh = live_remote(vcx, &view);
    redraw(vcx);
    assert!(vcx.debug_bounds("session.sidebar").is_none());
    assert!(vcx.update(|_window, app| view.read(app).session_bar_has_monitor_for_test(ssh, app)));
    toggle_monitor_from_bar(vcx);
    assert!(monitor_open(vcx, &view));
    toggle_monitor_from_bar(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_ai_enabled(true, cx);
            v.set_notes_enabled(true, cx);
        });
    });
    redraw(vcx);

    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();

    // SSH tab: the bar's toggle opens it with the host as its target; repeating closes it.
    assert!(vcx.update(|_window, app| view.read(app).session_bar_has_monitor_for_test(ssh, app)));
    toggle_monitor_from_bar(vcx);
    assert!(monitor_open(vcx, &view));
    assert!(vcx.debug_bounds("monitor.header").is_some());
    assert!(vcx.debug_bounds("monitor.header.target").is_some());
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_source_kind_for_test(ssh)),
        Some(crate::app::monitor::MonitorSourceKind::Ssh)
    );
    toggle_monitor_from_bar(vcx);
    assert!(
        !monitor_open(vcx, &view),
        "the bar's button toggles the panel"
    );

    // Local tab: the same entry monitors this machine.
    let local = local_tab(vcx, &view);
    assert!(
        vcx.update(|_window, app| { view.read(app).session_bar_has_monitor_for_test(local, app) })
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_source_kind_for_test(local)),
        Some(crate::app::monitor::MonitorSourceKind::Local)
    );
    toggle_monitor_from_bar(vcx);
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
    assert!(
        !vcx.update(|_window, app| {
            view.read(app).session_bar_has_monitor_for_test(serial, app)
        })
    );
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    let ai_open = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test())
    };
    let notes_open = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_side_panel_open_for_test())
    };

    // R3: AI with a draft, then Monitor by its shortcut action: Monitor and AI coexist
    // concurrently in the right dock while preserving AI's draft and Monitor's state.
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
    assert!(
        ai_open(vcx),
        "R3: opening Monitor keeps AI open concurrently in the right dock"
    );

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

    // Closing AI via the sidebar toggle keeps Monitor open; reopening restores AI's draft.
    click(vcx, "session.sidebar.ai");
    redraw(vcx);
    assert!(!ai_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar.ai");
    redraw(vcx);
    assert!(ai_open(vcx));
    assert!(monitor_open(vcx, &view));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("check disk usage")
    );

    // Toggling Monitor closed and reopening keeps its sub-tab, filter, sort and trend history.
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!monitor_open(vcx, &view));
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

    // Notes shares the AI/Notes slot while coexisting with Monitor, and sidebar remembers Notes.
    click(vcx, "session.sidebar.notes");
    redraw(vcx);
    assert!(notes_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar.notes");
    redraw(vcx);
    assert!(!notes_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar.notes");
    redraw(vcx);
    assert!(
        notes_open(vcx),
        "the sidebar reopens the page last used: Notes"
    );
    assert!(monitor_open(vcx, &view));
}

/// On a local tab: KILL (or End process) asks first, naming the PID and the name; Cancel
/// sends nothing; Confirm ends only the test's own child. Shellune itself gets an extra
/// warning even for a gentle action (R2).
#[gpui::test]
async fn local_process_actions_confirm_name_the_target_and_warn_on_shellune(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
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
    // The child can be gone before its result reaches the window. The result adds a line
    // above the list, so a row clicked while it arrives has moved from where it was found.
    while vcx.update(|_window, app| {
        view.read(app)
            .monitor_state_for_test(id)
            .expect("state")
            .process_action_busy
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "the action never reported its result"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        vcx.run_until_parked();
    }
    redraw(vcx);

    // Shellune itself: even the gentlest action asks, with the extra warning.
    let own_row: &'static str = Box::leak(format!("monitor.process.{own_pid}").into_boxed_str());
    click(vcx, own_row);
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view
            .read(app)
            .monitor_state_for_test(id)
            .and_then(|st| st.selected_pid)),
        Some(own_pid),
        "the next action is aimed at Shellune itself"
    );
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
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
    assert!(vcx.debug_bounds("monitor.ctr.logs").is_none());
    click(vcx, "monitor.ctr.quick.logs.abc123def456");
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    let probes = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test())
    };
    let timer = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test())
    };
    toggle_monitor_from_bar(vcx);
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
    assert!(!vcx.update(|_window, app| view.read(app).session_bar_has_monitor_for_test(id, app)));
}

/// The header says what is watched, its state and when it last updated; a stopped
/// monitor marks its data stale and explains once; long lists say they are capped; the
/// selection survives a refresh (R3).
#[gpui::test]
async fn the_panel_reports_state_caps_lists_and_keeps_the_selection(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::Chinese);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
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

/// The docked and full-screen monitor keeps charts and commands visible in both languages.
#[gpui::test]
async fn the_monitor_fits_the_desktop_in_both_languages(cx: &mut TestAppContext) {
    let window = design_window();
    for locale in [Locale::English, Locale::Chinese] {
        {
            let (view, vcx) = monitor_window(cx, window, locale);
            let id = live_remote(vcx, &view);
            show_remote_terminal(vcx, &view, id);
            vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
            vcx.run_until_parked();
            vcx.update(|_window, app| {
                view.update(app, |v, cx| {
                    let st = v.monitor_state_mut_for_test(id);
                    st.apply_resource_snapshot(snapshot(1_000));
                    st.apply_resource_snapshot(snapshot(4_000));
                    st.apply_processes(vec![
                        process(4242, "a-process-with-a-rather-long-name", Some(99.0)),
                        process(4, "worker", Some(1.0)),
                        process(1, "launchd", None),
                    ]);
                    st.selected_pid = Some(4242);
                    cx.notify();
                });
            });
            redraw(vcx);
            let what = format!("{window:?} {locale:?}");
            let viewport = vcx.update(|window, _app| window.viewport_size());
            for tab in ["monitor.tab.resources", "monitor.tab.processes"] {
                click(vcx, tab);
                redraw(vcx);
                let panel = bounds_of(vcx, "monitor.side_panel");
                assert_fits_inside(panel, viewport, &format!("{what} {tab} panel"));
                let tabs = bounds_of(vcx, "monitor.tabs");
                let status = bounds_of(vcx, "monitor.header.status");
                let age = bounds_of(vcx, "monitor.header.updated");
                for label in [status, age] {
                    assert!(
                        label.bottom() <= tabs.top() + px(0.5)
                            || label.top() >= tabs.bottom() - px(0.5),
                        "{what} {tab}: {label:?} crosses the tab strip {tabs:?}",
                    );
                }
                for part in ["monitor.header", "monitor.tabs", "monitor.side.close"] {
                    let bounds = bounds_of(vcx, part);
                    assert!(
                        bounds.left() >= panel.left() - px(0.5)
                            && bounds.right() <= panel.right() + px(0.5),
                        "{what} {tab}: {part} {bounds:?} leaves the panel {panel:?}"
                    );
                }
                if tab == "monitor.tab.resources" {
                    // All four values and the host stand in the docked panel unscrolled.
                    let page = bounds_of(vcx, "monitor.resources");
                    for section in ["cpu", "memory", "disk", "network"] {
                        let value = bounds_of(vcx, &format!("monitor.section.{section}.value"));
                        assert_fits_inside_bounds(value, page, &format!("{what}: {section}"));
                        assert!(
                            vcx.debug_bounds(format!("monitor.chart.{section}").leak())
                                .is_none(),
                            "{what}: {section} is folded"
                        );
                    }
                    assert_fits_inside_bounds(bounds_of(vcx, "monitor.host"), page, &what);
                    open_section(vcx, "cpu");
                    open_section(vcx, "network");
                    let y_top = bounds_of(vcx, "monitor.chart.cpu.yaxis.top");
                    let y_bot = bounds_of(vcx, "monitor.chart.cpu.yaxis.bottom");
                    assert!(
                        y_top.bottom() <= y_bot.top() + px(0.5),
                        "{what}: CPU chart Y-axis ticks must not overlap ({y_top:?} vs {y_bot:?})"
                    );
                    let net_y = bounds_of(vcx, "monitor.chart.network.yaxis");
                    assert!(
                        net_y.left() >= panel.left() - px(0.5)
                            && net_y.right() <= panel.right() + px(0.5),
                        "{what}: Network chart Y-axis stays inside panel ({net_y:?} in {panel:?})"
                    );
                }
            }
            let header = bounds_of(vcx, "monitor.processes.header");
            let panel = bounds_of(vcx, "monitor.side_panel");
            assert!(
                header.right() <= panel.right() + px(0.5),
                "{what}: the process table header fits the panel"
            );

            // Full-screen monitor uses two columns and exposes process command lines.
            click(vcx, "monitor.tab.resources");
            click(vcx, "monitor.side.expand");
            redraw(vcx);
            let sheet = bounds_of(vcx, "monitor.fullscreen.sheet");
            assert_fits_inside(sheet, viewport, &what);
            let cpu = bounds_of(vcx, "monitor.card.cpu");
            let memory = bounds_of(vcx, "monitor.card.memory");
            let disk = bounds_of(vcx, "monitor.card.disk");
            let network = bounds_of(vcx, "monitor.card.network");
            let host = bounds_of(vcx, "monitor.host");
            assert_eq!(cpu.top(), memory.top(), "{what}");
            assert!(cpu.right() < memory.left(), "{what}");
            assert_eq!(disk.top(), network.top(), "{what}");
            assert!(memory.bottom() <= disk.top(), "{what}");
            assert!(
                network.bottom() <= host.top(),
                "{what}: the host comes last"
            );
            for (part, bounds) in [
                ("cpu", cpu),
                ("memory", memory),
                ("disk", disk),
                ("network", network),
                ("host", host),
                ("header", bounds_of(vcx, "monitor.header")),
                ("dock", bounds_of(vcx, "monitor.fullscreen.dock")),
                ("tabs", bounds_of(vcx, "monitor.tabs")),
                ("refresh", bounds_of(vcx, "monitor.refresh")),
            ] {
                assert!(
                    bounds.left() >= sheet.left() - px(0.5)
                        && bounds.right() <= sheet.right() + px(0.5),
                    "{what}: {part} {bounds:?} leaves {sheet:?}"
                );
            }
            click(vcx, "monitor.tab.processes");
            redraw(vcx);
            let row = bounds_of(vcx, "monitor.process.4");
            assert!(row.right() <= sheet.right() + px(0.5), "{what}");
            assert!(
                vcx.debug_bounds("monitor.process.4.command").is_some(),
                "{what}"
            );
        }
        close_test_windows(cx);
    }
}

/// The monitor toggle shortcut ships with a conflict-free terminal-safe default (R5).
#[test]
fn the_monitor_shortcut_is_in_the_catalogue_with_default() {
    let spec = crate::app::keymap::ACTIONS
        .iter()
        .find(|spec| spec.id == "monitor.toggle_panel")
        .expect("monitor.toggle_panel is in the catalogue");
    assert!(!spec.defaults.is_empty());
    for platform in [Platform::Windows, Platform::Linux, Platform::MacOs] {
        let keymap = crate::app::keymap::Keymap::defaults(platform);
        assert!(keymap.keystroke("monitor.toggle_panel").is_some());
        assert_eq!(keymap.first_conflict(), None);
    }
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

fn fullscreen(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).monitor_fullscreen_for_test())
}

fn probes(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> usize {
    vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test())
}

/// Whether the terminal of session `id` has the keyboard.
fn terminal_has_keys(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) -> bool {
    vcx.update(|window, app| {
        view.read(app)
            .pane_for_test(id)
            .is_some_and(|pane| pane.read(app).focus_handle().is_focused(window))
    })
}

fn escape(vcx: &mut VisualTestContext) {
    press_key(vcx, "escape");
    redraw(vcx);
}

/// Fills the monitor of `id` with two samples and `count` processes.
fn seed_monitor(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    count: u32,
) {
    let now = shellune_core::monitor::now_unix_ms();
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.apply_resource_snapshot(snapshot(now - 3_000));
            st.apply_resource_snapshot(snapshot(now));
            st.apply_processes(
                (1..=count)
                    .map(|pid| process(pid, "worker", Some(pid as f32 / 10.0)))
                    .collect(),
            );
            cx.notify();
        });
    });
    redraw(vcx);
}

/// Expanding and docking keep the sub-page, filter, sort, selection, scroll, pause and
/// trend, on an SSH host and on this machine (R8).
#[gpui::test]
async fn expanding_and_docking_keep_the_monitor_as_it_was(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let ssh = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, ssh);
    let local = local_tab(vcx, &view);
    for id in [ssh, local] {
        show_remote_terminal(vcx, &view, id);
        redraw(vcx);
        if !monitor_open(vcx, &view) {
            toggle_monitor_from_bar(vcx);
        }
        seed_monitor(vcx, &view, id, 120);
        open_section(vcx, "memory");
        assert!(vcx.debug_bounds("monitor.chart.memory").is_some());
        click(vcx, "monitor.tab.processes");
        vcx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.monitor_set_filter_texts_for_test("work", "api", cx);
                let st = v.monitor_state_mut_for_test(id);
                st.toggle_process_sort(ProcessSortKey::Mem);
                st.selected_pid = Some(3);
                st.paused = true;
                st.processes_scroll
                    .handle(false)
                    .set_offset(point(px(0.0), px(-200.0)));
                cx.notify();
            });
        });
        redraw(vcx);
        let state = |vcx: &mut VisualTestContext| {
            vcx.update(|_window, app| {
                let v = view.read(app);
                let st = v.monitor_state_for_test(id).expect("state");
                (
                    st.active_tab,
                    v.monitor_filter_texts_for_test(app),
                    (st.process_sort_key, st.process_sort_desc),
                    st.selected_pid,
                    st.paused,
                    st.sampler.history().len(),
                )
            })
        };
        let scroll = |vcx: &mut VisualTestContext, full: bool| {
            vcx.update(|_window, app| {
                view.read(app)
                    .monitor_state_for_test(id)
                    .expect("state")
                    .processes_scroll
                    .handle(full)
                    .offset()
                    .y
            })
        };
        let before = state(vcx);
        assert_eq!(scroll(vcx, false), px(-200.0));

        click(vcx, "monitor.side.expand");
        redraw(vcx);
        assert!(fullscreen(vcx, &view));
        assert_eq!(destination_of(&view, vcx), Destination::Monitor);
        assert!(!monitor_open(vcx, &view), "one surface at a time");
        assert!(vcx.debug_bounds("monitor.fullscreen.sheet").is_some());
        assert_eq!(state(vcx), before, "expanding keeps everything");
        assert_eq!(scroll(vcx, true), px(-200.0), "and the place in the list");

        click(vcx, "monitor.fullscreen.dock");
        redraw(vcx);
        assert!(!fullscreen(vcx, &view));
        assert!(monitor_open(vcx, &view));
        assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
        assert_eq!(state(vcx), before, "docking keeps everything");
        assert_eq!(scroll(vcx, false), px(-200.0));
    }

    // Full screen opens every section; what the user folds or opened stays so on both.
    click(vcx, "monitor.tab.resources");
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    for section in ["cpu", "memory", "disk", "network"] {
        let chart = format!("monitor.chart.{section}").leak();
        assert!(vcx.debug_bounds(chart).is_some(), "{section}");
    }
    open_section(vcx, "cpu");
    click(vcx, "monitor.fullscreen.dock");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.chart.memory").is_some());
    assert!(vcx.debug_bounds("monitor.chart.cpu").is_none());
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.chart.cpu").is_none());
    assert!(vcx.debug_bounds("monitor.chart.disk").is_some());
    click(vcx, "monitor.fullscreen.dock");
    click(vcx, "monitor.tab.processes");
    redraw(vcx);

    // Unpause local and verify moving never samples again, preserves in-flight probes,
    // keeps timer across moves, and stops on background / page switch / disable.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(local).paused = false;
            cx.notify();
        });
    });
    redraw(vcx);
    let timer = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test())
    };
    let second = std::time::Duration::from_secs(1);
    let start = probes(vcx, &view);
    let (generation, cancel) = vcx.update(|_window, app| {
        view.update(app, |v, _cx| {
            v.monitor_state_mut_for_test(local).begin_probe()
        })
    });
    let in_flight = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| {
            let st = view.read(app).monitor_state_for_test(local).expect("state");
            st.in_flight && st.generation == generation
        }) && !cancel.is_cancelled()
    };

    for _ in 0..2 {
        click(vcx, "monitor.side.expand");
        redraw(vcx);
        assert!(fullscreen(vcx, &view));
        click(vcx, "monitor.fullscreen.dock");
        redraw(vcx);
        assert!(monitor_open(vcx, &view));
    }
    click(vcx, "monitor.side.expand");
    show_remote_terminal(vcx, &view, local);
    redraw(vcx);
    assert!(monitor_open(vcx, &view));
    assert_eq!(probes(vcx, &view), start, "no move sampled");
    assert!(in_flight(vcx), "and none cancelled the probe in flight");

    vcx.update(|_window, app| {
        view.update(app, |v, _cx| {
            v.monitor_state_mut_for_test(local).in_flight = false;
        })
    });
    vcx.executor().advance_clock(second * 2);
    vcx.run_until_parked();
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert_eq!(probes(vcx, &view), start);
    vcx.executor()
        .advance_clock(second + std::time::Duration::from_millis(50));
    vcx.run_until_parked();
    assert_eq!(probes(vcx, &view), start + 1, "one sample per interval");

    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_window_activation_for_test(false, cx));
    });
    redraw(vcx);
    assert_eq!(timer(vcx), None);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.monitor_window_activation_for_test(true, cx));
    });
    redraw(vcx);
    assert_eq!(timer(vcx), Some(local));

    click(vcx, "nav.hosts");
    redraw(vcx);
    assert_eq!(timer(vcx), None);
    let stopped = probes(vcx, &view);
    vcx.executor().advance_clock(second * 30);
    vcx.run_until_parked();
    assert_eq!(probes(vcx, &view), stopped);

    show_remote_terminal(vcx, &view, local);
    redraw(vcx);
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.set_monitor_enabled_for_test(false, cx));
    });
    redraw(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(!fullscreen(vcx, &view) && !monitor_open(vcx, &view));
    assert_eq!(timer(vcx), None);
}

/// Escape in full-screen Monitor, AI, and Notes steps through overlays/composition/selection/draft
/// guards before returning focus to the terminal (R8).
#[gpui::test]
async fn escape_closes_fullscreen_monitor_ai_and_notes_layers_before_returning(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    // 1) Monitor layered Escape returns focus to the terminal with Monitor docked.
    {
        let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
        vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
        let id = live_remote(vcx, &view);
        show_remote_terminal(vcx, &view, id);
        vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
        vcx.run_until_parked();
        redraw(vcx);
        seed_monitor(vcx, &view, id, 5);
        click(vcx, "monitor.side.expand");
        redraw(vcx);
        assert!(fullscreen(vcx, &view));
        click(vcx, "monitor.interval");
        redraw(vcx);
        vcx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.monitor_state_mut_for_test(id).pending_confirm =
                    Some(crate::app::monitor::MonitorConfirm::Process {
                        pid: 3,
                        name: "worker".to_owned(),
                        command: "worker".to_owned(),
                        action: ProcessAction::Terminate,
                        sensitive: false,
                    });
                cx.notify();
            });
        });
        redraw(vcx);
        let dropdown = |vcx: &mut VisualTestContext| {
            vcx.update(|_window, app| {
                view.read(app)
                    .monitor_state_for_test(id)
                    .and_then(|st| st.open_dropdown)
            })
        };
        escape(vcx);
        assert!(!vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id)));
        assert_eq!(dropdown(vcx), Some(MonitorDropdown::Interval));
        assert!(fullscreen(vcx, &view));
        escape(vcx);
        assert_eq!(dropdown(vcx), None);
        assert!(fullscreen(vcx, &view));
        escape(vcx);
        assert!(!fullscreen(vcx, &view));
        assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
        assert!(monitor_open(vcx, &view));
        assert!(terminal_has_keys(vcx, &view, id));
    }
    close_test_windows(cx);

    // 2) Full-screen AI (composition & selection guard + draft preservation) and Notes (unsaved draft guard).
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));

    click(vcx, "nav.ai");
    redraw(vcx);
    escape(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::Ai);

    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.set_ai_prompt_for_test("why is it slow", cx));
    });
    click(vcx, "ai.side.expand");
    redraw(vcx);
    let prompt = vcx
        .update(|_window, app| view.read(app).ai_prompt_area_for_test())
        .expect("the composer");
    vcx.update(|window, app| {
        window.focus(prompt.read(app).focus_handle());
        prompt.update(app, |area, cx| {
            area.replace_and_mark_text_in_range(None, "nihao", None, window, cx);
        });
    });
    escape(vcx);
    assert_eq!(
        destination_of(&view, vcx),
        Destination::Ai,
        "a composition is not abandoned"
    );
    vcx.update(|window, app| {
        prompt.update(app, |area, cx| {
            area.unmark_text(window, cx);
        });
    });
    press_key(
        vcx,
        &format!("{}-a", Platform::current().keystroke_modifier()),
    );
    escape(vcx);
    assert_eq!(
        destination_of(&view, vcx),
        Destination::Ai,
        "the field drops its selection first"
    );
    escape(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert!(terminal_has_keys(vcx, &view, id));
    assert_eq!(
        vcx.update(|_window, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("why is it slow")
    );

    // Notes unsaved draft guard on Escape.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let note = v
                .notes_create_for_test(
                    "Runbook",
                    Vec::new(),
                    shellune_core::NoteScope::Global,
                    "Check `uptime`.",
                    cx,
                )
                .expect("note created");
            v.toggle_notes_side_panel(cx);
            v.notes_select_for_test(note, cx);
        });
    });
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "notes.detail.edit");
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.notes_set_editor_body_for_test("Changed and not saved", cx);
        });
    });
    click(vcx, "notes.side.expand");
    redraw(vcx);
    let editor = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| view.read(app).notes_editor_body_for_test(app))
    };
    for _ in 0..2 {
        escape(vcx);
        assert_eq!(destination_of(&view, vcx), Destination::Notes);
        assert_eq!(editor(vcx).as_deref(), Some("Changed and not saved"));
    }
    escape(vcx);
    press_key(vcx, "tab");
    press_key(vcx, "enter");
    let keystroke = gpui::Keystroke::parse("enter").expect("a key");
    vcx.simulate_event(gpui::KeyUpEvent { keystroke });
    vcx.run_until_parked();
    redraw(vcx);
    assert_eq!(editor(vcx), None);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(vcx.update(|_window, app| view.read(app).notes_side_panel_drawn_for_test()));
    assert!(terminal_has_keys(vcx, &view, id));
}

/// A reply being written goes on when Escape leaves the full-screen AI (R8).
#[gpui::test]
async fn escape_from_the_full_screen_ai_keeps_the_reply_coming(cx: &mut TestAppContext) {
    let dir = TempDir::new("esc-ai-stream");
    let server = shellune_ai::testing::MockAiServer::start();
    seed(
        &dir.store(),
        vec![stored_host("web", "10.0.0.5", 22, "deploy", None)],
    );
    seed_plain_ai_providers(&dir, &["Local"], &server.base_url("/v1"));
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, vcx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    vcx.simulate_resize(design_window());
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    click(vcx, "ai.side.expand");
    redraw(vcx);

    let mut frames: Vec<shellune_ai::testing::SseFrame> =
        (0..10).map(|_| openai_chunk_frame("more. ")).collect();
    frames.push(shellune_ai::testing::SseFrame::immediate(
        "data: [DONE]\n\n",
    ));
    server.enqueue(shellune_ai::testing::MockResponse::SseStream {
        header_delay: std::time::Duration::ZERO,
        frames,
        tail_delay: std::time::Duration::ZERO,
    });
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.set_ai_prompt_for_test("what broke", cx));
    });
    vcx.run_until_parked();
    click(vcx, "ai.send");
    let conversation = vcx.update(|_window, app| view.read(app).ai_conversation_id_for_test());
    assert!(vcx.update(|_window, app| view.read(app).ai_is_streaming_for_test()));
    escape(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(
        vcx.update(|_window, app| view.read(app).ai_is_streaming_for_test()),
        "the reply is still being written"
    );
    assert_eq!(
        vcx.update(|_window, app| view.read(app).ai_conversation_id_for_test()),
        conversation,
        "beside the terminal is the same conversation"
    );
    wait_for_ai_stream(vcx, &view);
    let reply = vcx.update(|_window, app| {
        view.read(app)
            .ai_history_messages_for_test(&conversation)
            .last()
            .map(|message| message.content.clone())
    });
    assert_eq!(
        reply.map(|text| text.matches("more.").count()),
        Some(10),
        "the whole reply arrived"
    );
}

/// A lost session keeps its last data on both surfaces and offers to reconnect, and
/// closing a session behind the full-screen page leaves it cleanly (R7, R8).
#[gpui::test]
async fn a_lost_or_closed_session_handles_fullscreen_and_reconnect_cleanly(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let ssh = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, ssh);
    toggle_monitor_from_bar(vcx);
    seed_monitor(vcx, &view, ssh, 3);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| v.end_session_connection_lost_for_test(ssh, cx));
    });
    redraw(vcx);
    assert!(monitor_open(vcx, &view));
    for expand in [false, true] {
        if expand {
            click(vcx, "monitor.side.expand");
            redraw(vcx);
            assert!(fullscreen(vcx, &view), "a lost session can still be read");
        }
        for part in [
            "monitor.disconnected",
            "monitor.reconnect",
            "monitor.stale",
            "monitor.card.cpu",
            "monitor.card.network",
        ] {
            assert!(vcx.debug_bounds(part).is_some(), "{part}, full: {expand}");
        }
    }

    click(vcx, "monitor.reconnect");
    redraw(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(
        vcx.debug_bounds("remote.dialog").is_some(),
        "the attempt asks for what it needs"
    );
    assert!(vcx.update(|_window, app| {
        view.read(app)
            .monitor_state_for_test(ssh)
            .is_some_and(|st| st.latest_resource.is_some() && st.processes.len() == 3)
    }));
    press_key(vcx, "escape");

    // Closing the session behind the full-screen monitor leaves full-screen cleanly.
    let first = local_tab(vcx, &view);
    let second = local_tab(vcx, &view);
    if !monitor_open(vcx, &view) {
        toggle_monitor_from_bar(vcx);
    }
    for id in [second, first] {
        click(vcx, "monitor.side.expand");
        redraw(vcx);
        assert!(fullscreen(vcx, &view));
        vcx.update(|_window, app| view.update(app, |v, cx| v.close_session(id, cx)));
        vcx.run_until_parked();
        redraw(vcx);
        assert!(!fullscreen(vcx, &view));
        assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    }
    vcx.update(|_window, app| view.update(app, |v, cx| v.close_session(ssh, cx)));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_poll_timer_session_for_test()),
        None
    );
}

/// The full screen is reached and worked from the keyboard: the palette opens it, Tab
/// walks its controls, Enter presses them, and the user's own shortcut goes back (R8, R9).
#[gpui::test]
async fn the_full_screen_monitor_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    vcx.update(|_window, app| app.bind_keys(key_bindings(Platform::current())));
    let offered = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| {
            view.read(app)
                .palette_entries_for_test()
                .iter()
                .any(|entry| {
                    entry.command == crate::app::palette::Command::GoTo(Destination::Monitor)
                })
        })
    };
    let (link, _device, _peer) = scripted_serial();
    let serial = mount_scripted_serial(&view, vcx, "bench", "/dev/ttyFAKE0", false, link);
    show_remote_terminal(vcx, &view, serial);
    redraw(vcx);
    assert!(!offered(vcx), "a serial line has no monitor");
    let go = |vcx: &mut VisualTestContext| {
        vcx.update(|window, app| {
            view.update(app, |v, cx| {
                v.run_palette_for_test(
                    crate::app::palette::Command::GoTo(Destination::Monitor),
                    window,
                    cx,
                )
            })
        });
        vcx.run_until_parked();
        redraw(vcx);
    };
    go(vcx);
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);

    let id = local_tab(vcx, &view);
    assert!(offered(vcx));
    go(vcx);
    assert!(fullscreen(vcx, &view));
    seed_monitor(vcx, &view, id, 5);

    let enter = |vcx: &mut VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").expect("a key");
        vcx.simulate_event(gpui::KeyUpEvent { keystroke });
        vcx.run_until_parked();
        redraw(vcx);
    };
    let expanded = |vcx: &mut VisualTestContext| {
        vcx.update(|_window, app| {
            view.read(app)
                .monitor_state_for_test(id)
                .is_some_and(|st| st.host_expanded)
        })
    };
    // The host facts are the last stop, so Shift+Tab from the page reaches them.
    assert!(vcx.debug_bounds("monitor.host.details").is_none());
    press_key(vcx, "shift-tab");
    redraw(vcx);
    enter(vcx);
    assert!(expanded(vcx));
    assert!(vcx.debug_bounds("monitor.host.details").is_some());

    // Round to the first stop, which docks back.
    press_key(vcx, "tab");
    redraw(vcx);
    enter(vcx);
    assert!(!fullscreen(vcx, &view));
    assert!(monitor_open(vcx, &view));

    // The process list walks with the arrows.
    go(vcx);
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .select_tab(MonitorTab::Processes);
            cx.notify();
        });
    });
    redraw(vcx);
    press_key(vcx, "down");
    press_key(vcx, "down");
    assert_eq!(
        vcx.update(|_window, app| view
            .read(app)
            .monitor_state_for_test(id)
            .and_then(|st| st.selected_pid)),
        Some(4),
        "the second by CPU"
    );
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!fullscreen(vcx, &view));
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);

    if !monitor_open(vcx, &view) {
        toggle_monitor_from_bar(vcx);
    }
    the_monitor_keeps_the_keyboard_when_the_control_that_had_it_goes(vcx, &view, id);
}

/// Every way a focused control of the docked monitor leaves the screen hands the keyboard
/// to the monitor, and nothing typed next reaches the shell beside it. Ends closed.
fn the_monitor_keeps_the_keyboard_when_the_control_that_had_it_goes(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) {
    use crate::app::monitor::{MonitorFailure, SessionMonitorState};
    use shellune_core::monitor::{
        MonitorModuleStatus, NetworkPortEntry, ServiceManagerKind, ServiceState, SocketProtocol,
        SystemServiceEntry, SystemServiceOverview,
    };

    let pane = vcx.update(|_, app| view.read(app).pane_of(id).expect("a terminal").clone());
    let sent = sent_bytes(&pane, vcx);
    let change = |vcx: &mut VisualTestContext, edit: &dyn Fn(&mut SessionMonitorState)| {
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                edit(v.monitor_state_mut_for_test(id));
                cx.notify();
            })
        });
        redraw(vcx);
    };
    let kept = |vcx: &mut VisualTestContext, why: &str| {
        redraw(vcx);
        assert!(
            vcx.update(|window, app| {
                view.read(app)
                    .destination_focus(Destination::Monitor)
                    .is_focused(window)
            }),
            "{why}"
        );
        for key in ["x", "enter", "space"] {
            press_key(vcx, key);
        }
        assert_eq!(sent_bytes(&pane, vcx), sent, "{why}");
    };
    let rows = |pids: &[u32]| -> Vec<ProcessEntry> {
        pids.iter()
            .map(|&pid| process(pid, "worker", Some(pid as f32)))
            .collect()
    };

    // The process whose command has the keyboard is no longer the chosen one, or is gone.
    change(vcx, &|st| {
        st.select_tab(MonitorTab::Processes);
        st.apply_processes(rows(&[1, 2, 3]));
        st.selected_pid = Some(3);
    });
    click(vcx, "monitor.process.copy_pid");
    press_key(vcx, "down");
    kept(vcx, "another process was chosen");
    click(vcx, "monitor.process.copy_pid");
    change(vcx, &|st| st.apply_processes(rows(&[1, 3])));
    assert!(vcx.debug_bounds("monitor.process.details").is_none());
    kept(vcx, "the process ended");

    // A question answered, a menu picked from, a notice acted on.
    change(vcx, &|st| {
        let entry = process(3, "worker", Some(3.0));
        st.confirm_process(&entry, ProcessAction::Terminate, false);
    });
    click(vcx, "monitor.confirm.cancel");
    kept(vcx, "the question was answered");
    click(vcx, "monitor.interval");
    redraw(vcx);
    click(vcx, "monitor.interval.option.5");
    kept(vcx, "the interval was picked");
    change(vcx, &|st| {
        st.apply_failure(MonitorFailure::Transient("timed out".into()), 1_000);
    });
    click(vcx, "monitor.retry");
    kept(vcx, "the failure was retried");
    click(vcx, "monitor.pause");
    redraw(vcx);
    click(vcx, "monitor.paused.resume");
    kept(vcx, "sampling went on");

    // The other tables choose rows with the arrows and lose them the same way.
    let port = NetworkPortEntry {
        protocol: SocketProtocol::Tcp,
        local_address: "127.0.0.1".into(),
        local_port: 80,
        peer_address: None,
        peer_port: None,
        state: "LISTEN".into(),
        pid: Some(7),
        process_name: None,
    };
    change(vcx, &|st| {
        st.select_tab(MonitorTab::Ports);
        let mut next = port.clone();
        next.local_port = 81;
        // Two sockets that share an address and an owner are one row to step over.
        st.apply_ports(MonitorModuleStatus::Available(vec![
            port.clone(),
            port.clone(),
            next,
        ]));
        assert_eq!(st.port_list.len(), 2);
    });
    press_key(vcx, "down");
    press_key(vcx, "down");
    vcx.update(|_, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        assert_eq!(st.selected_port_row(), Some(1));
    });
    redraw(vcx);
    click(vcx, "monitor.port.details.copy");
    change(vcx, &|st| {
        st.apply_ports(MonitorModuleStatus::Available(Vec::new()));
    });
    kept(vcx, "the port closed");
    change(vcx, &|st| {
        st.select_tab(MonitorTab::Services);
        st.apply_services(MonitorModuleStatus::Available(SystemServiceOverview {
            manager: ServiceManagerKind::Systemd,
            services: ["a.service", "b.service"]
                .map(|name| SystemServiceEntry {
                    name: name.into(),
                    state: ServiceState::Active,
                    sub_state: String::new(),
                    load_state: None,
                    description: String::new(),
                    pid: None,
                })
                .into(),
        }));
    });
    press_key(vcx, "down");
    redraw(vcx);
    click(vcx, "monitor.service.stop.0");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    escape(vcx);
    press_key(vcx, "down");
    assert!(vcx.debug_bounds("monitor.service.stop.0").is_none());
    kept(vcx, "another service was chosen");

    // A hidden command is a stop that shows itself, and the only ones are drawn.
    let mut shown = false;
    for _ in 0..40 {
        press_key(vcx, "tab");
        redraw(vcx);
        shown |= vcx.debug_bounds("monitor.service.quick.0.shown").is_some();
    }
    assert!(shown, "Tab reaches and reveals a row's own commands");
    assert_eq!(sent_bytes(&pane, vcx), sent);

    // Closing the panel is what gives the terminal its keys back.
    click(vcx, "monitor.service.1");
    escape(vcx);
    assert!(!monitor_open(vcx, view));
    assert!(terminal_has_keys(vcx, view, id));
}

/// Where the containers need more rights, both ways on - Retry and sudo - are reached with
/// Tab, and Enter or Space presses sudo (R9).
#[gpui::test]
async fn the_sudo_offer_is_pressed_from_the_keyboard(cx: &mut TestAppContext) {
    use shellune_core::monitor::{ContainerEngine, ContainerPrivilege};

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    redraw(vcx);
    toggle_monitor_from_bar(vcx);
    click(vcx, "monitor.tab.containers");
    redraw(vcx);

    for key in ["enter", "space"] {
        vcx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.set_monitor_ssh_connected_for_test();
                let st = v.monitor_state_mut_for_test(id);
                st.privilege = ContainerPrivilege::CurrentUser;
                st.apply_failure(
                    crate::app::monitor::MonitorFailure::PermissionDenied {
                        engine: ContainerEngine::Docker,
                        privilege: ContainerPrivilege::CurrentUser,
                        detail: "permission denied".to_owned(),
                    },
                    1_000,
                );
                cx.notify();
            });
        });
        redraw(vcx);
        assert!(vcx.debug_bounds("monitor.containers.switch_sudo").is_some());
        vcx.update(|window, app| {
            window.focus(view.read(app).destination_focus(Destination::Monitor));
        });
        redraw(vcx);
        press_key(vcx, "shift-tab");
        redraw(vcx);
        let keystroke = gpui::Keystroke::parse(key).expect("a key");
        vcx.simulate_event(gpui::KeyUpEvent { keystroke });
        vcx.run_until_parked();
        redraw(vcx);
        assert_eq!(
            vcx.update(|_window, app| view
                .read(app)
                .monitor_state_for_test(id)
                .map(|st| st.privilege)),
            Some(ContainerPrivilege::Sudo),
            "{key} presses the sudo button"
        );
    }
}

/// The most a column heading takes at `size`: each character at the widest the shipped
/// semibold faces draw its kind. The test text system draws every character the same
/// width, narrower than a Chinese one, so it cannot say whether a heading fits.
pub(super) fn widest_heading(text: &str, size: Pixels) -> Pixels {
    let ems: f32 = text
        .chars()
        .map(|c| match c {
            ' ' => 0.3,
            'M' | 'm' | '%' => 0.95,
            'A'..='Z' => 0.75,
            'a'..='z' => 0.62,
            _ => 1.0,
        })
        .sum();
    size * ems
}

/// Process headings and sort arrows stay readable in both languages when resizing
/// the dock and switching to full screen.
#[gpui::test]
async fn the_process_headings_are_never_cut_even_with_the_sort_arrow(cx: &mut TestAppContext) {
    use crate::app::copy::monitor_ux::{SORT_CPU, monitor_ux_for};

    let mut cut = Vec::new();
    for locale in [Locale::English, Locale::Chinese] {
        let ux = monitor_ux_for(locale);
        let sorted = [
            (ProcessSortKey::Pid, ux.sort_pid),
            (ProcessSortKey::Name, ux.sort_name),
            (ProcessSortKey::User, ux.sort_user),
            (ProcessSortKey::Cpu, SORT_CPU),
            (ProcessSortKey::Mem, ux.sort_mem),
            (ProcessSortKey::Rss, ux.sort_rss),
        ];
        let plain = [ux.process_cmdline, ux.process_state, ux.process_elapsed];
        for window in [design_window(), size(px(1600.0), px(900.0))] {
            {
                let (view, vcx) = monitor_window(cx, window, locale);
                let id = live_remote(vcx, &view);
                show_remote_terminal(vcx, &view, id);
                toggle_monitor_from_bar(vcx);
                seed_monitor(vcx, &view, id, 5);
                click(vcx, "monitor.tab.processes");
                redraw(vcx);
                let caption =
                    vcx.update(|_window, app| view.read(app).metrics_for_test().caption_size());
                let mut check = |vcx: &mut VisualTestContext, place: &str| {
                    let mut seen = 0;
                    let arrows = sorted.map(|(key, label)| {
                        let selector = format!("monitor.processes.sort.{}", key.id());
                        (selector, format!("{label} ↓"))
                    });
                    let plain = plain.map(|label| {
                        let selector = format!("monitor.processes.column.{label}");
                        (selector, label.to_owned())
                    });
                    for (selector, text) in arrows.into_iter().chain(plain) {
                        let Some(cell) = vcx.debug_bounds(selector.clone().leak()) else {
                            continue;
                        };
                        seen += 1;
                        let needed = widest_heading(&text, caption);
                        if cell.size.width < needed {
                            cut.push(format!(
                                "{locale:?} {window:?} {place}: {text:?} needs {needed}, \
                                 has {}",
                                cell.size.width
                            ));
                        }
                    }
                    seen
                };
                assert!(vcx.update(|_w, app| view.read(app).side_panel_dock_capable_for_test()));
                for width in [360, 460, 620, 900] {
                    vcx.update(|_window, app| {
                        view.update(app, |v, cx| {
                            v.set_side_panel_width_for_test(width as f32, cx)
                        });
                    });
                    redraw(vcx);
                    assert!(check(vcx, &format!("panel {width}")) >= 4);
                }
                click(vcx, "monitor.side.expand");
                redraw(vcx);
                assert!(check(vcx, "full screen") >= 4);
                if window.width > px(1500.0) {
                    assert_eq!(check(vcx, "full screen"), 9, "every column is drawn");
                    for (key, _) in sorted {
                        let selector: &'static str =
                            format!("monitor.processes.sort.{}", key.id()).leak();
                        let Some(before) = vcx.debug_bounds(selector) else {
                            continue;
                        };
                        for _ in 0..2 {
                            click(vcx, selector);
                            redraw(vcx);
                            assert_eq!(vcx.debug_bounds(selector), Some(before), "{selector}");
                        }
                    }
                }
            }
            close_test_windows(cx);
        }
    }
    assert!(
        cut.is_empty(),
        "{} headings cut:\n{}",
        cut.len(),
        cut.join("\n")
    );
}

/// Interactive resource charts (Y-axis, Now/Peak/Avg stats, 1m/5m/15m windows, None gaps,
/// hover crosshair + tooltip) and bottom-bar live telemetry pill visibility and polling
/// gates (R8).
#[gpui::test]
async fn interactive_charts_windows_hover_gaps_and_telemetry_pill(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, size(px(1440.0), px(900.0)), Locale::English);
    let local = local_tab(vcx, &view);

    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(local);
            let now = shellune_core::monitor::now_unix_ms();
            let mut s1 = snapshot(now - 350_000);
            s1.cpu_percent = Some(22.0);
            let mut s2 = snapshot(now - 250_000);
            s2.cpu_percent = Some(48.0);
            let mut s3 = snapshot(now);
            s3.cpu_percent = Some(92.5);
            st.apply_resource_snapshot(s1);
            st.sampler.record_gap(now - 300_000);
            st.apply_resource_snapshot(s2);
            st.apply_resource_snapshot(s3);
            cx.notify();
        });
    });
    redraw(vcx);
    vcx.run_until_parked();
    assert!(vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));
    assert!(
        vcx.debug_bounds("terminal.bar.telemetry_pill").is_some(),
        "a high reading is on the bottom bar when Monitor is closed"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(local),
        "wide terminal keeps background telemetry polling active"
    );

    // Serial tabs never activate the telemetry pill or background polling.
    let (link, _dev, _peer) = scripted_serial();
    let serial = mount_scripted_serial(&view, vcx, "bench", "/dev/ttyFAKE1", false, link);
    show_remote_terminal(vcx, &view, serial);
    redraw(vcx);
    assert!(!vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));

    // Return to local tab: clicking the telemetry pill opens Monitor and deactivates the pill.
    show_remote_terminal(vcx, &view, local);
    redraw(vcx);
    assert!(vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));
    click(vcx, "terminal.bar.telemetry_pill");
    redraw(vcx);
    assert!(monitor_open(vcx, &view));
    assert!(
        !vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()),
        "pill deactivates while Monitor is open"
    );

    // Interactive chart anatomy: time windows, Y-axis labels, Now/Peak/Avg stats, and None gap.
    assert!(vcx.debug_bounds("monitor.section.cpu.trend").is_some());
    for section in ["network", "memory", "cpu"] {
        open_section(vcx, section);
    }
    assert!(vcx.debug_bounds("monitor.section.cpu.trend").is_none());
    assert!(vcx.debug_bounds("monitor.chart.cpu.yaxis").is_some());
    assert!(vcx.debug_bounds("monitor.chart.cpu.stats").is_some());
    assert!(vcx.debug_bounds("monitor.chart.memory.yaxis").is_some());
    assert!(vcx.debug_bounds("monitor.chart.network.yaxis").is_some());

    // Switch time window 1m -> 5m -> 15m and verify history slice grows to include older samples.
    let len_1m = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(local)
            .expect("state")
            .cpu_series()
            .len()
    });
    click(vcx, "monitor.interval");
    redraw(vcx);
    click(vcx, "monitor.window.5m");
    redraw(vcx);
    let len_5m = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(local)
            .expect("state")
            .cpu_series()
            .len()
    });
    click(vcx, "monitor.interval");
    redraw(vcx);
    click(vcx, "monitor.window.15m");
    redraw(vcx);
    let series_15m = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(local)
            .expect("state")
            .cpu_series()
    });
    assert!(vcx.debug_bounds("monitor.interval.menu").is_none());
    assert!(len_5m >= len_1m);
    assert!(
        series_15m.len() > len_5m,
        "15m window exposes older history samples ({} > {})",
        series_15m.len(),
        len_5m
    );
    assert!(
        series_15m.iter().any(|(_, v)| v.is_none()),
        "None gap marker is preserved in window series"
    );

    // Continuous multi-point horizontal hover sweep across the CPU chart canvas:
    // plot origin.y must NEVER shift (no vertical jitter) and distinct X positions track
    // distinct sample indices while keeping the tooltip visible.
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.chart.cpu.canvas");
    let canvas_before = bounds_of(vcx, "monitor.chart.cpu.canvas");
    let hover_y = canvas_before.center().y;
    let mut seen_indices = Vec::new();
    for frac in [0.1_f32, 0.5_f32, 0.9_f32] {
        let hover_x = canvas_before.origin.x + canvas_before.size.width * frac;
        vcx.simulate_mouse_move(point(hover_x, hover_y), None, gpui::Modifiers::none());
        redraw(vcx);
        let canvas_after = bounds_of(vcx, "monitor.chart.cpu.canvas");
        assert_eq!(
            canvas_after.origin.y, canvas_before.origin.y,
            "hover tooltip must never shift chart canvas vertically at frac={frac}"
        );
        let idx = vcx
            .update(|_w, app| {
                view.read(app)
                    .monitor_state_for_test(local)
                    .and_then(|st| st.chart_hover)
                    .map(|(_, i)| i)
            })
            .expect("hovering chart canvas keeps chart_hover active across sweep");
        seen_indices.push(idx);
        assert!(
            vcx.debug_bounds("monitor.chart.cpu.tooltip").is_some(),
            "hovering chart canvas renders timestamp/value tooltip at frac={frac}"
        );
    }
    assert!(
        seen_indices.first() < seen_indices.last(),
        "horizontal sweep advances hovered sample index: {seen_indices:?}"
    );
    vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, gpui::Modifiers::none());
    redraw(vcx);
    assert!(
        vcx.update(|_w, app| view
            .read(app)
            .monitor_state_for_test(local)
            .and_then(|st| st.chart_hover)
            .is_none()),
        "leaving chart canvas clears chart_hover"
    );

    // Inline chart Y-axis ticks do not overlap vertically and auto-size for rate units.
    let inline_top = bounds_of(vcx, "monitor.chart.cpu.yaxis.top");
    let inline_bot = bounds_of(vcx, "monitor.chart.cpu.yaxis.bottom");
    assert!(
        inline_top.bottom() <= inline_bot.top() + px(0.5),
        "inline Y-axis ticks must not overlap ({inline_top:?} vs {inline_bot:?})"
    );
    let net_yaxis = bounds_of(vcx, "monitor.chart.network.yaxis");
    assert!(
        net_yaxis.size.width > px(44.0),
        "rate Y-axis auto-expands beyond 44px so units like KiB/s never truncate: {net_yaxis:?}"
    );

    // Full-screen tall chart renders 3 non-overlapping Y-axis ticks (top / mid / bottom).
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    let fs_top = bounds_of(vcx, "monitor.chart.cpu.yaxis.top");
    let fs_mid = bounds_of(vcx, "monitor.chart.cpu.yaxis.mid");
    let fs_bot = bounds_of(vcx, "monitor.chart.cpu.yaxis.bottom");
    assert!(
        fs_top.bottom() <= fs_mid.top() + px(0.5) && fs_mid.bottom() <= fs_bot.top() + px(0.5),
        "fullscreen 3-tick Y-axis labels must not overlap ({fs_top:?}, {fs_mid:?}, {fs_bot:?})"
    );
    click(vcx, "monitor.fullscreen.dock");
    redraw(vcx);

    // Coalesced polling: in-flight guard prevents duplicate dispatches, and disabling the
    // telemetry pill stops background polling once Monitor is closed.
    let before_in_flight = probes(vcx, &view);
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(local).in_flight = true;
            v.monitor_dispatch_probe_for_test(local, cx);
        });
    });
    assert_eq!(
        probes(vcx, &view),
        before_in_flight,
        "in-flight guard serializes probes without duplicates"
    );
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(local).in_flight = false;
            v.set_monitor_status_pill_for_test(false, cx);
        });
    });
    click(vcx, "monitor.side.close");
    redraw(vcx);
    assert!(!vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        None,
        "closing Monitor with telemetry pill off stops polling cleanly"
    );
}

/// Zero-invasive R9 extended views: expandable per-core CPU bars, block-device Disk I/O,
/// Process Table/Tree toggle preserving ancestors & safe confirmation, Listening Ports tab,
/// Container live stats/ports/mounts, System Services tab with status filter & log shortcut,
/// and per-module graceful degradation.
#[gpui::test]
async fn extended_monitor_views_per_core_disk_io_tree_ports_containers_services_and_degradation(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerLiveStats, ContainerMountSummary,
        ContainerOverview, ContainerPrivilege, ContainerRuntimeDetails, CpuCoreUsage, DiskIoRate,
        ExtendedResourceSnapshot, MonitorModuleStatus, NetworkPortEntry, ServiceManagerKind,
        ServiceState, SocketProtocol, SystemServiceEntry, SystemServiceOverview,
    };

    let (view, vcx) = monitor_window(cx, size(px(1440.0), px(900.0)), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);

    // Seed extended resources (2 samples so interactive Disk I/O chart renders).
    let make_ext = |ts: u64, c0: f32, c1: f32, r_bps: f64, w_bps: f64| ExtendedResourceSnapshot {
        base: snapshot(ts),
        cpu_cores: MonitorModuleStatus::Available(vec![
            CpuCoreUsage {
                core_index: 0,
                label: "cpu0".to_owned(),
                usage_percent: Some(c0),
                user_percent: Some(c0),
                system_percent: Some(0.0),
                iowait_percent: Some(0.0),
            },
            CpuCoreUsage {
                core_index: 1,
                label: "cpu1".to_owned(),
                usage_percent: Some(c1),
                user_percent: Some(c1),
                system_percent: Some(0.0),
                iowait_percent: Some(0.0),
            },
        ]),
        disk_io: MonitorModuleStatus::Available(vec![DiskIoRate {
            device: "nvme0n1".to_owned(),
            read_bytes_total: 4 << 20,
            write_bytes_total: 2 << 20,
            read_bytes_per_sec: Some(r_bps),
            write_bytes_per_sec: Some(w_bps),
            busy_percent: Some(18.0),
            active: true,
        }]),
    };
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.apply_extended_resource_snapshot(make_ext(10_000, 15.0, 25.0, 10240.0, 4096.0));
            st.apply_extended_resource_snapshot(make_ext(13_000, 40.0, 62.0, 20480.0, 8192.0));
            cx.notify();
        });
    });
    redraw(vcx);

    // The details of the CPU name each core, and the disk's its throughput.
    open_section(vcx, "cpu");
    open_section(vcx, "disk");
    assert!(vcx.debug_bounds("monitor.cpu.cores.grid").is_some());
    assert!(vcx.debug_bounds("monitor.cpu.core.0").is_some());
    assert!(vcx.debug_bounds("monitor.cpu.core.1").is_some());
    assert!(vcx.debug_bounds("monitor.card.disk_io").is_some());
    assert!(vcx.debug_bounds("monitor.chart.disk_io.stats").is_some());

    // Isolated per-module degradation for per-core CPU and Disk I/O never breaks CPU/Memory cards.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.latest_cpu_cores = MonitorModuleStatus::unavailable("per-core unavailable");
            st.latest_disk_io = MonitorModuleStatus::unavailable("diskstats restricted");
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.cpu.cores.unavailable").is_some());
    assert!(vcx.debug_bounds("monitor.disk_io.unavailable").is_some());
    assert!(vcx.debug_bounds("monitor.card.memory").is_some());

    // Processes tab: Table <-> Tree toggle preserves search ancestors & safe confirmation.
    click(vcx, "monitor.tab.processes");
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            let mut p1 = process(100, "systemd", Some(0.5));
            p1.ppid = None;
            let mut p2 = process(200, "sshd", Some(1.0));
            p2.ppid = Some(100);
            let mut p3 = process(300, "api-worker", Some(22.0));
            p3.ppid = Some(200);
            st.apply_processes(vec![p1, p2, p3]);
            cx.notify();
        });
    });
    redraw(vcx);
    click(vcx, "monitor.processes.view.tree");
    redraw(vcx);
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_set_filter_texts_for_test("api-worker", "", cx);
        });
    });
    redraw(vcx);
    assert!(
        vcx.debug_bounds("monitor.process.100").is_some()
            && vcx.debug_bounds("monitor.process.200").is_some()
            && vcx.debug_bounds("monitor.process.300").is_some(),
        "Tree search keeps ancestor processes 100 and 200 visible above matched child 300"
    );
    click(vcx, "monitor.process.300");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.process.details").is_some());

    // Ports tab: degraded Unavailable state, then populated listening ports.
    click(vcx, "monitor.tab.ports");
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_ports(MonitorModuleStatus::unavailable("ss/netstat not found"));
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.ports.unavailable").is_some());
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_ports(MonitorModuleStatus::Available(vec![NetworkPortEntry {
                    protocol: SocketProtocol::Tcp,
                    local_address: "0.0.0.0".to_owned(),
                    local_port: 8080,
                    peer_address: None,
                    peer_port: None,
                    state: "LISTEN".to_owned(),
                    pid: Some(300),
                    process_name: Some("api-worker".to_owned()),
                }]));
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.0").is_some());

    // Containers tab: live stats, structured ports, mounts, AND isolated stats failure.
    click(vcx, "monitor.tab.containers");
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            let mut mounts_map = std::collections::HashMap::new();
            mounts_map.insert(
                "ctr123456789".to_owned(),
                vec![ContainerMountSummary {
                    mount_type: "bind".to_owned(),
                    source: "/srv/app".to_owned(),
                    destination: "/app".to_owned(),
                    read_only: Some(true),
                }],
            );
            v.monitor_state_mut_for_test(id)
                .apply_containers_with_runtime((
                    ContainerOverview {
                        engine: ContainerEngine::Docker,
                        privilege: ContainerPrivilege::CurrentUser,
                        containers: vec![ContainerInfo {
                            id: "ctr123456789".to_owned(),
                            name: "web".to_owned(),
                            image: "nginx:alpine".to_owned(),
                            state: "running".to_owned(),
                            status: "Up 1 hour".to_owned(),
                            ports: "0.0.0.0:9090->80/tcp".to_owned(),
                            created: "1 hour ago".to_owned(),
                        }],
                        images: Vec::new(),
                        networks: Vec::new(),
                        volumes: Vec::new(),
                    },
                    ContainerRuntimeDetails {
                        stats: MonitorModuleStatus::Available(vec![ContainerLiveStats {
                            id: "ctr123456789".to_owned(),
                            name: "web".to_owned(),
                            cpu_percent: Some(3.4),
                            mem_percent: Some(12.0),
                            mem_used_bytes: Some(128 << 20),
                            mem_limit_bytes: Some(1 << 30),
                            mem_usage_text: "128MiB / 1GiB".to_owned(),
                            net_io_text: "1.2MB / 400kB".to_owned(),
                            block_io_text: "0B / 8kB".to_owned(),
                            net_io_bytes: None,
                            block_io_bytes: None,
                            pids: Some(4),
                        }]),
                        mounts: MonitorModuleStatus::Available(mounts_map),
                    },
                ));
            cx.notify();
        });
    });
    redraw(vcx);
    click(vcx, "monitor.ctr.row.ctr123456789");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.ctr.stats.ctr123456789").is_some());
    assert!(vcx.debug_bounds("monitor.ctr.ports.ctr123456789").is_some());
    assert!(
        vcx.debug_bounds("monitor.ctr.mounts.ctr123456789")
            .is_some()
    );

    // Stats failure degrades only stats banner while preserving the container card.
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id).container_runtime.stats =
                MonitorModuleStatus::unavailable("stats timed out");
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(
        vcx.debug_bounds("monitor.containers.stats.unavailable")
            .is_some()
    );
    assert!(vcx.debug_bounds("monitor.ctr.ports.ctr123456789").is_some());

    // Services tab: degraded Unavailable state, then systemd services + Failed filter + logs.
    click(vcx, "monitor.tab.services");
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_services(MonitorModuleStatus::unavailable("no systemd PID 1"));
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.services.unavailable").is_some());
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_services(MonitorModuleStatus::Available(SystemServiceOverview {
                    manager: ServiceManagerKind::Systemd,
                    services: vec![
                        SystemServiceEntry {
                            name: "nginx.service".to_owned(),
                            state: ServiceState::Active,
                            sub_state: "running".to_owned(),
                            load_state: Some("loaded".to_owned()),
                            description: "Nginx HTTP server".to_owned(),
                            pid: None,
                        },
                        SystemServiceEntry {
                            name: "redis.service".to_owned(),
                            state: ServiceState::Failed,
                            sub_state: "failed".to_owned(),
                            load_state: Some("loaded".to_owned()),
                            description: "Redis cache".to_owned(),
                            pid: None,
                        },
                    ],
                }));
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.service.0").is_some());
    assert!(vcx.debug_bounds("monitor.service.1").is_some());
    click(vcx, "monitor.services.filter.failed");
    redraw(vcx);
    let filtered_names: Vec<String> = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(id)
            .expect("state")
            .filtered_services()
            .into_iter()
            .map(|s| s.name.clone())
            .collect()
    });
    assert_eq!(
        filtered_names,
        vec!["redis.service".to_owned()],
        "Failed filter leaves only failed services"
    );
    assert!(vcx.debug_bounds("monitor.service.0").is_some());
    click(vcx, "monitor.service.logs.0");
    redraw(vcx);
    let launches = vcx.update(|_w, app| view.read(app).monitor_local_launches_for_test());
    assert!(
        launches
            .iter()
            .any(|s| s.args().iter().any(|a| a == "redis.service")),
        "View logs launches journalctl for the selected systemd unit: {launches:?}"
    );
}

/// Cross-module R10 linkage: Monitor -> Ask AI attaches structured @monitor chip without
/// auto-sending and keeps Monitor visible. Disk mount -> Open in SFTP opens the remote
/// path. SSH Container &
/// Listening Port -> Forward Port prefills Forwards drawer (hidden on local sessions).
#[gpui::test]
async fn cross_module_linkage_ai_sftp_mount_and_ssh_port_forwarding(cx: &mut TestAppContext) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege, NetworkPortEntry,
        SocketProtocol,
    };

    let (view, vcx) = monitor_window(cx, size(px(1440.0), px(900.0)), Locale::English);
    let ssh = live_remote(vcx, &view);
    vcx.update(|_w, app| {
        view.update(app, |v, _| v.set_monitor_ssh_connected_for_test());
    });
    show_remote_terminal(vcx, &view, ssh);
    redraw(vcx);

    // Attach a scripted SFTP browse channel to `ssh` and close Files before testing jump.
    let sftp_remote = open_files(vcx, &view, ssh);
    click(vcx, "files.close");
    redraw(vcx);

    toggle_monitor_from_bar(vcx);
    vcx.update(|_w, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(ssh);
            let mut snap = snapshot(10_000);
            snap.disks = vec![DiskMountUsage {
                filesystem: "/dev/vda1".to_owned(),
                mount_point: "/var".to_owned(),
                total_bytes: 100 << 30,
                used_bytes: 60 << 30,
                available_bytes: 40 << 30,
                usage_percent: 60.0,
            }];
            st.apply_resource_snapshot(snap);
            st.apply_processes(vec![process(412, "nginx", Some(14.0))]);
            st.apply_ports(shellune_core::monitor::MonitorModuleStatus::Available(
                vec![NetworkPortEntry {
                    protocol: SocketProtocol::Tcp,
                    local_address: "0.0.0.0".to_owned(),
                    local_port: 8080,
                    peer_address: None,
                    peer_port: None,
                    state: "LISTEN".to_owned(),
                    pid: Some(412),
                    process_name: Some("nginx".to_owned()),
                }],
            ));
            st.apply_containers(ContainerOverview {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                containers: vec![ContainerInfo {
                    id: "api112233445".to_owned(),
                    name: "api".to_owned(),
                    image: "api:latest".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 3 hours".to_owned(),
                    ports: "0.0.0.0:9090->80/tcp".to_owned(),
                    created: "3 hours ago".to_owned(),
                }],
                images: Vec::new(),
                networks: Vec::new(),
                volumes: Vec::new(),
            });
            cx.notify();
        });
    });
    redraw(vcx);

    // 1) Monitor -> Ask AI on wide screen attaches @monitor chip without auto-sending and
    // keeps Monitor visible concurrently alongside AI.
    click(vcx, "monitor.diagnose_ai");
    redraw(vcx);
    assert!(
        monitor_open(vcx, &view),
        "wide screen keeps Monitor visible"
    );
    assert!(vcx.update(|_w, app| view.read(app).ai_side_panel_open_for_test()));
    let chips = vcx.update(|_w, app| view.read(app).monitor_ai_context_chips_for_test());
    assert!(
        chips.iter().any(|c| matches!(
            c,
            shellune_ai::ContextChip::Monitor(m)
                if m.scope == shellune_ai::MonitorContextKind::Overview
        )),
        "Monitor -> Ask AI attaches a structured @monitor chip: {chips:?}"
    );
    assert!(
        vcx.update(|_w, app| view.read(app).ai_prompt_text_for_test(app))
            .is_some_and(|p| !p.trim().is_empty()),
        "composer prompt is prefilled without auto-sending"
    );

    // Close AI so Monitor + SFTP test is clean.
    click(vcx, "session.sidebar.ai");
    redraw(vcx);

    // 2) Disk mount -> Open in SFTP opens SFTP directly at `/var`.
    assert!(vcx.debug_bounds("monitor.disk.open_sftp").is_none());
    open_section(vcx, "disk");
    sftp_remote.0.lock().expect("lock").sent.clear();
    scroll_wholly_into_view(vcx, "monitor.resources", "monitor.disk.open_sftp");
    click(vcx, "monitor.disk.open_sftp");
    redraw(vcx);
    assert!(vcx.update(|_w, app| {
        view.read(app)
            .right_dock_slots_for_test()
            .contains(&crate::app::workbench::DockTool::Files)
    }));
    let requested_paths: Vec<String> = sftp_remote
        .0
        .lock()
        .expect("lock")
        .sent
        .iter()
        .filter_map(|req| match req {
            shellune_core::BrowseRequest::List { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert!(
        requested_paths.iter().any(|p| p == "/var"),
        "Open in SFTP requested remote listing at /var: {requested_paths:?}"
    );
    click(vcx, "files.close");
    redraw(vcx);

    // 3) SSH Listening Port -> Forward Port prefills Forwards bottom drawer safely (loopback).
    click(vcx, "monitor.tab.ports");
    redraw(vcx);
    click(vcx, "monitor.port.forward.0");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_w, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Forwards)
    );
    let fields = vcx
        .update(|_w, app| view.read(app).forward_editor_fields_for_test(app))
        .expect("forward editor open and prefilled");
    assert_eq!(fields.1, "127.0.0.1", "defaults to safe loopback bind");
    assert_eq!(
        fields.3, "127.0.0.1",
        "wildcard 0.0.0.0 normalizes to 127.0.0.1"
    );
    assert_eq!(
        fields.4, "8080",
        "target port prefilled from listening port"
    );

    // 4) SSH Container Port -> Forward Port prefills Forwards bottom drawer for port 9090.
    click(vcx, "monitor.tab.containers");
    redraw(vcx);
    click(vcx, "monitor.ctr.row.api112233445");
    redraw(vcx);
    click(vcx, "monitor.ctr.port.forward.api112233445.9090");
    redraw(vcx);
    let ctr_fields = vcx
        .update(|_w, app| view.read(app).forward_editor_fields_for_test(app))
        .expect("container port forward editor open");
    assert_eq!(ctr_fields.1, "127.0.0.1");
    assert_eq!(ctr_fields.4, "9090");
    click(vcx, "drawer.close");
    redraw(vcx);

    // 4b) Triggering Open in SFTP and Forward Port from Full-Screen Monitor exits fullscreen
    // back to the terminal workspace so SFTP and the Forwards drawer are immediately visible.
    click(vcx, "monitor.tab.resources");
    redraw(vcx);
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert!(fullscreen(vcx, &view));
    sftp_remote.0.lock().expect("lock").sent.clear();
    click(vcx, "monitor.disk.open_sftp");
    redraw(vcx);
    assert!(
        !fullscreen(vcx, &view),
        "Open in SFTP from fullscreen Monitor exits fullscreen"
    );
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert!(vcx.update(|_w, app| {
        view.read(app)
            .right_dock_slots_for_test()
            .contains(&crate::app::workbench::DockTool::Files)
    }));
    click(vcx, "files.close");
    redraw(vcx);

    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert!(fullscreen(vcx, &view));
    click(vcx, "monitor.tab.ports");
    redraw(vcx);
    click(vcx, "monitor.port.forward.0");
    redraw(vcx);
    assert!(
        !fullscreen(vcx, &view),
        "Forward Port from fullscreen Monitor exits fullscreen"
    );
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
    assert_eq!(
        vcx.update(|_w, app| view.read(app).bottom_drawer_tab_for_test()),
        Some(crate::app::workbench::BottomDrawerTab::Forwards),
        "Forwards bottom drawer is immediately visible after leaving fullscreen Monitor"
    );
    click(vcx, "drawer.close");
    redraw(vcx);

    // 5) Local session in a clean window never renders SSH-only Open in SFTP or Forward Port.
    let (local_view, lvcx) = monitor_window(cx, size(px(1440.0), px(900.0)), Locale::English);
    let local = local_tab(lvcx, &local_view);
    toggle_monitor_from_bar(lvcx);
    lvcx.update(|_w, app| {
        local_view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(local);
            st.apply_resource_snapshot(snapshot(20_000));
            st.apply_ports(shellune_core::monitor::MonitorModuleStatus::Available(
                vec![NetworkPortEntry {
                    protocol: SocketProtocol::Tcp,
                    local_address: "127.0.0.1".to_owned(),
                    local_port: 3000,
                    peer_address: None,
                    peer_port: None,
                    state: "LISTEN".to_owned(),
                    pid: Some(10),
                    process_name: Some("node".to_owned()),
                }],
            ));
            st.apply_containers(ContainerOverview {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                containers: vec![ContainerInfo {
                    id: "loc112233445".to_owned(),
                    name: "local-web".to_owned(),
                    image: "nginx:alpine".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 10m".to_owned(),
                    ports: "127.0.0.1:8000->80/tcp".to_owned(),
                    created: "10m ago".to_owned(),
                }],
                images: Vec::new(),
                networks: Vec::new(),
                volumes: Vec::new(),
            });
            cx.notify();
        });
    });
    redraw(lvcx);
    assert!(
        {
            open_section(lvcx, "disk");
            lvcx.debug_bounds("monitor.disk.open_sftp").is_none()
        },
        "local session hides Open in SFTP"
    );
    click(lvcx, "monitor.tab.ports");
    redraw(lvcx);
    assert!(lvcx.debug_bounds("monitor.port.0").is_some());
    assert!(
        lvcx.debug_bounds("monitor.port.forward.0").is_none(),
        "local session hides SSH Forward Port on listening ports"
    );
    click(lvcx, "monitor.tab.containers");
    redraw(lvcx);
    click(lvcx, "monitor.ctr.row.loc112233445");
    redraw(lvcx);
    assert!(
        lvcx.debug_bounds("monitor.ctr.ports.loc112233445")
            .is_some()
    );
    assert!(
        lvcx.debug_bounds("monitor.ctr.port.forward.loc112233445.8000")
            .is_none(),
        "local session hides SSH Forward Port on container ports"
    );
}

/// R8: Monitor Services tab supports confirmed Start/Stop/Restart/Reload lifecycle
/// actions with post-action refresh and permission diagnostics. Containers keeps
/// its controls within the dock.
#[gpui::test]
async fn t6_monitor_services_confirmed_lifecycle_permission_diagnostics_and_compact_containers_header(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege, MonitorError,
        MonitorModuleStatus, ServiceAction, ServiceManagerKind, ServicePrivilege, ServiceState,
        SystemServiceEntry, SystemServiceOverview,
    };

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);

    // Seed Services and Containers in the standard dock.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.apply_services(MonitorModuleStatus::Available(SystemServiceOverview {
                manager: ServiceManagerKind::Systemd,
                services: vec![
                    SystemServiceEntry {
                        name: "nginx.service".to_owned(),
                        state: ServiceState::Active,
                        sub_state: "running".to_owned(),
                        load_state: Some("loaded".to_owned()),
                        description: "A high performance web server".to_owned(),
                        pid: None,
                    },
                    SystemServiceEntry {
                        name: "redis.service".to_owned(),
                        state: ServiceState::Failed,
                        sub_state: "failed".to_owned(),
                        load_state: Some("loaded".to_owned()),
                        description: "Redis in-memory store".to_owned(),
                        pid: None,
                    },
                ],
            }));
            st.apply_containers(ContainerOverview {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                containers: vec![ContainerInfo {
                    id: "c11223344556".to_owned(),
                    name: "api".to_owned(),
                    image: "api:latest".to_owned(),
                    state: "running".to_owned(),
                    status: "Up 2h".to_owned(),
                    ports: String::new(),
                    created: "2h ago".to_owned(),
                }],
                images: Vec::new(),
                networks: Vec::new(),
                volumes: Vec::new(),
            });
            cx.notify();
        });
    });

    // 1. Check the container controls and filter in the dock.
    click(vcx, "monitor.tab.containers");
    redraw(vcx);
    let header_bounds = bounds_of(vcx, "monitor.containers.header");
    let controls_row = bounds_of(vcx, "monitor.containers.controls");
    let sub_row = bounds_of(vcx, "monitor.containers.sub_row");
    assert!(
        controls_row.bottom() <= sub_row.top() + px(1.0),
        "controls row sits cleanly above sub-tabs+filter row"
    );
    assert!(
        header_bounds.size.height <= px(104.0),
        "Containers header must leave room for the filter: {header_bounds:?}"
    );

    // 2. Services lifecycle action requires explicit confirmation, executes on confirm,
    // triggers post-action probe refresh, and surfaces permission diagnostics on failure.
    click(vcx, "monitor.tab.services");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.service.restart.0").is_some());
    assert!(vcx.debug_bounds("monitor.service.reload.0").is_none());
    click(vcx, "monitor.service.0");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.service.restart.0").is_some());
    assert!(vcx.debug_bounds("monitor.service.reload.0").is_some());
    assert!(vcx.debug_bounds("monitor.service.stop.0").is_some());
    assert!(vcx.debug_bounds("monitor.service.start.1").is_some());

    // Clicking Restart opens confirmation bar without executing immediately.
    click(vcx, "monitor.service.restart.0");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    assert!(
        vcx.update(|_window, app| view
            .read(app)
            .monitor_service_action_log_for_test()
            .is_empty()),
        "service action must not execute before confirmation"
    );

    // Confirming with mock Ok(()) logs action and triggers post-action refresh probe.
    let probes_before = vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test());
    vcx.update(|_window, app| {
        view.update(app, |v, _| {
            v.set_monitor_service_action_mock_for_test(Some(Ok(())));
        });
    });
    click(vcx, "monitor.confirm.proceed");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_window, app| view.read(app).monitor_service_action_log_for_test()),
        vec![(
            ServiceManagerKind::Systemd,
            "nginx.service".to_owned(),
            ServiceAction::Restart,
            ServicePrivilege::CurrentUser,
        )]
    );
    assert!(
        vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test()) > probes_before,
        "successful service action triggers immediate state refresh"
    );
    assert!(vcx.debug_bounds("monitor.services.notice").is_some());

    // Permission denied error surfaces clear permission diagnostic banner.
    vcx.update(|_window, app| {
        view.update(app, |v, _| {
            v.set_monitor_service_action_mock_for_test(Some(Err(MonitorError::CommandFailed {
                detail: "Permission denied — try switching to sudo".to_owned(),
            })));
        });
    });
    click(vcx, "monitor.service.stop.0");
    redraw(vcx);
    click(vcx, "monitor.confirm.proceed");
    redraw(vcx);
    let notice = vcx.update(|_window, app| {
        view.read(app)
            .monitor_state_for_test(id)
            .and_then(|st| st.service_notice.clone())
    });
    assert!(
        notice.as_ref().is_some_and(|(tone, msg)| {
            *tone == crate::app::theme::Tone::Danger
                && msg.to_ascii_lowercase().contains("permission denied")
        }),
        "permission failure must render danger diagnostic: {notice:?}"
    );
}

/// R8: Active port forwards surface a clickable `tunnels.pill` on the terminal bottom bar
/// that opens the non-blocking bottom drawer to Forwards.
#[gpui::test]
async fn t6_terminal_bottom_bar_shows_active_tunnels_pill_and_opens_forwards_drawer(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let session = live_remote(vcx, &view);
    redraw(vcx);
    assert!(
        vcx.debug_bounds("tunnels.pill").is_none(),
        "no tunnels pill before any forward is active"
    );

    let host = vcx.update(|_window, app| view.read(app).book().hosts()[0].id());
    let rule = shellune_core::ForwardRule::local(
        host,
        shellune_core::Endpoint::loopback(18080).expect("listen"),
        shellune_core::Endpoint::new("127.0.0.1", 80).expect("target"),
    );
    vcx.update(|_window, app| {
        view.update(app, |view, cx| {
            let _ = view.install_listening_forward_for_test(session, rule, "127.0.0.1", 18080);
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(
        vcx.debug_bounds("tunnels.pill").is_some(),
        "active forward displays clickable tunnels pill in terminal bottom bar"
    );
    click(vcx, "tunnels.pill");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("bottom_drawer").is_some(),
        "clicking tunnels.pill opens the non-blocking bottom drawer"
    );
    assert!(
        vcx.debug_bounds("drawer.forwards").is_some(),
        "tunnels.pill opens the Forwards tab inside the bottom drawer"
    );
}

/// The SSH container header keeps its sudo toggle and filter usable in both languages.
#[gpui::test]
async fn the_ssh_container_controls_fit_the_dock_in_both_languages(cx: &mut TestAppContext) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege,
    };

    for locale in [Locale::English, Locale::Chinese] {
        let (view, vcx) = monitor_window(cx, design_window(), locale);
        let id = live_remote(vcx, &view);
        toggle_monitor_from_bar(vcx);

        vcx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.set_monitor_ssh_connected_for_test();
                let st = v.monitor_state_mut_for_test(id);
                st.apply_containers(ContainerOverview {
                    engine: ContainerEngine::Docker,
                    privilege: ContainerPrivilege::CurrentUser,
                    containers: vec![ContainerInfo {
                        id: "c11223344556".to_owned(),
                        name: "api".to_owned(),
                        image: "api:latest".to_owned(),
                        state: "running".to_owned(),
                        status: "Up 2h".to_owned(),
                        ports: String::new(),
                        created: "2h ago".to_owned(),
                    }],
                    images: Vec::new(),
                    networks: Vec::new(),
                    volumes: Vec::new(),
                });
                cx.notify();
            });
        });
        click(vcx, "monitor.tab.containers");
        redraw(vcx);

        let header = bounds_of(vcx, "monitor.containers.header");
        let podman = bounds_of(vcx, "monitor.containers.engine.podman");
        let sudo = bounds_of(vcx, "monitor.containers.priv.sudo");
        let filter = bounds_of(vcx, "monitor.containers.filter");

        assert!(
            podman.right() <= header.right() + px(1.0),
            "{locale:?}: Podman chip must stay inside header right edge: podman={podman:?}, header={header:?}"
        );
        assert!(
            sudo.right() <= header.right() + px(1.0),
            "{locale:?}: SSH sudo toggle must stay inside the dock: sudo={sudo:?}, header={header:?}"
        );
        for sel in [
            "monitor.containers.sub.containers",
            "monitor.containers.sub.images",
            "monitor.containers.sub.networks",
            "monitor.containers.sub.volumes",
        ] {
            let tab_bounds = bounds_of(vcx, sel);
            assert!(
                tab_bounds.right() <= header.right() + px(1.0),
                "{locale:?}: sub-tab {sel} must not overflow header: tab={tab_bounds:?}, header={header:?}"
            );
        }
        assert!(
            filter.size.width >= px(96.0) && filter.right() <= header.right() + px(1.0),
            "{locale:?}: Containers filter must stay usable (>=96px) and inside header: filter={filter:?}, header={header:?}"
        );
    }
}

#[gpui::test]
async fn monitoring_paused_before_the_first_sample_has_a_one_shot_refresh(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::Chinese);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_resource_snapshot(snapshot(1_000));
            cx.notify();
        })
    });
    redraw(vcx);
    click(vcx, "monitor.pause");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.paused").is_some());
    click(vcx, "monitor.tab.processes");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.paused").is_none());
    assert!(vcx.debug_bounds("monitor.paused.empty").is_some());
    assert_eq!(
        vcx.update(|_, app| view
            .read(app)
            .monitor_state_for_test(id)
            .and_then(|state| state.sampled_at_ms(MonitorTab::Processes))),
        None,
    );
    assert!(
        vcx.debug_bounds("monitor.header.updated").is_none(),
        "a resource sample cannot make a never-sampled process tab look current"
    );
    let before = probes(vcx, &view);
    click(vcx, "monitor.refresh");
    redraw(vcx);
    assert_eq!(probes(vcx, &view), before + 1);
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            let state = v.monitor_state_mut_for_test(id);
            assert!(
                state.paused,
                "one-shot refresh does not change auto-sampling"
            );
            state.apply_processes(Vec::new());
            cx.notify();
        })
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.empty").is_some());
    assert!(vcx.debug_bounds("monitor.paused.empty").is_none());
    assert!(vcx.debug_bounds("monitor.header.updated").is_some());
    click(vcx, "monitor.interval");
    redraw(vcx);
    click(vcx, "monitor.interval.option.60");
    assert_eq!(
        vcx.update(|_, app| view.read(app).monitor_prefs_for_test().interval_secs()),
        60
    );
    assert_eq!(probes(vcx, &view), before + 1);
    redraw(vcx);
    click(vcx, "monitor.paused.resume");
    assert!(probes(vcx, &view) > before + 1);
}

#[gpui::test]
async fn disk_pressure_shortcut_selects_the_fullest_other_mount_and_its_own_trend(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            let state = v.monitor_state_mut_for_test(id);
            for (at, usage) in [(1_000, 90.), (4_000, 97.)] {
                let mut shot = snapshot(at);
                for (mount, pct) in [("/var", 87.), ("/backups", usage)] {
                    shot.disks.push(DiskMountUsage {
                        filesystem: "/dev/sdb".into(),
                        mount_point: mount.into(),
                        total_bytes: 1000,
                        used_bytes: (10. * pct) as u64,
                        available_bytes: 1000 - (10. * pct) as u64,
                        usage_percent: pct,
                    });
                }
                state.apply_resource_snapshot(shot);
            }
            cx.notify();
        })
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.disk.low").is_none());
    click(vcx, "monitor.disk.other_high");
    redraw(vcx);
    vcx.update(|_, app| {
        let state = view.read(app).monitor_state_for_test(id).expect("monitor");
        assert_eq!(state.selected_disk_mount.as_deref(), Some("/backups"));
        assert_eq!(
            state.selected_disk_series(),
            [(1_000, Some(90.)), (4_000, Some(97.))]
        );
        assert!(state.open_dropdown.is_none());
    });
    assert!(
        vcx.debug_bounds("monitor.disk.low").is_some(),
        "the mount shown is low itself, and the folded section says so"
    );
    // Paused and with every warning on, the four values still need no scrolling.
    click(vcx, "monitor.pause");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.paused.resume").is_some());
    assert!(vcx.debug_bounds("monitor.disk.other_high").is_some());
    let page = bounds_of(vcx, "monitor.resources");
    for section in ["cpu", "memory", "disk", "network"] {
        let value = bounds_of(vcx, &format!("monitor.section.{section}.value"));
        assert_fits_inside_bounds(value, page, section);
    }
}

#[gpui::test]
async fn host_diagnosis_uses_unfiltered_recent_cpu_leaders_and_omits_old_samples(
    cx: &mut TestAppContext,
) {
    use crate::app::copy::monitor_ux::monitor_ux_for;
    use crate::app::monitor::ProcessFilterPreset;

    for recent in [true, false] {
        let (view, vcx) = monitor_window(cx, size(px(1440.0), px(900.0)), Locale::English);
        let id = local_tab(vcx, &view);
        toggle_monitor_from_bar(vcx);
        let now = shellune_core::monitor::now_unix_ms();
        let captured = if recent { now } else { now - 300_000 };
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                let st = v.monitor_state_mut_for_test(id);
                st.apply_resource_snapshot(snapshot(captured));
                let mut leader = process(99, "worker", Some(90.0));
                leader.command_line = "worker --token sk-secret1234567890abcdef".to_owned();
                st.apply_processes(vec![process(1, "idle", Some(0.5)), leader]);
                st.process_filter = "idle".to_owned();
                st.process_filter_preset = ProcessFilterPreset::Running;
                st.toggle_process_sort(ProcessSortKey::Pid);
                assert!(st.filtered_processes().is_empty());
                cx.notify();
            });
        });
        redraw(vcx);
        click(vcx, "monitor.diagnose_ai");
        redraw(vcx);
        let chips = vcx.update(|_, app| view.read(app).monitor_ai_context_chips_for_test());
        let [shellune_ai::ContextChip::Monitor(chip)] = chips.as_slice() else {
            panic!("expected one diagnostic attachment");
        };
        assert!(!chip.unredacted);
        assert_eq!(chip.captured_at_ms, Some(captured));
        assert!(!chip.summary.contains("sk-secret1234567890abcdef"));
        assert_eq!(chip.summary.contains("PID 99 worker"), recent);
        if recent {
            assert!(
                chip.summary.find("PID 99 worker").expect("leader")
                    < chip.summary.find("PID 1 idle").expect("remaining process")
            );
        }
        let ux = monitor_ux_for(Locale::English);
        let expected = if recent {
            ux.diagnose_host_prompt
        } else {
            ux.diagnose_metrics_prompt
        };
        assert_eq!(
            vcx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
                .as_deref(),
            Some(expected)
        );
        close_test_windows(cx);
    }
}

#[gpui::test]
async fn process_facts_stay_on_one_line_and_an_empty_filter_can_be_cleared(
    cx: &mut TestAppContext,
) {
    use crate::app::monitor::ProcessFilterPreset;

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);
    seed_monitor(vcx, &view, id, 3);
    click(vcx, "monitor.tab.processes");
    click(vcx, "monitor.process.3");
    redraw(vcx);
    let caption = vcx.update(|_, app| view.read(app).metrics_for_test().caption_size());
    for expand in [false, true] {
        if expand {
            click(vcx, "monitor.side.expand");
            redraw(vcx);
        }
        let details = bounds_of(vcx, "monitor.process.details");
        let elapsed = bounds_of(vcx, "monitor.process.fact.3");
        assert!(
            elapsed.size.height <= caption * 2.0 && elapsed.size.width > caption * 2.0,
            "the elapsed time is a horizontal value, full screen {expand}: {elapsed:?}"
        );
        assert!(elapsed.left() >= details.left() && elapsed.right() <= details.right() + px(1.0));
    }
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.monitor_set_filter_texts_for_test("missing-name", "", cx);
            v.monitor_state_mut_for_test(id).process_filter_preset = ProcessFilterPreset::HighCpu;
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.process.3").is_none());
    click(vcx, "monitor.processes.clear_filters");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.process.3").is_some());
    assert!(
        vcx.debug_bounds("monitor.processes.clear_filters")
            .is_none()
    );
    vcx.update(|_, app| {
        let v = view.read(app);
        assert!(v.monitor_filter_texts_for_test(app).0.is_empty());
        assert!(
            !v.monitor_state_for_test(id)
                .expect("state")
                .process_filter_active()
        );
    });
}

#[gpui::test]
async fn process_confirmation_rechecks_the_pid_and_command_before_dispatch(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::ProcessSignal;

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    toggle_monitor_from_bar(vcx);
    click(vcx, "monitor.tab.processes");
    let mut different_command = process(4242, "worker", Some(3.0));
    different_command.command_line = "/usr/bin/worker --other-job".to_owned();
    let mut different_user = process(4242, "worker", Some(3.0));
    different_user.user = "another-owner".to_owned();
    for updates in [
        vec![vec![]],
        vec![vec![different_command]],
        vec![vec![different_user]],
        vec![vec![], vec![process(4242, "worker", Some(6.0))]],
    ] {
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                v.set_monitor_ssh_connected_for_test();
                let state = v.monitor_state_mut_for_test(id);
                let proc = process(4242, "worker", Some(1.0));
                state.apply_processes(vec![proc.clone()]);
                state.process_notice = None;
                state.confirm_process(&proc, ProcessAction::Signal(ProcessSignal::Kill), false);
                state.apply_processes(vec![process(4242, "worker", Some(2.0))]);
                assert!(
                    state.confirm_target_current(state.pending_confirm.as_ref().expect("pending"))
                );
                for sample in updates {
                    state.apply_processes(sample);
                }
                assert!(
                    !state.confirm_target_current(state.pending_confirm.as_ref().expect("pending"))
                );
                cx.notify();
            });
        });
        redraw(vcx);
        click(vcx, "monitor.confirm.proceed");
        redraw(vcx);
        vcx.update(|_, app| {
            let v = view.read(app);
            let state = v.monitor_state_for_test(id).expect("state");
            assert!(state.pending_confirm.is_none());
            assert_eq!(
                state.process_notice.as_ref().map(|(tone, _)| *tone),
                Some(crate::app::theme::Tone::Warning)
            );
            assert_eq!(v.monitor_process_action_count_for_test(), 0);
        });
    }
}

#[gpui::test]
async fn ipv6_binds_copy_with_brackets_and_keep_udp_read_only(cx: &mut TestAppContext) {
    use shellune_core::monitor::{MonitorModuleStatus, NetworkPortEntry, SocketProtocol};

    let (view, vcx) = monitor_window(cx, design_window(), Locale::Chinese);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    toggle_monitor_from_bar(vcx);
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_monitor_ssh_connected_for_test();
            let st = v.monitor_state_mut_for_test(id);
            st.apply_ports(MonitorModuleStatus::Available(vec![NetworkPortEntry {
                protocol: SocketProtocol::Udp6,
                local_address: "::".into(),
                local_port: 443,
                peer_address: None,
                peer_port: None,
                state: "UNCONN".into(),
                pid: None,
                process_name: None,
            }]));
            cx.notify();
        });
    });
    click(vcx, "monitor.tab.ports");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.forward.0").is_none());
    click(vcx, "monitor.port.copy.0");
    assert_eq!(
        vcx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
        Some("[::]:443".into())
    );
}

#[gpui::test]
async fn container_actions_follow_the_id_and_clear_when_the_target_changes(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerEnginePreference, ContainerInfo, ContainerOverview,
        ContainerPrivilege, ContainerRuntimeDetails, MonitorModuleStatus,
    };
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    toggle_monitor_from_bar(vcx);
    let container = |id: &str, name: &str| ContainerInfo {
        id: id.into(),
        name: name.into(),
        image: "demo:1".into(),
        state: "running".into(),
        status: "Up".into(),
        ports: String::new(),
        created: "1h ago".into(),
    };
    let mut overview = ContainerOverview {
        engine: ContainerEngine::Docker,
        privilege: ContainerPrivilege::CurrentUser,
        containers: vec![
            container("abcd11223344", "web"),
            container("efab55667788", "worker"),
        ],
        images: ["1", "2"]
            .map(|tag| shellune_core::monitor::ContainerImage {
                id: "sha256:9999".into(),
                repository: "demo".into(),
                tag: tag.into(),
                size: "7.8 MB".into(),
                created: "2 weeks ago".into(),
            })
            .into(),
        networks: vec![],
        volumes: vec![],
    };
    let runtime = ContainerRuntimeDetails {
        stats: MonitorModuleStatus::Available(vec![]),
        ..Default::default()
    };
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_monitor_ssh_connected_for_test();
            let st = v.monitor_state_mut_for_test(id);
            st.apply_containers_with_runtime((overview.clone(), runtime.clone()));
            st.paused = true;
            cx.notify();
        });
    });
    click(vcx, "monitor.tab.containers");
    redraw(vcx);
    let before = probes(vcx, &view);
    assert!(vcx.debug_bounds("monitor.ctr.remove").is_none());
    press_key(vcx, "down");
    redraw(vcx);
    assert!(
        vcx.debug_bounds("monitor.ctr.actions.abcd11223344")
            .is_some()
    );
    assert!(vcx.debug_bounds("monitor.ctr.forcestop").is_some());
    overview.containers.reverse();
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_containers_with_runtime((overview.clone(), runtime.clone()));
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(
        vcx.debug_bounds("monitor.ctr.actions.efab55667788")
            .is_none()
    );
    assert!(
        vcx.debug_bounds("monitor.ctr.actions.abcd11223344")
            .is_some()
    );
    // Two tags of one image are two rows: each is chosen and removed by its own name.
    click(vcx, "monitor.containers.sub.images");
    redraw(vcx);
    press_key(vcx, "down");
    press_key(vcx, "down");
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.monitor_state_mut_for_test(id)
                .apply_containers_with_runtime((overview.clone(), runtime.clone()));
            cx.notify();
        });
    });
    redraw(vcx);
    let (first, second) = (
        bounds_of(vcx, "monitor.img.demo:1"),
        bounds_of(vcx, "monitor.img.demo:2"),
    );
    assert!(second.top() - first.bottom() < px(1.0), "only one is open");
    click(vcx, "monitor.img.remove");
    redraw(vcx);
    vcx.update(|_, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        assert!(matches!(
            &st.pending_confirm,
            Some(crate::app::monitor::MonitorConfirm::ImageRemove { reference, .. })
                if reference == "demo:2"
        ));
    });
    click(vcx, "monitor.confirm.cancel");
    click(vcx, "monitor.containers.sub.containers");
    redraw(vcx);
    press_key(vcx, "down");
    press_key(vcx, "down");
    redraw(vcx);
    scroll_wholly_into_view(vcx, "monitor.containers.list", "monitor.ctr.remove");
    click(vcx, "monitor.ctr.remove");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    click(vcx, "monitor.containers.engine.podman");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_none());
    assert!(vcx.debug_bounds("monitor.ctr.row.abcd11223344").is_none());
    assert!(vcx.debug_bounds("monitor.paused.empty").is_some());
    assert!(vcx.debug_bounds("monitor.header.updated").is_none());
    vcx.update(|_, app| {
        let v = view.read(app);
        let st = v.monitor_state_for_test(id).expect("state");
        assert_eq!(st.engine_pref, ContainerEnginePreference::Podman);
        assert!(st.container_actions_for.is_none());
        assert!(st.container_overview.is_none());
        assert!(st.container_runtime.stats.data().is_none());
        assert!(st.pending_confirm.is_none());
        assert!(!st.container_action_busy);
    });
    assert_eq!(
        probes(vcx, &view),
        before,
        "switching engine respects pause"
    );
}

#[gpui::test]
async fn the_target_and_long_command_confirmations_fit_a_shared_dock(cx: &mut TestAppContext) {
    use crate::app::workbench::RightDockLayout;
    use shellune_core::monitor::ProcessSignal;

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    // The desktop opens the two panels stacked. Select the shared-column
    // arrangement through the same header action used in a real window.
    assert_eq!(
        vcx.update(|_, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::Stacked
    );
    click(vcx, "right_dock.layout.toggle");
    redraw(vcx);
    assert_eq!(
        vcx.update(|_, app| view.read(app).right_dock_layout_for_test()),
        RightDockLayout::SingleTabbed
    );
    assert!(vcx.debug_bounds("right_dock.tabs").is_some());
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_monitor_ssh_connected_for_test();
            let st = v.monitor_state_mut_for_test(id);
            st.select_tab(MonitorTab::Processes);
            let mut entry = process(1, "service-manager", Some(4.0));
            entry
                .command_line
                .push_str(&" --verbose-argument=1234567890".repeat(80));
            st.apply_processes(vec![entry.clone()]);
            st.confirm_process(&entry, ProcessAction::Signal(ProcessSignal::Kill), true);
            cx.notify();
        });
    });
    redraw(vcx);
    let panel = bounds_of(vcx, "monitor.side_panel");
    let target = bounds_of(vcx, "monitor.header.target");
    let cancel = bounds_of(vcx, "monitor.confirm.cancel");
    let proceed = bounds_of(vcx, "monitor.confirm.proceed");
    assert!(target.size.width > px(24.0) && target.right() <= panel.right());
    assert!(cancel.left() >= panel.left() && proceed.right() <= panel.right());
    assert!(
        cancel.bottom() <= panel.bottom() && proceed.bottom() <= panel.bottom(),
        "a long confirmation must leave both controls reachable: {cancel:?} {proceed:?} {panel:?}"
    );
    assert!(vcx.debug_bounds("monitor.confirm.sensitive").is_some());
    click(vcx, "monitor.confirm.cancel");
    assert!(!vcx.update(|_, app| view.read(app).monitor_pending_confirm_for_test(id)));
}

#[gpui::test]
async fn capped_services_can_be_filtered_and_privilege_changes_cancel_confirmation(
    cx: &mut TestAppContext,
) {
    use crate::app::monitor::MAX_PROCESS_ROWS;
    use shellune_core::monitor::{
        MonitorModuleStatus, ServiceManagerKind, ServiceState, SystemServiceEntry,
        SystemServiceOverview,
    };

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    toggle_monitor_from_bar(vcx);
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_monitor_ssh_connected_for_test();
            let state = v.monitor_state_mut_for_test(id);
            state.apply_services(MonitorModuleStatus::Available(SystemServiceOverview {
                manager: ServiceManagerKind::Systemd,
                services: (0..=MAX_PROCESS_ROWS)
                    .map(|index| SystemServiceEntry {
                        name: format!("service-{index}.service"),
                        state: if index == MAX_PROCESS_ROWS {
                            ServiceState::Failed
                        } else {
                            ServiceState::Active
                        },
                        sub_state: String::new(),
                        load_state: None,
                        description: String::new(),
                        pid: None,
                    })
                    .collect(),
            }));
            cx.notify();
        });
    });
    click(vcx, "monitor.tab.services");
    redraw(vcx);
    let row = bounds_of(vcx, "monitor.service.0");
    for (tab, header) in [
        ("processes", "monitor.processes.header"),
        ("ports", "monitor.ports.header"),
        ("services", "monitor.services.header"),
    ] {
        if tab == "ports" {
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    let st = v.monitor_state_mut_for_test(id);
                    st.apply_ports(MonitorModuleStatus::Available(vec![
                        shellune_core::monitor::NetworkPortEntry {
                            protocol: shellune_core::monitor::SocketProtocol::Tcp,
                            local_address: "::1".into(),
                            local_port: 80,
                            peer_address: None,
                            peer_port: None,
                            state: String::new(),
                            pid: None,
                            process_name: None,
                        },
                    ]));
                    cx.notify();
                });
            });
        }
        click(vcx, &format!("monitor.tab.{tab}"));
        redraw(vcx);
        let heading = bounds_of(vcx, header);
        assert_eq!(
            heading.left(),
            row.left(),
            "{tab}: the heading is over its rows"
        );
        assert_eq!(heading.size.width, row.size.width, "{tab}");
    }
    assert!(vcx.debug_bounds("monitor.services.cap").is_some());
    click(vcx, "monitor.services.filter.failed");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.services.cap").is_none());
    assert!(vcx.debug_bounds("monitor.service.1").is_none());
    click(vcx, "monitor.service.start.0");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    click(vcx, "monitor.services.priv.sudo");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_none());
    click(vcx, "monitor.service.start.0");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm.privilege").is_some());
    click(vcx, "monitor.confirm.cancel");
    assert!(vcx.update(|_, app| {
        view.read(app)
            .monitor_service_action_log_for_test()
            .is_empty()
    }));
}

/// The bar is silent until the processor or the memory of the current sample reaches the
/// monitor's highest level, names only what is high, and is silent again after it.
/// The session is sampled all along, and not once the setting is off (R2).
#[gpui::test]
async fn the_terminal_bar_names_only_what_is_high_and_keeps_sampling_while_silent(
    cx: &mut TestAppContext,
) {
    use crate::app::monitor::MonitorFailure;
    let (view, cx) = monitor_window(cx, design_window(), Locale::English);
    let id = local_tab(cx, &view);
    let now = shellune_core::monitor::now_unix_ms();
    let change = |cx: &mut VisualTestContext,
                  edit: &dyn Fn(&mut crate::app::monitor::SessionMonitorState)| {
        cx.update(|_, app| {
            view.update(app, |view, cx| {
                edit(view.monitor_state_mut_for_test(id));
                cx.notify();
            })
        });
        redraw(cx);
    };
    let sample = |cpu: Option<f32>, memory: Option<f32>, at: u64| {
        let mut sample = snapshot(at);
        sample.cpu_percent = cpu;
        sample.memory = sample.memory.zip(memory).map(|(mut usage, percent)| {
            usage.usage_percent = percent;
            usage
        });
        sample
    };
    // What the bar draws, by the parts of its reading.
    let drawn = |cx: &mut VisualTestContext| {
        [
            "terminal.bar.telemetry_pill",
            "terminal.bar.cpu",
            "terminal.bar.memory",
        ]
        .map(|part| cx.debug_bounds(part).is_some())
    };
    const SILENT: [bool; 3] = [false; 3];

    // No sample yet, then every reading under the level, then samples without a value.
    assert_eq!(drawn(cx), SILENT);
    for (cpu, memory) in [
        (Some(12.5), Some(50.0)),
        (Some(89.9), Some(89.9)),
        (None, None),
        (Some(f32::NAN), None),
    ] {
        change(cx, &|s| s.apply_resource_snapshot(sample(cpu, memory, now)));
        assert_eq!(drawn(cx), SILENT, "{cpu:?} {memory:?}");
    }

    // Silent is not idle: the timer runs and the next sample is taken.
    let timer = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).monitor_poll_timer_session_for_test())
    };
    let probes = |cx: &mut VisualTestContext| {
        cx.update(|_, app| view.read(app).monitor_probe_count_for_test())
    };
    let next_sample = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(70));
        cx.run_until_parked();
    };
    assert_eq!(timer(cx), Some(id));
    let before = probes(cx);
    next_sample(cx);
    assert!(probes(cx) > before, "sampled while nothing is shown");

    // Each reading on its own, both together, and silence once they recover.
    for (cpu, memory, want) in [
        (Some(90.0), Some(89.9), [true, true, false]),
        (Some(12.5), Some(90.0), [true, false, true]),
        (Some(97.0), Some(93.0), [true, true, true]),
        (Some(89.9), Some(89.9), SILENT),
    ] {
        change(cx, &|s| s.apply_resource_snapshot(sample(cpu, memory, now)));
        assert_eq!(drawn(cx), want, "{cpu:?} {memory:?}");
    }

    // Paused, failing and stale samples are the panel's business.
    let high = |s: &mut crate::app::monitor::SessionMonitorState, at| {
        s.apply_resource_snapshot(sample(Some(97.0), Some(93.0), at));
    };
    change(cx, &|s| high(s, now));
    change(cx, &|s| s.toggle_paused());
    assert_eq!(drawn(cx), SILENT, "paused");
    change(cx, &|s| {
        s.toggle_paused();
        s.apply_failure_for_tab(
            MonitorTab::Resources,
            MonitorFailure::Transient("timeout".into()),
            now,
        );
    });
    assert_eq!(drawn(cx), SILENT, "failing");
    change(cx, &|s| high(s, now - 180_000));
    assert_eq!(drawn(cx), SILENT, "stale");
    change(cx, &|s| s.begin_restart(now));
    assert_eq!(drawn(cx), SILENT, "restarting");

    // One press opens the monitor, which then says it instead of the bar.
    change(cx, &|s| high(s, now));
    assert_eq!(drawn(cx), [true; 3]);
    click(cx, "terminal.bar.telemetry_pill");
    redraw(cx);
    assert!(monitor_open(cx, &view));
    assert_eq!(drawn(cx), SILENT, "the monitor is open");
    click(cx, "session.monitor");
    redraw(cx);
    assert!(!monitor_open(cx, &view));

    // With the setting off nothing is shown and nothing is sampled.
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.set_monitor_status_pill_for_test(false, cx);
        });
    });
    change(cx, &|s| high(s, now));
    assert_eq!(drawn(cx), SILENT, "switched off");
    assert_eq!(timer(cx), None);
    let before = probes(cx);
    next_sample(cx);
    assert_eq!(probes(cx), before, "switched off, nothing is sampled");
}

#[gpui::test]
async fn port_search_and_paging_keep_the_same_socket_between_surfaces(cx: &mut TestAppContext) {
    use crate::app::monitor::PortScope;
    use shellune_core::monitor::{MonitorModuleStatus, NetworkPortEntry, SocketProtocol};

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let id = live_remote(vcx, &view);
    show_remote_terminal(vcx, &view, id);
    toggle_monitor_from_bar(vcx);
    let ports = (0..4096)
        .map(|n| NetworkPortEntry {
            protocol: if n % 2 == 0 {
                SocketProtocol::Tcp
            } else {
                SocketProtocol::Udp6
            },
            local_address: if n % 2 == 0 {
                "127.0.0.1".into()
            } else {
                "::".into()
            },
            local_port: 10000 + n,
            peer_address: None,
            peer_port: None,
            state: if n % 2 == 0 {
                "LISTEN".into()
            } else {
                "UNCONN".into()
            },
            pid: Some(u32::from(n) + 25000),
            process_name: Some("worker".into()),
        })
        .collect();
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_monitor_ssh_connected_for_test();
            let st = v.monitor_state_mut_for_test(id);
            st.apply_ports(MonitorModuleStatus::Available(ports));
            st.paused = true;
            cx.notify();
        });
    });
    click(vcx, "monitor.tab.ports");
    redraw(vcx);
    let list_width = bounds_of(vcx, "monitor.ports.list").size.width;
    assert_eq!(bounds_of(vcx, "monitor.port.0").size.width, list_width);
    assert_eq!(bounds_of(vcx, "monitor.port.1").size.width, list_width);
    assert!(vcx.debug_bounds("monitor.port.copy.0").is_some());
    assert!(vcx.debug_bounds("monitor.port.copy.4095").is_none());
    assert!(vcx.debug_bounds("monitor.port.forward.0").is_some());
    assert!(vcx.debug_bounds("monitor.port.forward.1").is_none());

    click(vcx, "monitor.ports.scope.all");
    press_key(vcx, "end");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.copy.4095").is_some());
    assert!(vcx.debug_bounds("monitor.port.copy.0").is_none());
    click(vcx, "monitor.port.copy.4095");
    assert_eq!(
        vcx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
        Some("[::]:14095".into())
    );
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.copy.4095").is_some());
    assert_eq!(
        bounds_of(vcx, "monitor.port.4095").size.width,
        bounds_of(vcx, "monitor.ports.list").size.width
    );
    click(vcx, "monitor.fullscreen.dock");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.copy.4095").is_some());

    click(vcx, "monitor.ports.scope.udp");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.copy.0").is_some());
    assert!(vcx.debug_bounds("monitor.port.forward.0").is_none());
    press_key(
        vcx,
        &format!("{}-f", Platform::current().keystroke_modifier()),
    );
    vcx.simulate_input("WORKER 29095 :14095");
    vcx.run_until_parked();
    redraw(vcx);
    vcx.update(|_, app| {
        let st = view
            .read(app)
            .monitor_state_for_test(id)
            .expect("monitor state");
        assert_eq!(st.port_list.len(), 1);
        assert_eq!(st.port_at(0).expect("last UDP port").local_port, 14095);
    });
    click(vcx, "monitor.ports.scope.tcp");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.port.copy.0").is_none());
    click(vcx, "monitor.ports.reset");
    redraw(vcx);
    vcx.update(|_, app| {
        let st = view
            .read(app)
            .monitor_state_for_test(id)
            .expect("monitor state");
        assert_eq!(st.port_list.len(), 4096);
        assert_eq!(st.port_list.scope(), PortScope::All);
        assert_eq!(st.port_list.query(), "");
    });
    assert!(vcx.debug_bounds("monitor.port.forward.0").is_some());
}
