//! The monitor: the bottom bar and the actions that need the same target twice.

use super::*;
use crate::app::monitor::{MonitorTab, changed_card_height};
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

fn probes(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> usize {
    vcx.update(|_window, app| view.read(app).monitor_probe_count_for_test())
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
    for (case, updates) in [
        ("the process ended", vec![vec![]]),
        (
            "another command took the pid",
            vec![vec![different_command]],
        ),
        ("another user took the pid", vec![vec![different_user]]),
        (
            "it ended and the pid came back",
            vec![vec![], vec![process(4242, "worker", Some(6.0))]],
        ),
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
                    state.confirm_target_current(state.pending_confirm.as_ref().expect("pending")),
                    "{case}: a fresh sample of the same process keeps the question"
                );
                for sample in updates {
                    state.apply_processes(sample);
                }
                assert!(
                    !state.confirm_target_current(state.pending_confirm.as_ref().expect("pending")),
                    "{case}"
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
            assert!(state.pending_confirm.is_none(), "{case}");
            assert_eq!(
                state.process_notice.as_ref().map(|(tone, _)| *tone),
                Some(crate::app::theme::Tone::Warning),
                "{case}"
            );
            assert_eq!(v.monitor_process_action_count_for_test(), 0, "{case}");
        });
    }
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
    for from in ["the details", "the menu", "the menu key"] {
        match from {
            "the details" => click(vcx, "monitor.img.remove"),
            _ => {
                if from == "the menu" {
                    right_click(vcx, "monitor.img.demo:2");
                } else {
                    press_key(vcx, "shift-f10");
                }
                redraw(vcx);
                click(vcx, "monitor.menu.remove");
            }
        }
        redraw(vcx);
        vcx.update(|_, app| {
            let st = view.read(app).monitor_state_for_test(id).expect("state");
            assert!(
                matches!(
                    &st.pending_confirm,
                    Some(crate::app::monitor::MonitorConfirm::ImageRemove { id, reference, .. })
                        if reference == "demo:2" && id == "sha256:9999"
                ),
                "{from}"
            );
        });
        click(vcx, "monitor.confirm.cancel");
        redraw(vcx);
    }
    click(vcx, "monitor.containers.sub.containers");
    redraw(vcx);
    press_key(vcx, "down");
    press_key(vcx, "down");
    redraw(vcx);
    // Asking and thinking better of it leave the container chosen, whether the question
    // comes from the details or from the menu of the row, which asks the same one.
    let asked = |vcx: &mut VisualTestContext| {
        vcx.update(|_, app| {
            let st = view.read(app).monitor_state_for_test(id).expect("state");
            assert!(!st.container_action_busy, "nothing runs unasked");
            assert_eq!(st.container_actions_for.as_deref(), Some("abcd11223344"));
            st.pending_confirm.clone()
        })
    };
    let remove = Some(crate::app::monitor::MonitorConfirm::ContainerAction {
        engine: ContainerEngine::Docker,
        privilege: ContainerPrivilege::CurrentUser,
        action: shellune_ssh::monitor::ContainerAction::Remove,
        id: "abcd11223344".into(),
        name: "web".into(),
    });
    for menu in [true, false] {
        if menu {
            right_click(vcx, "monitor.ctr.row.abcd11223344");
            redraw(vcx);
            click(vcx, "monitor.menu.remove");
        } else {
            scroll_wholly_into_view(vcx, "monitor.containers.list", "monitor.ctr.remove");
            click(vcx, "monitor.ctr.remove");
        }
        redraw(vcx);
        assert!(vcx.debug_bounds("monitor.confirm").is_some());
        assert_eq!(asked(vcx), remove, "from the menu: {menu}");
        click(vcx, "monitor.confirm.cancel");
        redraw(vcx);
        assert_eq!(asked(vcx), None, "from the menu: {menu}");
    }
    scroll_wholly_into_view(vcx, "monitor.containers.list", "monitor.ctr.remove");
    click(vcx, "monitor.ctr.remove");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    click(vcx, "monitor.containers.target");
    redraw(vcx);
    click(vcx, "monitor.containers.engine.podman");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_none());
    assert!(vcx.debug_bounds("monitor.ctr.row.abcd11223344").is_none());
    assert!(
        vcx.debug_bounds("monitor.containers.controls").is_none(),
        "the menu closed with the choice"
    );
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

    // A remote host has the most controls beside its tables.
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.engine_pref = ContainerEnginePreference::Auto;
            st.privilege = ContainerPrivilege::Sudo;
            overview.privilege = ContainerPrivilege::Sudo;
            st.apply_containers_with_runtime((overview, runtime));
            st.apply_processes(vec![process(1, "worker", Some(1.0))]);
            st.apply_ports(MonitorModuleStatus::Available(vec![
                shellune_core::monitor::NetworkPortEntry {
                    protocol: shellune_core::monitor::SocketProtocol::Tcp,
                    local_address: "127.0.0.1".into(),
                    local_port: 80,
                    peer_address: None,
                    peer_port: None,
                    state: "LISTEN".into(),
                    pid: Some(7),
                    process_name: None,
                },
            ]));
            st.apply_services(MonitorModuleStatus::Available(
                shellune_core::monitor::SystemServiceOverview {
                    manager: shellune_core::monitor::ServiceManagerKind::Systemd,
                    services: vec![shellune_core::monitor::SystemServiceEntry {
                        name: "a.service".into(),
                        state: shellune_core::monitor::ServiceState::Failed,
                        sub_state: String::new(),
                        load_state: None,
                        description: String::new(),
                        pid: None,
                    }],
                },
            ));
            v.open_fullscreen_destination(Destination::Monitor, cx);
        });
    });
    redraw(vcx);
    assert!(fullscreen(vcx, &view));
    the_toolbars_stand_on_one_line(vcx, &view, id, true);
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

fn escape(vcx: &mut VisualTestContext) {
    press_key(vcx, "escape");
    redraw(vcx);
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

    // The menu of a row holds the keys, gives them back to the list, asks what the details
    // ask, and is gone with the process it was opened for.
    let menu_drawn = |vcx: &mut VisualTestContext| {
        redraw(vcx);
        vcx.debug_bounds("monitor.menu.copy_pid").is_some()
    };
    change(vcx, &|st| st.selected_pid = None);
    right_click(vcx, "monitor.process.1");
    assert!(menu_drawn(vcx));
    for key in ["x", "tab", "down"] {
        press_key(vcx, key);
    }
    assert!(menu_drawn(vcx), "Tab stays in the menu");
    escape(vcx);
    assert!(!menu_drawn(vcx));
    kept(vcx, "the menu closed");
    press_key(vcx, "shift-f10");
    assert!(menu_drawn(vcx), "the chosen row's menu, from the keyboard");
    let dangerous = if cfg!(target_os = "windows") {
        "monitor.menu.end"
    } else {
        "monitor.menu.sig.kill"
    };
    click(vcx, dangerous);
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    let ran = vcx.update(|_, app| view.read(app).monitor_process_action_count_for_test());
    assert_eq!(ran, 0, "the menu does not skip the question");
    escape(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_none());
    right_click(vcx, "monitor.process.1");
    assert!(menu_drawn(vcx));
    change(vcx, &|st| {
        let mut other = rows(&[1, 3]);
        other[0].command_line = "/usr/bin/other".to_owned();
        st.apply_processes(other);
    });
    assert!(!menu_drawn(vcx), "the number belongs to another process");
    kept(vcx, "the menu went with its process");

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
    right_click(vcx, "monitor.port.0");
    redraw(vcx);
    click(vcx, "monitor.menu.copy_endpoint");
    kept(vcx, "the address was copied from the menu");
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
    right_click(vcx, "monitor.service.0");
    redraw(vcx);
    // The marked command cannot run while another one does. It keeps the mark, and Enter
    // does not take the next command that can.
    change(vcx, &|st| st.service_action_busy = true);
    press_key(vcx, "enter");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.menu.stop").is_some());
    change(vcx, &|st| st.service_action_busy = false);
    press_key(vcx, "enter");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    escape(vcx);
    right_click(vcx, "monitor.service.0");
    redraw(vcx);
    click(vcx, "monitor.menu.stop");
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.confirm").is_some());
    escape(vcx);
    click(vcx, "monitor.service.stop.0");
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

fn fullscreen(vcx: &mut VisualTestContext, view: &Entity<ShelluneView>) -> bool {
    vcx.update(|_window, app| view.read(app).monitor_fullscreen_for_test())
}

/// The full screen is reached and worked from the keyboard: the palette opens it, Tab
/// walks its controls, Enter presses them, and the user's own shortcut goes back (R8, R9).
#[gpui::test]
async fn the_full_screen_monitor_works_from_the_keyboard(cx: &mut TestAppContext) {
    let (view, vcx) = monitor_window(cx, design_window(), Locale::English);
    let small = size(px(720.0), px(480.0));
    vcx.simulate_resize(small);
    let small_title = title_in_page(vcx);
    vcx.simulate_resize(design_window());
    let title = title_in_page(vcx);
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
    let record = serial_record("bench", "/dev/ttyFAKE0");
    let serial = vcx.update(|_window, app| {
        view.update(app, |v, cx| {
            v.attach_scripted_serial_for_test(
                &record,
                link,
                "/dev/ttyFAKE0",
                "115200 8N1",
                false,
                cx,
            )
        })
    });
    vcx.run_until_parked();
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
    assert_eq!(
        title_in_page(vcx),
        title,
        "the title stands where the hosts' does"
    );
    vcx.simulate_resize(small);
    assert_eq!(
        title_in_page(vcx),
        small_title,
        "also in the smallest window"
    );
    vcx.simulate_resize(design_window());
    redraw(vcx);
    let details = ["cpu", "memory", "disk", "network"]
        .map(|id| -> &'static str { format!("monitor.chart.{id}").leak() });
    let enter = |vcx: &mut VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").expect("a key");
        vcx.simulate_event(gpui::KeyUpEvent { keystroke });
        vcx.run_until_parked();
        redraw(vcx);
    };
    the_page_shows_every_trend_and_no_large_gap(vcx, &view, id);
    // The page opens on the four values, the figure and the trend of each, what is wrong
    // with them and the host's facts. The rest is one press away, by pointer or by keyboard.
    let strained = |vcx: &mut VisualTestContext| {
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                let mut full = snapshot(shellune_core::monitor::now_unix_ms());
                full.cpu_percent = Some(96.0);
                for disk in &mut full.disks {
                    disk.usage_percent = 95.0;
                }
                full.disks[0].mount_point = "/data".to_owned();
                v.monitor_state_mut_for_test(id)
                    .apply_resource_snapshot(full);
                cx.notify();
            });
        });
        redraw(vcx);
    };
    let only_the_values = |vcx: &mut VisualTestContext, place: &str| {
        for detail in details {
            assert!(vcx.debug_bounds(detail).is_none(), "{detail}, {place}");
        }
        for shown in [
            "monitor.section.cpu.value",
            "monitor.section.memory.value",
            "monitor.section.disk.value",
            "monitor.section.network.value",
            "monitor.section.cpu.brief",
            "monitor.section.memory.brief",
            "monitor.section.disk.brief",
            "monitor.section.cpu.trend",
            "monitor.section.memory.trend",
            "monitor.section.disk.trend",
            "monitor.section.network.trend",
            "monitor.section.cpu.high",
            "monitor.disk.low",
            "monitor.disk.other_high",
            "monitor.host.details",
        ] {
            assert!(vcx.debug_bounds(shown).is_some(), "{shown}, {place}");
        }
    };
    strained(vcx);
    only_the_values(vcx, "full screen");
    // The warning stands on the card's own button, and does not press it.
    for (by_key, mount) in [(false, "/data"), (true, "/")] {
        if by_key {
            enter(vcx);
        } else {
            click(vcx, "monitor.disk.other_high");
            redraw(vcx);
        }
        assert_eq!(
            vcx.update(|_, app| view
                .read(app)
                .monitor_state_for_test(id)
                .and_then(|st| st.selected_disk_mount.clone()))
                .as_deref(),
            Some(mount)
        );
        only_the_values(vcx, mount);
    }
    for (section, detail) in ["cpu", "memory", "disk", "network"].iter().zip(details) {
        let head: &'static str = format!("monitor.section.{section}").leak();
        click(vcx, head);
        redraw(vcx);
        assert!(vcx.debug_bounds(detail).is_some(), "{detail}, open");
        // The press left the keyboard on the section, which folds it and unfolds it again.
        enter(vcx);
        assert!(vcx.debug_bounds(detail).is_none(), "{detail}, folded");
        enter(vcx);
        assert!(vcx.debug_bounds(detail).is_some(), "{detail}, by keyboard");
        enter(vcx);
    }
    only_the_values(vcx, "folded again");
    click(vcx, "monitor.section.network");
    redraw(vcx);

    // Shift+Tab from the page reaches the last card, and one Tab more the way back beside
    // the terminal, behind the four controls of the sampling.
    vcx.update(|window, app| {
        let page = view
            .read(app)
            .destination_focus(Destination::Monitor)
            .clone();
        window.focus(&page);
    });
    redraw(vcx);
    press_key(vcx, "shift-tab");
    redraw(vcx);
    enter(vcx);
    assert!(vcx.debug_bounds("monitor.chart.network").is_none());
    enter(vcx);
    assert!(vcx.debug_bounds("monitor.chart.network").is_some());
    for _ in 0..5 {
        press_key(vcx, "tab");
        redraw(vcx);
    }
    enter(vcx);
    assert!(!fullscreen(vcx, &view));
    assert!(monitor_open(vcx, &view));

    // What was unfolded in full screen is unfolded beside the terminal, and the reverse.
    let holds = |vcx: &mut VisualTestContext, open: &[&str], place: &str| {
        for detail in details {
            assert_eq!(
                vcx.debug_bounds(detail).is_some(),
                open.contains(&detail),
                "{detail}, {place}"
            );
        }
        assert!(vcx.debug_bounds("monitor.disk.low").is_some(), "{place}");
    };
    holds(vcx, &["monitor.chart.network"], "docked");
    click(vcx, "monitor.section.network");
    redraw(vcx);
    only_the_values(vcx, "docked");
    click(vcx, "monitor.section.memory");
    redraw(vcx);
    holds(vcx, &["monitor.chart.memory"], "docked, memory open");
    go(vcx);
    holds(vcx, &["monitor.chart.memory"], "full screen again");

    // The process list walks with the arrows.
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
    // The chosen row shows its commands, and Tab and Enter reach and run them.
    redraw(vcx);
    assert!(vcx.debug_bounds("monitor.process.copy_pid").is_some());
    // Copying the PID is the first of its four commands, and they are the last stops.
    for _ in 0..4 {
        press_key(vcx, "shift-tab");
        redraw(vcx);
    }
    enter(vcx);
    let copied = vcx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("4"));
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    assert!(!fullscreen(vcx, &view));
    assert_eq!(destination_of(&view, vcx), Destination::LocalShells);

    if !monitor_open(vcx, &view) {
        toggle_monitor_from_bar(vcx);
    }
    the_monitor_keeps_the_keyboard_when_the_control_that_had_it_goes(vcx, &view, id);
    go(vcx);
    the_filters_stay_in_their_track_above_the_table(vcx, &view, id, "full screen");
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            v.set_zoom_for_test(crate::app::theme::Zoom::Regular, cx)
        })
    });
    the_toolbars_stand_on_one_line(vcx, &view, id, false);
    vcx.dispatch_action(crate::app::keymap::MonitorTogglePanel);
    vcx.run_until_parked();
    redraw(vcx);
    if !monitor_open(vcx, &view) {
        toggle_monitor_from_bar(vcx);
    }
    the_filters_stay_in_their_track_above_the_table(vcx, &view, id, "docked");
}

/// The dashboard at the design window and at a large one, and the panel beside the terminal:
/// everything in view without scrolling, the same height before there is a trend, and the
/// room of a large window given to the trends (R1, R2, R4).
fn the_page_shows_every_trend_and_no_large_gap(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
) {
    const CARDS: [&str; 4] = ["cpu", "memory", "disk", "network"];
    let part = |vcx: &mut VisualTestContext, card: &str, part: &str| {
        bounds_of(vcx, &format!("monitor.section.{card}.{part}"))
    };
    let sample = |vcx: &mut VisualTestContext, count: u64| {
        let now = shellune_core::monitor::now_unix_ms();
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                let st = v.monitor_state_mut_for_test(id);
                st.sampler = Default::default();
                for back in (0..count).rev() {
                    st.apply_resource_snapshot(snapshot(now - back * 3_000));
                }
                cx.notify();
            });
        });
        redraw(vcx);
    };
    for (width, height) in [(1120.0, 720.0), (1920.0, 1080.0)] {
        vcx.simulate_resize(size(px(width), px(height)));
        sample(vcx, 1);
        let what = format!("{width}x{height}");
        assert!(vcx.debug_bounds("monitor.trend.missing").is_some());
        let first = CARDS.map(|card| bounds_of(vcx, &format!("monitor.card.{card}")));
        sample(vcx, 2);
        let page = bounds_of(vcx, "monitor.resources");
        let sheet = bounds_of(vcx, "monitor.fullscreen.sheet");
        assert_inside_bounds(bounds_of(vcx, "monitor.fullscreen.dock"), sheet, &what);
        for (card, before) in CARDS.into_iter().zip(first) {
            let at = bounds_of(vcx, &format!("monitor.card.{card}"));
            assert_eq!(at, before, "{what}: {card} does not jump");
            let trend = part(vcx, card, "trend");
            assert_inside_bounds(trend, page, &format!("{what}: {card}"));
            assert!(
                at.size.width - trend.size.width < px(44.0),
                "{what}: {card} has a trend as wide as the card"
            );
        }
        let host = bounds_of(vcx, "monitor.host");
        assert_inside_bounds(host, page, &what);
        assert!(
            page.bottom() - host.bottom() < px(height / 3.0),
            "{what}: {host:?} in {page:?}"
        );
        let facts = [0, 4].map(|fact| bounds_of(vcx, &format!("monitor.host.fact.{fact}")));
        assert_eq!(facts[0].top(), facts[1].top(), "{what}: side by side");
        assert!(vcx.debug_bounds("monitor.processes.list").is_none());

        // Once a card is open each column stacks its own cards, and the folded ones, beside
        // it and under it, stay as tall as they were.
        for open in CARDS {
            let cards = |vcx: &mut VisualTestContext| {
                CARDS.map(|card| bounds_of(vcx, &format!("monitor.card.{card}")))
            };
            let folded = cards(vcx);
            let gap = folded[2].top() - folded[0].bottom();
            let head: &'static str = format!("monitor.section.{open}").leak();
            click(vcx, head);
            redraw(vcx);
            let stacked = cards(vcx);
            for (index, card) in CARDS.into_iter().enumerate() {
                let what = format!("{what}: {card} with {open} open: {stacked:?}");
                let (at, before) = (stacked[index], folded[index]);
                assert_eq!(at.left(), before.left(), "{what}");
                assert_eq!(at.size.width, before.size.width, "{what}");
                if card == open {
                    assert!(at.size.height >= before.size.height - px(1.0), "{what}");
                } else {
                    let grown = at.size.height - before.size.height;
                    assert!(grown.abs() <= px(1.0), "{what}, was {before:?}");
                }
                if index >= 2 {
                    let above = at.top() - stacked[index - 2].bottom();
                    assert!((above - gap).abs() <= px(1.0), "{what}");
                }
            }
            the_folded_height_comes_to_rest(vcx, view, id, &format!("{what}, {open} open"));
            click(vcx, head);
            redraw(vcx);
            assert_eq!(cards(vcx), folded, "{what}: {open} folded again");
        }
    }
    // Tab goes from card to card in the same order in the stacks as in the grid, and the
    // press that turns one into the other leaves the keyboard on the card.
    let open_cards = |vcx: &mut VisualTestContext| {
        vcx.update(|_, app| {
            let st = view.read(app).monitor_state_for_test(id).expect("state");
            use crate::app::monitor::MonitorChartKind::{Cpu, Disk, Memory, Network};
            [Cpu, Memory, Disk, Network].map(|card| st.section_open(card))
        })
    };
    let press = |vcx: &mut VisualTestContext, key: &str| {
        press_key(vcx, key);
        let keystroke = gpui::Keystroke::parse(key).expect("a key");
        vcx.simulate_event(gpui::KeyUpEvent { keystroke });
        redraw(vcx);
    };
    for other in [None, Some(3)] {
        if other.is_some() {
            click(vcx, "monitor.section.network");
            redraw(vcx);
        }
        click(vcx, "monitor.section.cpu");
        redraw(vcx);
        press(vcx, "enter");
        for card in 0..3 {
            let mut expected = [false; 4];
            if let Some(other) = other {
                expected[other] = true;
            }
            assert_eq!(open_cards(vcx), expected, "before {card}, {other:?}");
            press(vcx, "enter");
            expected[card] = true;
            assert_eq!(open_cards(vcx), expected, "{card}, {other:?}");
            press(vcx, "enter");
            press(vcx, "tab");
        }
        if other.is_some() {
            press(vcx, "enter");
        }
        assert_eq!(open_cards(vcx), [false; 4], "the network is the last");
    }

    // The mount point is named in full once the card is open, and by its last part before.
    let long = "/var/lib/kubelet/pods/0b6e4c52-7f1d-4a8e/volumes/Backup";
    the_whole_mount_point_is_named(vcx, view, id, long, "page");
    vcx.simulate_resize(design_window());
    redraw(vcx);
    click(vcx, "monitor.fullscreen.dock");
    redraw(vcx);
    let panel = bounds_of(vcx, "monitor.resources");
    for card in CARDS {
        assert_inside_bounds(part(vcx, card, "trend"), panel, &format!("panel: {card}"));
    }
    let header = bounds_of(vcx, "monitor.header");
    for control in [
        "monitor.header.updated",
        "monitor.pause",
        "monitor.interval",
    ] {
        let at = bounds_of(vcx, control);
        assert_inside_bounds(at, header, control);
        assert!(at.bottom() <= bounds_of(vcx, "monitor.tab_row").top());
    }
    the_whole_mount_point_is_named(vcx, view, id, long, "panel");
    click(vcx, "monitor.side.expand");
    redraw(vcx);
    assert!(fullscreen(vcx, view));
}

/// With a card open, a height within a pixel of the screen of the measured one stays, and
/// drawing again asks for nothing more. One further off is measured again.
fn the_folded_height_comes_to_rest(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    what: &str,
) {
    // At a scale of 1.0, 1120x720 with the processor's card open measures these in turn.
    let (one, other) = (px(189.5), px(189.0));
    assert_eq!(changed_card_height(one, other, 1.0), None);
    assert_eq!(changed_card_height(other, one, 1.0), None);
    assert_eq!(changed_card_height(one, px(191.0), 1.0), Some(px(191.0)));
    assert_eq!(changed_card_height(px(0.0), one, 1.0), Some(one));

    let kept = vcx.update(|_, app| {
        let st = view.read(app).monitor_state_for_test(id).expect("state");
        st.folded_card_height.clone()
    });
    let measured = kept.get();
    let pixel = px(1.0 / vcx.update(|window, _| window.scale_factor()));
    // Half a pixel, for the measure itself may move by the other half.
    for (off, stays) in [
        (px(0.0), true),
        (pixel / 2.0, true),
        (pixel / -2.0, true),
        (pixel * 4.0, false),
    ] {
        kept.set(measured + off);
        for _ in 0..3 {
            redraw(vcx);
            vcx.run_until_parked();
        }
        let expected = if stays { measured + off } else { measured };
        assert!(
            (kept.get() - expected).abs() <= if stays { px(0.0) } else { pixel },
            "{what}: {off:?} off {measured:?} came to {:?}",
            kept.get()
        );
    }
    kept.set(measured);
    redraw(vcx);
}

/// The disk card for the mount point `path`, short of space and not: the heading keeps the
/// last part of a path it has no room for, and the details wrap all of it.
fn the_whole_mount_point_is_named(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    path: &str,
    place: &str,
) {
    let show = |vcx: &mut VisualTestContext, mounts: &[&str], usage: f32| {
        vcx.update(|_, app| {
            view.update(app, |v, cx| {
                let mut sample = snapshot(shellune_core::monitor::now_unix_ms());
                sample.disks = mounts
                    .iter()
                    .map(|mount| DiskMountUsage {
                        filesystem: "/dev/sdb1".to_owned(),
                        mount_point: (*mount).to_owned(),
                        total_bytes: 1000 << 30,
                        used_bytes: 900 << 30,
                        available_bytes: 100 << 30,
                        usage_percent: usage,
                    })
                    .collect();
                let st = v.monitor_state_mut_for_test(id);
                st.selected_disk_mount = Some(mounts[0].to_owned());
                st.apply_resource_snapshot(sample);
                cx.notify();
            });
        });
        redraw(vcx);
    };
    let last_part = &path[path.rfind('/').expect("a path")..];
    // A path so long that it wraps wherever it is drawn.
    let longer = path.repeat(4);
    for usage in [40.0, 96.0] {
        let what = format!("{place} at {usage}%");
        show(vcx, &[last_part, "/data"], usage);
        let whole = bounds_of(vcx, "monitor.section.disk.subject.last");
        show(vcx, &[path, "/data"], usage);
        let card = bounds_of(vcx, "monitor.card.disk");
        let subject = bounds_of(vcx, "monitor.section.disk.subject");
        let last = bounds_of(vcx, "monitor.section.disk.subject.last");
        assert_inside_bounds(subject, card, &what);
        assert_inside_bounds(last, subject, &what);
        assert_eq!(last.size.width, whole.size.width, "{what}: not cut");
        assert_eq!(vcx.debug_bounds("monitor.disk.low").is_some(), usage > 90.0);
        for warning in ["monitor.disk.low", "monitor.disk.other_high"] {
            if let Some(at) = vcx.debug_bounds(warning) {
                assert_inside_bounds(at, card, &format!("{what}: {warning}"));
            }
        }

        click(vcx, "monitor.section.disk");
        show(vcx, &["/"], usage);
        let line = bounds_of(vcx, "monitor.disk.detail").size.height;
        show(vcx, &[&longer], usage);
        let detail = bounds_of(vcx, "monitor.disk.detail");
        assert_inside_bounds(detail, bounds_of(vcx, "monitor.card.disk"), &what);
        assert!(detail.size.height >= line * 2.0, "{what}: {detail:?}");
        let details = bounds_of(vcx, "monitor.section.disk.details");
        assert_eq!(detail.top(), details.top(), "{what}: the first line");
        click(vcx, "monitor.section.disk");
        redraw(vcx);
    }
    vcx.update(|_, app| {
        view.update(app, |v, cx| {
            let st = v.monitor_state_mut_for_test(id);
            st.selected_disk_mount = None;
            st.sampler = Default::default();
            let now = shellune_core::monitor::now_unix_ms();
            st.apply_resource_snapshot(snapshot(now - 3_000));
            st.apply_resource_snapshot(snapshot(now));
            cx.notify();
        });
    });
    redraw(vcx);
}

/// In the design window each table has one line of controls, as wide as the table. A host
/// reached over SSH also has the choice of the privilege, and names it with the engine.
fn the_toolbars_stand_on_one_line(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    ssh: bool,
) {
    vcx.simulate_resize(design_window());
    for locale in [Locale::English, Locale::Chinese] {
        for (tab, last) in [
            (MonitorTab::Processes, "monitor.processes.view_mode"),
            (MonitorTab::Ports, "monitor.ports.scope"),
            (MonitorTab::Containers, "monitor.containers.target"),
            (
                MonitorTab::Services,
                if ssh {
                    "monitor.services.priv.group"
                } else {
                    "monitor.services.filters"
                },
            ),
        ] {
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    v.workspace_mut_for_test().set_locale(locale);
                    v.monitor_state_mut_for_test(id).select_tab(tab);
                    cx.notify();
                })
            });
            redraw(vcx);
            let search = bounds_of(vcx, &format!("monitor.{}.filter", tab.id()));
            let (last, table) = (bounds_of(vcx, last), bounds_of(vcx, "monitor.table"));
            let what = format!("{locale:?} {tab:?}, ssh {ssh}: {search:?} {last:?} {table:?}");
            assert!(
                (search.center().y - last.center().y).abs() < px(2.0),
                "{what}"
            );
            assert!((last.right() - table.right()).abs() <= px(1.0), "{what}");
            assert!((search.left() - table.left()).abs() <= px(1.0), "{what}");
        }
        assert_eq!(
            vcx.debug_bounds("monitor.services.priv.group").is_some(),
            ssh
        );
    }
}

/// No choice of a filter is drawn outside its track or over the table below it, in either
/// language and at every text size, in the smallest window and in the narrowest panel.
fn the_filters_stay_in_their_track_above_the_table(
    vcx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    id: SessionId,
    place: &str,
) {
    use shellune_core::monitor::{
        ContainerEngine, ContainerOverview, ContainerPrivilege, ContainerRuntimeDetails,
        MonitorModuleStatus, NetworkPortEntry, SocketProtocol,
    };
    let docked = place == "docked";
    for zoom in crate::app::theme::Zoom::ALL {
        for locale in [Locale::English, Locale::Chinese] {
            let window = if zoom.percent() > 115 {
                if docked {
                    size(px(1920.0), px(1080.0))
                } else {
                    size(px(1600.0), px(960.0))
                }
            } else if docked {
                design_window()
            } else {
                size(px(720.0), px(480.0))
            };
            vcx.simulate_resize(window);
            vcx.update(|_, app| {
                view.update(app, |v, cx| {
                    v.workspace_mut_for_test().set_locale(locale);
                    v.set_zoom_for_test(zoom, cx);
                    let st = v.monitor_state_mut_for_test(id);
                    st.apply_processes(vec![process(1, "worker", Some(1.0))]);
                    st.apply_ports(MonitorModuleStatus::Available(vec![NetworkPortEntry {
                        protocol: SocketProtocol::Tcp,
                        local_address: "127.0.0.1".into(),
                        local_port: 80,
                        peer_address: None,
                        peer_port: None,
                        state: "LISTEN".into(),
                        pid: Some(7),
                        process_name: None,
                    }]));
                    st.apply_containers_with_runtime((
                        ContainerOverview {
                            engine: ContainerEngine::Docker,
                            privilege: ContainerPrivilege::CurrentUser,
                            containers: vec![],
                            images: vec![],
                            networks: vec![],
                            volumes: vec![],
                        },
                        ContainerRuntimeDetails {
                            stats: MonitorModuleStatus::Available(vec![]),
                            ..Default::default()
                        },
                    ));
                })
            });
            redraw(vcx);
            if docked {
                // As narrow as the panel goes.
                let from = bounds_of(vcx, "side_panel.divider").center();
                let to = point(from.x + px(600.0), from.y);
                vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
                vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
                redraw(vcx);
            }
            // The menu of the sampling times, at the widest spacing as well.
            use crate::app::theme::UiDensity;
            for density in [UiDensity::Comfortable, UiDensity::Auto] {
                vcx.update(|_, app| {
                    view.update(app, |v, cx| {
                        v.set_ui_density_for_test(density, cx);
                        v.monitor_state_mut_for_test(id)
                            .select_tab(MonitorTab::Resources);
                    })
                });
                redraw(vcx);
                assert_inside_bounds(
                    bounds_of(vcx, "monitor.header.updated"),
                    bounds_of(vcx, "monitor.header"),
                    &format!("{place} {zoom:?} {locale:?} {density:?}: the last sample"),
                );
                let row = bounds_of(vcx, "monitor.tab_row");
                let first = bounds_of(vcx, "monitor.tab.resources");
                for tab in ["resources", "processes", "ports", "containers", "services"] {
                    let at = bounds_of(vcx, &format!("monitor.tab.{tab}"));
                    let what = format!("{place} {zoom:?} {locale:?} {density:?}: {tab}");
                    assert_inside_bounds(at, row, &what);
                    assert!(docked || at.top() == first.top(), "{what}: {at:?}");
                }
                click(vcx, "monitor.interval");
                redraw(vcx);
                let menu = bounds_of(vcx, "monitor.interval.menu");
                for choice in [
                    "window.1m",
                    "window.15m",
                    "interval.option.1",
                    "interval.option.60",
                ] {
                    let choice = format!("monitor.{choice}");
                    let at = bounds_of(vcx, &choice);
                    let what = format!("{place} {zoom:?} {locale:?} {density:?}: {choice}");
                    assert_inside_bounds(at, menu, &what);
                    assert!(menu.right() - at.right() >= px(8.0), "{what}: {at:?}");
                }
                click(vcx, "monitor.interval");
            }
            for (tab, track, choices, below) in [
                (
                    MonitorTab::Processes,
                    "monitor.processes.preset",
                    &["all", "running", "high_cpu"][..],
                    "monitor.processes.header",
                ),
                (
                    MonitorTab::Ports,
                    "monitor.ports.scope",
                    &["all", "tcp", "udp"],
                    "monitor.ports.header",
                ),
                (
                    MonitorTab::Containers,
                    "monitor.containers.engine",
                    &["auto", "docker", "podman"],
                    "monitor.containers.columns",
                ),
                (
                    MonitorTab::Containers,
                    "monitor.containers.sub",
                    &["containers", "images", "networks", "volumes"],
                    "monitor.containers.columns",
                ),
                (
                    MonitorTab::Services,
                    "monitor.services.filters",
                    &["all", "active", "failed"],
                    "monitor.services.header",
                ),
            ] {
                vcx.update(|_, app| {
                    view.update(app, |v, cx| {
                        let st = v.monitor_state_mut_for_test(id);
                        st.select_tab(tab);
                        st.open_dropdown = (track == "monitor.containers.engine")
                            .then_some(crate::app::monitor::MonitorDropdown::ContainerTarget);
                        cx.notify();
                    })
                });
                redraw(vcx);
                let what = format!("{place} {zoom:?} {locale:?}");
                let prefix = track.trim_end_matches('s');
                assert_choices_in_track(vcx, track, prefix, choices, below, &what);
                let page: &'static str = format!("monitor.{}", tab.id()).leak();
                let (page, track_at) = (bounds_of(vcx, page), bounds_of(vcx, track));
                assert!(
                    track_at.left() >= page.left() && track_at.right() <= page.right(),
                    "{what}: {track} {track_at:?} in {page:?}"
                );
            }
        }
    }
}
