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

/// Monitor is a Tools entry for SSH and local terminal tabs and absent for serial; it
/// opens with its own header and never as a segment of the AI/Notes header (R1).
#[gpui::test]
async fn monitor_is_a_tools_entry_for_ssh_and_local_tabs_only(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);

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

    // The AI/Notes header never offers Monitor, even where Monitor is available.
    vcx.dispatch_action(crate::app::keymap::AiTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(vcx.update(|_window, app| view.read(app).ai_side_panel_open_for_test()));
    assert!(vcx.debug_bounds("side_panel.segmented").is_some());
    assert!(vcx.debug_bounds("side.switch_monitor").is_none());
    assert!(vcx.debug_bounds("side.segment.monitor").is_none());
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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
    click(vcx, "session.sidebar");
    redraw(vcx);
    assert!(!ai_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar");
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
    click(vcx, "ai.side.switch_notes");
    redraw(vcx);
    assert!(notes_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar");
    redraw(vcx);
    assert!(!notes_open(vcx));
    assert!(monitor_open(vcx, &view));
    click(vcx, "session.sidebar");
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::Chinese, Zoom::Regular);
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

/// The monitor fits the smallest and regular windows (both docked and full-screen) in both
/// languages and text-size extremes, with every sub-tab and two-column layout verified (R3, R6, R8, R9).
#[gpui::test]
async fn the_monitor_fits_every_window_language_and_text_size(cx: &mut TestAppContext) {
    let corners = [
        (narrow_window(), Locale::Chinese, Zoom::Comfortable),
        (narrow_window(), Locale::English, Zoom::Comfortable),
        (size(px(1120.0), px(720.0)), Locale::English, Zoom::Regular),
        (size(px(1120.0), px(720.0)), Locale::Chinese, Zoom::Compact),
    ];
    for (window, locale, zoom) in corners {
        {
            let (view, vcx) = monitor_window(cx, window, locale, zoom);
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
                if tab == "monitor.tab.resources" {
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

            // Full-screen monitor layout: 2 columns on wide, 1 column on narrow, cmdline only on wide.
            click(vcx, "monitor.tab.resources");
            click(vcx, "monitor.side.expand");
            redraw(vcx);
            let sheet = bounds_of(vcx, "monitor.fullscreen.sheet");
            assert_fits_inside(sheet, viewport, &what);
            let wide = window != narrow_window();
            let cpu = bounds_of(vcx, "monitor.card.cpu");
            let memory = bounds_of(vcx, "monitor.card.memory");
            let disk = bounds_of(vcx, "monitor.card.disk");
            let network = bounds_of(vcx, "monitor.card.network");
            let host = bounds_of(vcx, "monitor.host");
            if wide {
                assert_eq!(cpu.top(), memory.top(), "{what}");
                assert!(cpu.right() < memory.left(), "{what}");
                assert_eq!(disk.top(), network.top(), "{what}");
            } else {
                assert!(cpu.bottom() <= memory.top(), "{what}");
                assert!(disk.bottom() <= network.top(), "{what}");
            }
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
            assert_eq!(
                vcx.debug_bounds("monitor.process.4.command").is_some(),
                wide,
                "{what}: the command line has a column only where there is room"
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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

    // 1) Monitor layered Escape across wide (docks beside terminal) and narrow (closes panel).
    for window in [design_window(), narrow_window()] {
        {
            let (view, vcx) = monitor_window(cx, window, Locale::English, Zoom::Regular);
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
            assert!(
                !vcx.update(|_window, app| view.read(app).monitor_pending_confirm_for_test(id))
            );
            assert_eq!(dropdown(vcx), Some(MonitorDropdown::Interval));
            assert!(fullscreen(vcx, &view));
            escape(vcx);
            assert_eq!(dropdown(vcx), None);
            assert!(fullscreen(vcx, &view));
            escape(vcx);
            assert!(!fullscreen(vcx, &view));
            assert_eq!(destination_of(&view, vcx), Destination::LocalShells);
            assert_eq!(monitor_open(vcx, &view), window == design_window());
            assert!(terminal_has_keys(vcx, &view, id), "{window:?}");
        }
        close_test_windows(cx);
    }

    // 2) Full-screen AI (composition & selection guard + draft preservation) and Notes (unsaved draft guard).
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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

    // Round to the first stops: ask the AI, then dock back.
    press_key(vcx, "tab");
    redraw(vcx);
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
}

/// Where the containers need more rights, both ways on - Retry and sudo - are reached with
/// Tab, and Enter or Space presses sudo (R9).
#[gpui::test]
async fn the_sudo_offer_is_pressed_from_the_keyboard(cx: &mut TestAppContext) {
    use shellune_core::monitor::{ContainerEngine, ContainerPrivilege};

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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

/// Every heading of the process table is whole, with its sort arrow where it sorts: beside
/// the terminal at key panel widths, instead of the terminal in a narrow window, and in
/// full screen, in both languages and text-size extremes (R7, R8, R9).
#[gpui::test]
async fn the_process_headings_are_never_cut_even_with_the_sort_arrow(cx: &mut TestAppContext) {
    use crate::app::copy::monitor_ux::{SORT_CPU, monitor_ux_for};

    let mut cut = Vec::new();
    let corners = [
        (Locale::English, Zoom::Regular),
        (Locale::English, Zoom::Comfortable),
        (Locale::Chinese, Zoom::Comfortable),
        (Locale::Chinese, Zoom::Compact),
    ];
    for (locale, zoom) in corners {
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
        for window in [
            narrow_window(),
            design_window(),
            size(px(1600.0), px(900.0)),
        ] {
            {
                let (view, vcx) = monitor_window(cx, window, locale, zoom);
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
                                "{locale:?} {zoom:?} {window:?} {place}: {text:?} needs {needed}, \
                                 has {}",
                                cell.size.width
                            ));
                        }
                    }
                    seen
                };
                let docked =
                    vcx.update(|_w, app| view.read(app).side_panel_dock_capable_for_test());
                if docked {
                    for width in [300, 380, 460, 620, 900] {
                        vcx.update(|_window, app| {
                            view.update(app, |v, cx| {
                                v.set_side_panel_width_for_test(width as f32, cx)
                            });
                        });
                        redraw(vcx);
                        assert!(check(vcx, &format!("panel {width}")) >= 4);
                    }
                } else {
                    assert!(check(vcx, "instead of the terminal") >= 4);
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
/// hover crosshair + tooltip) and bottom-bar live telemetry pill visibility/folding/polling
/// gates (R8).
#[gpui::test]
async fn interactive_charts_windows_hover_gaps_and_telemetry_pill(cx: &mut TestAppContext) {
    // Start narrow -> medium -> wide so each telemetry pill breakpoint is verified cleanly
    // before wider-only selectors have ever been drawn into either GPUI frame buffer.
    let (view, vcx) = monitor_window(
        cx,
        size(px(560.0), px(640.0)),
        Locale::English,
        Zoom::Regular,
    );
    let local = local_tab(vcx, &view);

    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(local);
            let mut s1 = snapshot(100_000);
            s1.cpu_percent = Some(22.0);
            let mut s2 = snapshot(200_000);
            s2.cpu_percent = Some(48.0);
            let mut s3 = snapshot(450_000);
            s3.cpu_percent = Some(82.5);
            st.apply_resource_snapshot(s1);
            st.sampler.record_gap(150_000);
            st.apply_resource_snapshot(s2);
            st.apply_resource_snapshot(s3);
            cx.notify();
        });
    });
    redraw(vcx);
    assert!(
        !vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()),
        "hidden telemetry pill on narrow viewport must not activate background polling"
    );
    assert!(
        vcx.debug_bounds("terminal.bar.telemetry_pill").is_none(),
        "narrow width hides the telemetry pill to protect core controls"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        None,
        "hidden telemetry pill schedules no background polling timer"
    );

    // Medium width shows CPU/MEM pill while folding secondary network rates, and restarts
    // background polling automatically once the pill fits again.
    vcx.simulate_resize(size(px(760.0), px(720.0)));
    vcx.run_until_parked();
    redraw(vcx);
    vcx.run_until_parked();
    assert!(vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));
    assert!(vcx.debug_bounds("terminal.bar.telemetry_pill").is_some());
    assert!(
        vcx.debug_bounds("terminal.bar.telemetry_pill.net")
            .is_none(),
        "medium width folds network rate out of the telemetry pill"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(local),
        "widening from narrow to medium restarts background telemetry polling"
    );

    // Wide width displays full CPU/MEM/NET telemetry pill with polling active.
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.run_until_parked();
    redraw(vcx);
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("terminal.bar.telemetry_pill").is_some(),
        "telemetry pill renders in the unified bottom bar when Monitor is closed"
    );
    assert!(
        vcx.debug_bounds("terminal.bar.telemetry_pill.net")
            .is_some(),
        "wide terminal includes network rates inside the telemetry pill"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(local),
        "wide terminal keeps background telemetry polling active"
    );

    // Shrinking back to narrow stops background polling immediately; widening again restarts it.
    vcx.simulate_resize(size(px(560.0), px(640.0)));
    vcx.run_until_parked();
    redraw(vcx);
    vcx.run_until_parked();
    assert!(
        !vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()),
        "shrinking back to narrow hides the telemetry pill again"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        None,
        "shrinking back to narrow stops background telemetry polling"
    );
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.run_until_parked();
    redraw(vcx);
    vcx.run_until_parked();
    assert!(vcx.update(|_w, app| view.read(app).monitor_telemetry_pill_active_for_test()));
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(local),
        "widening back from narrow restarts background telemetry polling"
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
    assert!(vcx.debug_bounds("monitor.window.bar").is_some());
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
    click(vcx, "monitor.window.5m");
    redraw(vcx);
    let len_5m = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(local)
            .expect("state")
            .cpu_series()
            .len()
    });
    click(vcx, "monitor.window.15m");
    redraw(vcx);
    let series_15m = vcx.update(|_w, app| {
        view.read(app)
            .monitor_state_for_test(local)
            .expect("state")
            .cpu_series()
    });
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

    let (view, vcx) = monitor_window(
        cx,
        size(px(1440.0), px(900.0)),
        Locale::English,
        Zoom::Regular,
    );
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

    // Expand per-core CPU bars and verify Disk I/O card renders.
    click(vcx, "monitor.cpu.cores.toggle");
    redraw(vcx);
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
/// auto-sending (keeping Monitor visible on wide screens and background-polling on narrow
/// screens); Disk mount -> Open in SFTP opens SFTP at that remote path; SSH Container &
/// Listening Port -> Forward Port prefills Forwards drawer (hidden on local sessions).
#[gpui::test]
async fn cross_module_linkage_ai_keepalive_sftp_mount_and_ssh_port_forwarding(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege, NetworkPortEntry,
        SocketProtocol,
    };

    let (view, vcx) = monitor_window(
        cx,
        size(px(1440.0), px(900.0)),
        Locale::English,
        Zoom::Regular,
    );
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
    click(vcx, "session.sidebar");
    redraw(vcx);

    // 2) Disk mount -> Open in SFTP opens SFTP directly at `/var`.
    sftp_remote.0.lock().expect("lock").sent.clear();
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

    // 5) Narrow screen Monitor -> Ask AI keeps background sampling active even with pill off.
    vcx.simulate_resize(size(px(780.0), px(720.0)));
    vcx.run_until_parked();
    vcx.update(|_w, app| {
        view.update(app, |v, cx| v.set_monitor_status_pill_for_test(false, cx));
    });
    redraw(vcx);
    click(vcx, "monitor.diagnose_ai");
    redraw(vcx);
    assert!(
        vcx.update(|_w, app| view
            .read(app)
            .monitor_background_keepalive_active_for_test()),
        "narrow screen Monitor -> Ask AI keeps background sampling alive"
    );
    assert_eq!(
        vcx.update(|_w, app| view.read(app).monitor_poll_timer_session_for_test()),
        Some(ssh),
        "poll timer remains active while reading AI on narrow screen"
    );

    // 6) Local session in a clean window never renders SSH-only Open in SFTP or Forward Port.
    let (local_view, lvcx) = monitor_window(
        cx,
        size(px(1440.0), px(900.0)),
        Locale::English,
        Zoom::Regular,
    );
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
        lvcx.debug_bounds("monitor.disk.open_sftp").is_none(),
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
/// actions with post-action refresh & permission diagnostics, and Containers collapses
/// its narrow-dock header to <= 2 rows.
#[gpui::test]
async fn t6_monitor_services_confirmed_lifecycle_permission_diagnostics_and_compact_containers_header(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege, MonitorError,
        MonitorModuleStatus, ServiceAction, ServiceManagerKind, ServicePrivilege, ServiceState,
        SystemServiceEntry, SystemServiceOverview,
    };

    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
    let id = local_tab(vcx, &view);
    toggle_monitor_from_bar(vcx);

    // Seed Services + Containers state and switch to narrow dock width.
    vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.set_side_panel_width_for_test(1.0, cx);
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

    // 1. Containers narrow-dock header fits cleanly in <= 2 non-wrapping rows.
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
        "compact Containers header must stay compact in narrow docks without crushing the filter: {header_bounds:?}"
    );

    // 2. Services lifecycle action requires explicit confirmation, executes on confirm,
    // triggers post-action probe refresh, and surfaces permission diagnostics on failure.
    click(vcx, "monitor.tab.services");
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
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English, Zoom::Regular);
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

/// R1 & R8 (T6-A2 regression): Monitor Containers header fits cleanly inside a 300px SSH
/// right-dock across EN/ZH and Regular/Comfortable zoom without clipping the sudo toggle
/// or crushing the inline filter field below 96px.
#[gpui::test]
async fn t6_a2_monitor_containers_header_fits_narrow_300px_ssh_dock_across_locales_and_zoom(
    cx: &mut TestAppContext,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerInfo, ContainerOverview, ContainerPrivilege,
    };

    let cases = [
        (Locale::English, Zoom::Regular),
        (Locale::English, Zoom::Comfortable),
        (Locale::Chinese, Zoom::Regular),
        (Locale::Chinese, Zoom::Comfortable),
    ];

    for (locale, zoom) in cases {
        let (view, vcx) = monitor_window(cx, design_window(), locale, zoom);
        let id = live_remote(vcx, &view);
        toggle_monitor_from_bar(vcx);

        vcx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.set_monitor_ssh_connected_for_test();
                // Clamps to SIDE_PANEL_MIN_WIDTH (300px).
                v.set_side_panel_width_for_test(1.0, cx);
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
            "({locale:?}, {zoom:?}): Podman chip must stay inside header right edge: podman={podman:?}, header={header:?}"
        );
        assert!(
            sudo.right() <= header.right() + px(1.0),
            "({locale:?}, {zoom:?}): SSH sudo toggle must not clip past narrow right dock: sudo={sudo:?}, header={header:?}"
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
                "({locale:?}, {zoom:?}): sub-tab {sel} must not overflow header: tab={tab_bounds:?}, header={header:?}"
            );
        }
        assert!(
            filter.size.width >= px(96.0) && filter.right() <= header.right() + px(1.0),
            "({locale:?}, {zoom:?}): Containers filter must stay usable (>=96px) and inside header: filter={filter:?}, header={header:?}"
        );
    }
}
