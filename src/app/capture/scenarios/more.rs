//! The states added after the shots of [`super::SCENARIOS`], and those shots again in other
//! windows, at another text size and in every theme preset.

use super::*;
use crate::app::theme::UiThemePreset;

/// The windows and text sizes a shot is repeated in, by the end of its id.
const SMALL: (f32, f32) = (720.0, 480.0);

/// The size a repeated shot takes, when its id names one.
pub(super) fn sized(id: &str, variant: &mut Variant) -> Option<(f32, f32)> {
    if id.ends_with("-roomy") {
        variant.zoom = Zoom::Comfortable;
        variant.density = theme::UiDensity::Comfortable;
    }
    [
        ("-small", SMALL),
        ("-small-roomy", SMALL),
        ("-roomy", crate::app::DEFAULT_WINDOW_SIZE),
        ("-1536", (1536.0, 864.0)),
        ("-2560", (2560.0, 1440.0)),
    ]
    .into_iter()
    .find_map(|(end, size)| id.ends_with(end).then_some(size))
}

/// Every shot repeated in another window or text size: the shot and what its id ends with.
const REPEATED: &[(&str, &[&str])] = &[
    ("home-hosts", &["-small", "-roomy"]),
    ("home-key-missing", &["-small"]),
    ("vault-populated", &["-small"]),
    ("vault-many", &["-1536", "-2560"]),
    ("vault-key", &["-small"]),
    ("host-new", &["-small-roomy"]),
    ("host-advanced-security", &["-small-roomy"]),
    ("overlay-snippets-delete", &["-small-roomy"]),
    ("batch-running", &["-small", "-2560"]),
    ("batch-paused-failed", &["-small", "-small-roomy"]),
    ("batch-history", &["-small"]),
    ("session-logs", &["-small"]),
    ("session-log-options", &["-small"]),
    ("monitor-fullscreen", &["-small", "-2560"]),
    ("monitor-containers", &["-small"]),
    ("settings", &["-small-roomy"]),
    ("settings-sync", &["-small-roomy"]),
    ("ai-empty", &["-small"]),
    ("ai-long-reply", &["-small", "-2560"]),
    ("notes-master-detail", &["-small", "-2560"]),
    ("notes-edit", &["-small", "-2560"]),
    ("mcp-approval-danger", &["-small"]),
    ("terminal-split-ended", &["-small", "-small-roomy"]),
];

/// The shots every theme preset is judged by: cards on the page, charts, a dialog with its
/// fields and dividers, and the bars around a terminal.
const PRESET_SHOTS: [&str; 5] = [
    "home-hosts",
    "monitor-fullscreen",
    "settings-sync",
    "host-advanced-automation",
    "terminal-block-failed",
];

const PRESETS: [UiThemePreset; 5] = [
    UiThemePreset::Obsidian,
    UiThemePreset::WarmPaper,
    UiThemePreset::TokyoNight,
    UiThemePreset::CatppuccinMocha,
    UiThemePreset::CatppuccinLatte,
];

/// The preset a shot is drawn in, by the start of its id.
pub(in crate::app::capture) fn preset_of(id: &str) -> Option<UiThemePreset> {
    let named = id.strip_prefix("preset-")?;
    PRESETS
        .into_iter()
        .find(|preset| named.starts_with(&format!("{}-", preset.id())))
}

/// Every scenario, in the order the gallery lists them.
pub(in crate::app::capture) fn all() -> &'static [Scenario] {
    static ALL: std::sync::OnceLock<Vec<Scenario>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<Scenario> = SCENARIOS.iter().chain(MORE).copied().collect();
        let find = |all: &[Scenario], id: &str| {
            let found = all.iter().find(|scenario| scenario.id == id);
            *found.unwrap_or_else(|| panic!("no scenario is called {id}"))
        };
        // The list lives as long as the tool runs.
        let keep = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        for (id, ends) in REPEATED {
            for end in *ends {
                let base = find(&all, id);
                all.push(Scenario {
                    id: keep(format!("{id}{end}")),
                    title: keep(format!("{}（{}）", base.title, &end[1..])),
                    ..base
                });
            }
        }
        for preset in PRESETS {
            for id in PRESET_SHOTS {
                let base = find(&all, id);
                all.push(Scenario {
                    id: keep(format!("preset-{}-{id}", preset.id())),
                    title: keep(format!("{}（{}）", base.title, preset.id())),
                    ..base
                });
            }
        }
        all
    })
}

/// The new host form of one protocol, with one page of its Advanced part open.
const fn host_form(
    id: &'static str,
    title: &'static str,
    install: fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>) -> Result<(), String>,
) -> Scenario {
    Scenario {
        id,
        title,
        category: Category::Overlay,
        fixture: "six saved hosts and the empty form for a new one",
        evidence: "shows one page of the form; nothing was saved, tested or dialled",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install,
        ready: |view, _| {
            view.capture_host_form_open()
                .then_some(())
                .ok_or_else(|| "the host form is not open".to_owned())
        },
    }
}

const MORE: &[Scenario] = &[
    Scenario {
        id: "home-key-missing",
        title: "首页 · 已连接且缺少私钥的主机",
        category: Category::Home,
        fixture: "24 saved hosts, two of them naming a private key that is not on this machine; \
                  one of the two holds a display-only session",
        evidence: "shows the warning beside the names and the mark of an open session; nothing \
                   was dialled",
        start: || page(Destination::Hosts),
        prepare: seed_missing_keys,
        install: |view, window, cx| {
            let host = home_hosts()?.swap_remove(0);
            view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
            view.capture_page(Destination::Hosts, window, cx);
            Ok(())
        },
        ready: |view, _| {
            on_page(view, Destination::Hosts, SectionState::Populated)?;
            (view.open_sessions().len() == 1)
                .then_some(())
                .ok_or_else(|| "no session is open".to_owned())
        },
    },
    vault("vault-locked", "密码库 · 已锁定", |view, _, cx| {
        show_vault(view, cx, 2, 4);
        view.capture_vault_locked();
        Ok(())
    }),
    host_form(
        "host-advanced-general",
        "对话框 · 新建主机 · 高级 · 通用（备注与颜色）",
        |view, _, cx| {
            view.capture_host_page("general", cx);
            Ok(())
        },
    ),
    host_form(
        "host-advanced-security",
        "对话框 · 新建主机 · 高级 · 安全",
        |view, _, cx| {
            view.capture_host_page("security", cx);
            Ok(())
        },
    ),
    Scenario {
        id: "hosts-bulk-edit",
        title: "主机 · 批量编辑所选",
        category: Category::Overlay,
        fixture: "the same five thousand hosts with 250 of the current result selected and the \
                  bulk-edit dialog open",
        evidence: "shows the fields a bulk edit may change, each left unchanged by default; \
                   nothing was saved and no host was changed",
        start: || page(Destination::Hosts),
        prepare: seed_scaled_hosts,
        install: |view, window, cx| {
            show_selection(view, window, cx)?;
            view.capture_host_bulk_edit(window, cx);
            Ok(())
        },
        ready: |view, _| {
            view.capture_host_bulk_edit_open()
                .then_some(())
                .ok_or_else(|| "the bulk-edit dialog is not open".to_owned())
        },
    },
    host_form(
        "host-advanced-automation",
        "对话框 · 新建主机 · 高级 · 自动化",
        |view, _, cx| {
            view.capture_host_page("automation", cx);
            Ok(())
        },
    ),
    host_form(
        "host-rdp",
        "对话框 · 新建 RDP · 显示与设备",
        |view, _, cx| {
            view.capture_protocol_page(shellune_core::ProtocolKind::Rdp, cx);
            Ok(())
        },
    ),
    host_form(
        "host-vnc",
        "对话框 · 新建 VNC · 显示与安全",
        |view, _, cx| {
            view.capture_protocol_page(shellune_core::ProtocolKind::Vnc, cx);
            Ok(())
        },
    ),
    host_form(
        "host-serial",
        "对话框 · 新建串口 · 端口参数",
        |view, _, cx| {
            view.capture_protocol_page(shellune_core::ProtocolKind::Serial, cx);
            Ok(())
        },
    ),
    host_form(
        "host-telnet",
        "对话框 · 新建 Telnet · 网络",
        |view, _, cx| {
            view.capture_protocol_page(shellune_core::ProtocolKind::Telnet, cx);
            Ok(())
        },
    ),
    Scenario {
        id: "batch-paused-failed",
        title: "批量任务 · 暂停且有失败主机",
        category: Category::Overlay,
        fixture: "the runner paused with three hosts inside the command and one that failed it",
        evidence: "shows that a failure is still said while the run is paused; the transport is a \
                   fixture",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, _, cx| {
            hold_with_a_failure(view, cx)?;
            view.capture_batch_pause(cx);
            view.capture_batch_wait(cx, |view| {
                batch_state(view, shellune_core::RunState::Paused)
            })
            .then_some(())
            .ok_or_else(|| "the run never reported the pause".to_owned())
        },
        ready: |view, _| {
            let failed = view.batch_panel().run().map(|page| page.failed_hosts());
            (batch_state(view, shellune_core::RunState::Paused) && failed == Some(1))
                .then_some(())
                .ok_or_else(|| format!("{failed:?} hosts failed in the paused run"))
        },
    },
    Scenario {
        id: "batch-queued",
        title: "批量任务 · 运行中与排队任务",
        category: Category::Overlay,
        fixture: "the runner holding every host inside its command, with one more task queued",
        evidence: "shows the queue under the state of the run; the queued task was not started",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, _, cx| {
            hold_every_host(view, cx)?;
            view.capture_batch_queue()
        },
        ready: |view, _| {
            (view.batch_panel().queued_runs().len() == 1)
                .then_some(())
                .ok_or_else(|| "nothing is queued".to_owned())
        },
    },
    Scenario {
        id: "session-log-options",
        title: "会话日志 · 记录选项",
        category: Category::Terminal,
        fixture: "the recordings of session-logs, with the options page open",
        evidence: "shows what is recorded and where; nothing was changed",
        start: || page(Destination::Hosts),
        prepare: seed_session_logs,
        install: |view, window, cx| {
            show_session_logs(view, window, cx)?;
            view.capture_session_log_options(cx);
            Ok(())
        },
        ready: session_logs_ready,
    },
    Scenario {
        id: "ai-rules-filled",
        title: "AI · 已保存的规则与快捷指令",
        category: Category::Settings,
        fixture: "a global rule, one rule for a saved host, one for a host that was deleted and \
                  two slash commands",
        evidence: "shows the rules by the name of their host; no provider was contacted",
        start: || page(Destination::Settings),
        prepare: seed_ai_rules,
        install: show_ai_rules,
        ready: settings_ai_rules_ready,
    },
    Scenario {
        id: "mcp-approval-danger",
        title: "MCP · 高危命令审批",
        category: Category::Overlay,
        fixture: "one pending request of a client that does not exist, to delete a folder",
        evidence: "shows the target, the whole command and why it is high risk; it was never \
                   answered and never run",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: |view, _, cx| {
            install_mcp_approval(
                view,
                shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
                    session_id: "fixture-terminal-session".to_owned(),
                    session_label: "display-only deployment terminal".to_owned(),
                    command: DANGEROUS_COMMAND.to_owned(),
                },
                cx,
            )
        },
        ready: |view, _cx| view.capture_mcp_ready(true, false),
    },
    Scenario {
        id: "terminal-split-ended",
        title: "终端 · 分屏中断线与命令详情",
        category: Category::Terminal,
        fixture: "two display-only panes side by side; the first ended with a failed command's \
                  details open",
        evidence: "shows that the ended pane says so with every command of its banner; nothing \
                   was dialled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal_block_at(1, view, window, cx)?;
            let id = view
                .open_sessions()
                .into_iter()
                .next()
                .ok_or_else(|| "no session is open".to_owned())?;
            view.capture_split_with_session(
                SplitAxis::LeftRight,
                LocalShell::new(SHOT_SPLIT_SHELL, SHOT_SPLIT_SHELL),
                SPLIT_TRANSCRIPT.as_bytes(),
                window,
                cx,
            )
            .ok_or_else(|| "the split did not produce a second pane".to_owned())?;
            view.capture_end_session(id, SessionFailure::ConnectionLost, cx);
            Ok(())
        },
        ready: capture_terminal_present,
    },
];

/// Deletes a folder, which every gate calls high risk. Nothing runs it.
pub(in crate::app) const DANGEROUS_COMMAND: &str =
    "systemctl stop gateway && rm -rf /srv/gateway/releases/2026-11";

fn batch_state(view: &ShelluneView, state: shellune_core::RunState) -> bool {
    let run = view.batch_panel().run();
    run.is_some_and(|page| page.state() == state)
}

/// Starts a run in which one host fails and the others are held inside the command.
fn hold_with_a_failure(
    view: &mut ShelluneView,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    open_batch(view, &["deploy --check"], cx)?;
    let held = HostScript::new(vec![StepScript::holding("checking the release\n")]);
    let failing = HostScript::new(vec![StepScript::failing(
        3,
        "deploy: no such release: 0.4.1\n",
    )]);
    start_batch(
        view,
        Plan::new()
            .every(&BATCH_TARGETS, held)
            .host(BATCH_TARGETS[1], failing),
        cx,
    );
    view.capture_batch_wait(cx, |view| {
        let run = view.batch_panel().run();
        run.is_some_and(|page| page.failed_hosts() == 1 && page.running_hosts() == 3)
    })
    .then_some(())
    .ok_or_else(|| "the run never had one failure and three running hosts".to_owned())
}

/// The hosts of the home page, two of them with a private key that is not here.
fn seed_missing_keys(root: &Path) -> Result<(), String> {
    seed_home(root)?;
    let store = HostStore::at(root);
    let mut book = store
        .load()
        .map_err(|error| format!("the host fixture could not be read: {error}"))?;
    for index in [0, 6] {
        let mut host = home_hosts()?.swap_remove(index);
        host.set_auth(Some(shellune_core::AuthMethodKind::KeyFile));
        host.set_identity_file(Some("/nonexistent/shellune-capture/id_ed25519"));
        book.apply(&HostEdit::replace(host))
            .map_err(|error| format!("the host fixture could not be changed: {error}"))?;
    }
    store
        .save(&book)
        .map_err(|error| format!("the host fixture could not be written: {error}"))
}

/// The providers of the other shots with rules and slash commands in the same book.
fn seed_ai_rules(root: &Path) -> Result<(), String> {
    seed_hosts(root)?;
    seed_ai_providers(root)?;
    let store = AiProviderStore::at(root);
    let mut book = store
        .load()
        .map_err(|error| format!("the AI provider fixture could not be read: {error}"))?;
    let saved = saved_hosts()?.swap_remove(0).id();
    let deleted = home_hosts()?.swap_remove(6).id();
    let wrong = |error| format!("the AI rule fixture is invalid: {error}");
    book.set_global_system_prompt(Some(
        "Prefer read-only commands. Explain the risk before a change.".to_owned(),
    ))
    .map_err(wrong)?;
    book.set_host_system_prompt(saved, "This host serves production traffic.")
        .map_err(wrong)?;
    book.set_host_system_prompt(deleted, "Restart the web service only at night.")
        .map_err(wrong)?;
    for (command, title, prompt) in [
        ("health", "Service health", "Check the service {{service}}."),
        ("disk", "Disk usage", "List the largest folders under /var."),
    ] {
        book.create_slash_template(command, title, prompt)
            .map_err(wrong)?;
    }
    store
        .save(&book)
        .map_err(|error| format!("the AI rule fixture could not be written: {error}"))
}
