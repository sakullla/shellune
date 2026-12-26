//! Only offer samples that belong to the current connection. Snapshots do
//! not trigger polling and their capture time stays visible in the draft.
use super::*;
use crate::app::monitor::{MonitorTab, format_age};
use shellune_core::monitor::now_unix_ms;

pub(super) struct Snapshot {
    pub scope: MonitorContextKind,
    pub title: &'static str,
    pub keywords: &'static str,
    pub age: String,
    pub tone: Tone,
}

fn tab(scope: MonitorContextKind) -> MonitorTab {
    match scope {
        MonitorContextKind::Overview => MonitorTab::Resources,
        MonitorContextKind::Processes => MonitorTab::Processes,
        MonitorContextKind::Ports => MonitorTab::Ports,
        MonitorContextKind::Containers => MonitorTab::Containers,
        MonitorContextKind::Services => MonitorTab::Services,
    }
}

pub(super) fn title(scope: MonitorContextKind, locale: copy::Locale) -> &'static str {
    let labels = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
    let monitor = copy::monitor_ux::monitor_ux_for(locale);
    match scope {
        MonitorContextKind::Overview => labels.scope_overview,
        MonitorContextKind::Processes => monitor.tab_processes,
        MonitorContextKind::Ports => labels.scope_ports,
        MonitorContextKind::Containers => monitor.tab_containers,
        MonitorContextKind::Services => labels.scope_services,
    }
}

impl ShelluneView {
    fn snapshot_time(&self, sid: SessionId, scope: MonitorContextKind) -> Option<u64> {
        let tab = tab(scope);
        let state = self.monitor.get(sid)?;
        if !self.monitor_available_for(sid)
            || !self.monitor_prefs.is_tab_enabled(tab)
            || state.sample_predates_connection(tab)
            || !matches!(
                self.workspace.session(sid)?.state(),
                shellune_core::SessionState::Connected
            )
        {
            return None;
        }
        let present = match tab {
            MonitorTab::Resources => state.latest_resource.is_some(),
            MonitorTab::Processes => true,
            MonitorTab::Ports => state.ports.data().is_some(),
            MonitorTab::Containers => state.container_overview.is_some(),
            MonitorTab::Services => state.services.data().is_some(),
        };
        state.sampled_at_ms(tab).filter(|_| present)
    }

    pub(super) fn ai_monitor_snapshots(&self) -> Vec<Snapshot> {
        let Some((sid, state)) = self.active.and_then(|id| Some((id, self.monitor.get(id)?)))
        else {
            return Vec::new();
        };
        let locale = self.workspace.locale();
        let now = now_unix_ms();
        [
            (
                MonitorContextKind::Overview,
                "overview cpu mem disk 概览 资源",
            ),
            (MonitorContextKind::Processes, "processes pid 进程"),
            (MonitorContextKind::Ports, "ports listen socket 端口"),
            (
                MonitorContextKind::Containers,
                "containers docker podman 容器",
            ),
            (MonitorContextKind::Services, "services systemd 服务"),
        ]
        .into_iter()
        .filter_map(|(scope, keywords)| {
            let at = self.snapshot_time(sid, scope)?;
            Some(Snapshot {
                scope,
                title: title(scope, locale),
                keywords,
                age: format_age(now, at, locale),
                tone: if state.has_recent_sample(tab(scope), now, &self.monitor_prefs) {
                    Tone::Neutral
                } else {
                    Tone::Warning
                },
            })
        })
        .collect()
    }

    pub(super) fn ai_can_open_monitor(&self) -> bool {
        self.ai_side_panel_drawn()
            && self.monitor_available_for_active()
            && self
                .active
                .and_then(|sid| self.workspace.session(sid))
                .is_some_and(|session| {
                    matches!(session.state(), shellune_core::SessionState::Connected)
                })
    }

    /// Attaches a structured `@monitor` snapshot chip for `session_id` and `scope` (R5).
    pub(crate) fn ai_attach_monitor_snapshot(
        &mut self,
        session_id: Option<SessionId>,
        scope: MonitorContextKind,
        cx: &mut Context<Self>,
    ) {
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let Some(sid) = session_id.filter(|id| self.snapshot_time(*id, scope).is_some()) else {
            self.toast(Tone::Warning, wb.ai_monitor_unavailable, None, cx);
            return;
        };
        let target = self.tab_trusted_title(sid);
        let Some((summary, captured_at_ms)) =
            self.build_monitor_context_summary(sid, &target, scope)
        else {
            self.toast(Tone::Warning, wb.ai_monitor_unavailable, None, cx);
            return;
        };
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        let chip = ContextChip::Monitor(MonitorContext {
            session_label: target,
            scope,
            focus: None,
            captured_at_ms,
            summary,
            unredacted: false,
        });
        if !self.ai_panel.push_context_chip_dedup(chip) {
            self.toast(
                Tone::Info,
                copy::ai_for(self.workspace.locale()).chip_already_attached,
                None,
                cx,
            );
        }
        cx.notify();
    }

    fn build_monitor_context_summary(
        &self,
        session_id: SessionId,
        target: &str,
        scope: MonitorContextKind,
    ) -> Option<(String, Option<u64>)> {
        let st = self.monitor.get(session_id)?;
        match scope {
            MonitorContextKind::Overview => {
                let snap = st.latest_resource.as_ref()?;
                let mut lines = vec![format!("Target: {target}")];
                if let Some(cpu) = snap.cpu_percent {
                    lines.push(format!("CPU: {cpu:.1}%"));
                }
                if let Some(mem) = snap.memory.as_ref() {
                    lines.push(format!(
                        "Memory: {:.1}% ({} / {})",
                        mem.usage_percent,
                        crate::app::monitor::format_bytes(mem.used_bytes),
                        crate::app::monitor::format_bytes(mem.total_bytes),
                    ));
                }
                if let Some(load) = snap.host.load_avg {
                    lines.push(format!(
                        "Load avg: {:.2} {:.2} {:.2}",
                        load[0], load[1], load[2]
                    ));
                }
                for disk in snap.disks.iter().take(6) {
                    lines.push(format!(
                        "Disk {}: {:.1}% ({} / {})",
                        disk.mount_point,
                        disk.usage_percent,
                        crate::app::monitor::format_bytes(disk.used_bytes),
                        crate::app::monitor::format_bytes(disk.total_bytes),
                    ));
                }
                Some((lines.join("\n"), Some(snap.captured_at_ms)))
            }
            MonitorContextKind::Processes => {
                let mut sorted: Vec<_> = st.processes.iter().collect();
                sorted.sort_by(|a, b| {
                    b.cpu_percent
                        .unwrap_or(-1.0)
                        .total_cmp(&a.cpu_percent.unwrap_or(-1.0))
                });
                let mut lines = vec![format!(
                    "Target: {target} · Top processes ({} total):",
                    st.processes.len()
                )];
                for p in sorted.into_iter().take(15) {
                    lines.push(format!(
                        "PID {} ({}) CPU={:.1}% MEM={:.1}% {}",
                        p.pid,
                        p.user,
                        p.cpu_percent.unwrap_or(0.0),
                        p.mem_percent.unwrap_or(0.0),
                        p.command_line,
                    ));
                }
                Some((lines.join("\n"), st.sampled_at_ms(MonitorTab::Processes)))
            }
            MonitorContextKind::Ports => {
                let ports = st.ports.data()?;
                let mut lines = vec![format!(
                    "Target: {target} · Listening ports ({}):",
                    ports.len()
                )];
                for p in ports.iter().take(25) {
                    let proc_str = p
                        .process_name
                        .as_deref()
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default();
                    lines.push(format!(
                        "{} {}:{} [{}]{proc_str}",
                        p.protocol.label(),
                        p.local_address,
                        p.local_port,
                        p.state,
                    ));
                }
                Some((lines.join("\n"), st.sampled_at_ms(MonitorTab::Ports)))
            }
            MonitorContextKind::Containers => {
                let overview = st.container_overview.as_ref()?;
                let mut lines = vec![format!(
                    "Target: {target} · {} containers ({}):",
                    overview.engine.cli_name(),
                    overview.containers.len()
                )];
                for c in overview.containers.iter().take(20) {
                    let stats = st
                        .container_runtime
                        .stats_for(&c.id)
                        .map(|s| {
                            format!(
                                " · CPU={:.1}% MEM={}",
                                s.cpu_percent.unwrap_or(0.0),
                                s.mem_usage_text
                            )
                        })
                        .unwrap_or_default();
                    lines.push(format!(
                        "{} ({}) [{}] {}{stats}",
                        c.name, c.image, c.state, c.ports
                    ));
                }
                Some((lines.join("\n"), st.sampled_at_ms(MonitorTab::Containers)))
            }
            MonitorContextKind::Services => {
                let overview = st.services.data()?;
                let mut lines = vec![format!(
                    "Target: {target} · {} services ({}):",
                    overview.manager.label(),
                    overview.services.len()
                )];
                for svc in overview.services.iter().take(25) {
                    lines.push(format!(
                        "{} [{}] {}",
                        svc.name,
                        svc.state.label(),
                        svc.description
                    ));
                }
                Some((lines.join("\n"), st.sampled_at_ms(MonitorTab::Services)))
            }
        }
    }
}
