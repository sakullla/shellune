//! The context menu of a row in the process, port, container and service tables (R1).
//!
//! It offers what the chosen row's details offer and runs it through the same requests,
//! so whatever asks there asks here. The commands are taken down when the menu opens: a
//! sample that arrives while it is open can neither move another command under the
//! pointer nor aim one at another process.

use super::containers::{container_lifecycle, container_name, container_running};
use super::runtime::service_actions;
use super::*;
use crate::app::monitor::{PortKey, image_key, port_key};
use crate::app::view::shell::{PickerItem, PickerKind};
use gpui::{MouseDownEvent, Point};

/// The row a menu belongs to.
#[derive(Clone, Debug)]
pub(super) enum MonitorRow {
    Process(u32),
    Port(PortKey),
    Container(String),
    /// By [`image_key`]: the tags of one image are rows that share its id.
    Image(String),
    Service(String),
}

/// One command, with all it needs to run on the row it was offered for.
#[derive(Clone)]
enum RowCommand {
    /// Puts `text` on the clipboard and marks `key` as copied.
    Copy {
        text: String,
        key: String,
    },
    Signal(ProcessEntry, ProcessAction),
    Forward {
        host: String,
        port: u16,
        hint: Option<String>,
    },
    ContainerTerminal {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        id: String,
        name: String,
        logs: bool,
    },
    Container {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        action: ContainerAction,
        id: String,
        name: String,
    },
    RemoveImage {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        id: String,
        reference: String,
    },
    Service(ServiceManagerKind, ServiceAction, String),
    ServiceLogs(String),
    AskProcess(ProcessEntry),
    AskPort(NetworkPortEntry),
    AskContainer(
        Box<ContainerInfo>,
        Box<Option<ContainerLiveStats>>,
        Option<Vec<ContainerMountSummary>>,
    ),
    AskService(ServiceManagerKind, SystemServiceEntry),
}

/// The open menu.
pub(in crate::app::view) struct RowMenu {
    session: SessionId,
    row: MonitorRow,
    position: Point<Pixels>,
    commands: Vec<(PickerItem, RowCommand)>,
}

fn entry(name: &str, label: impl Into<SharedString>, icon: Icon) -> PickerItem {
    PickerItem::new(format!("monitor.menu.{name}"), label).icon(icon)
}

impl RowMenu {
    /// Whether what the menu was opened for is still what the last sample shows.
    fn current(&self, state: &SessionMonitorState) -> bool {
        match &self.row {
            MonitorRow::Process(_) => self.commands.iter().any(|(_, command)| {
                matches!(command, RowCommand::Signal(process, _)
                    if state.process_target_current(process))
            }),
            MonitorRow::Port(key) => state
                .ports
                .data()
                .is_some_and(|ports| ports.iter().any(|port| port_key(port) == *key)),
            MonitorRow::Container(id) | MonitorRow::Image(id) => {
                state.container_overview.as_ref().is_some_and(|overview| {
                    let same_engine = self.commands.iter().all(|(_, command)| match command {
                        RowCommand::Container {
                            engine, privilege, ..
                        }
                        | RowCommand::RemoveImage {
                            engine, privilege, ..
                        } => *engine == overview.engine && *privilege == overview.privilege,
                        _ => true,
                    });
                    same_engine
                        && (overview.containers.iter().any(|item| item.id == *id)
                            || overview.images.iter().any(|image| image_key(image) == *id))
                })
            }
            MonitorRow::Service(name) => state
                .services
                .data()
                .is_some_and(|found| found.services.iter().any(|service| service.name == *name)),
        }
    }
}

impl ShelluneView {
    /// The right-press handler of a row.
    pub(super) fn monitor_row_menu_listener(
        &self,
        session_id: SessionId,
        row: MonitorRow,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            view.open_monitor_row_menu(session_id, row.clone(), event.position, window, cx);
        })
    }

    /// Whether the menu of a row was on screen in the last frame.
    pub(super) fn monitor_row_menu_open(&self) -> bool {
        self.open_picker_kind() == Some(PickerKind::MonitorRow)
            && self
                .open_picker
                .as_ref()
                .is_some_and(super::super::shell::OpenPicker::was_drawn)
    }

    /// Opens the menu of `row` at `position`, over a row that becomes the chosen one. The
    /// monitor gets the keyboard back when it closes, whichever way it was opened.
    fn open_monitor_row_menu(
        &mut self,
        session_id: SessionId,
        row: MonitorRow,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_tab_hover();
        let commands = self.monitor_row_commands(session_id, &row);
        let Some(state) = self.monitor.get_mut(session_id) else {
            return;
        };
        if commands.is_empty() {
            return;
        }
        state.open_dropdown = None;
        match &row {
            MonitorRow::Process(pid) => state.selected_pid = Some(*pid),
            MonitorRow::Port(key) => state.selected_port = Some(key.clone()),
            MonitorRow::Container(id) | MonitorRow::Image(id) => {
                state.container_actions_for = Some(id.clone());
            }
            MonitorRow::Service(name) => state.selected_service = Some(name.clone()),
        }
        self.close_picker(window, cx);
        window.focus(self.destination_focus(Destination::Monitor));
        let count = commands.len();
        self.monitor_row_menu = Some(RowMenu {
            session: session_id,
            row,
            position,
            commands,
        });
        self.toggle_picker(PickerKind::MonitorRow, count, window, cx);
    }

    /// The menu key and Shift+F10: the menu of the chosen row, just below it. Answers
    /// whether a row is chosen.
    pub(super) fn open_monitor_chosen_menu(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let fullscreen = self.workspace.destination() == Destination::Monitor;
        let height = self.metrics().compact_control_height();
        let Some(state) = self.monitor.get(session_id) else {
            return false;
        };
        let below = |handle: &gpui::ScrollHandle, index: usize| {
            handle
                .bounds_for_item(index)
                .map(|bounds| bounds.top() + handle.offset().y + height)
                .map(|top| (handle.bounds(), top))
        };
        let found = match state.active_tab {
            MonitorTab::Resources => None,
            MonitorTab::Processes => state.selected_pid.and_then(|pid| {
                let list = state.process_list();
                let index = list.rows.iter().position(|(_, row)| row.pid == pid)?;
                Some((
                    MonitorRow::Process(pid),
                    below(state.processes_scroll.handle(fullscreen), index)?,
                ))
            }),
            MonitorTab::Ports => state.selected_port_row().and_then(|index| {
                let key = port_key(state.port_at(index)?);
                let list = state.port_list.scroll(fullscreen).0.borrow();
                let area = list.base_handle.bounds();
                let top = area.top() + list.base_handle.offset().y + height * (index + 1) as f32;
                Some((MonitorRow::Port(key), (area, top)))
            }),
            MonitorTab::Containers => state.container_actions_for.clone().and_then(|id| {
                let tab = state.container_sub_tab;
                let (index, row) = match tab {
                    ContainerSubTab::Containers => (
                        state
                            .filtered_containers()
                            .iter()
                            .position(|item| item.id == id)?,
                        MonitorRow::Container(id),
                    ),
                    ContainerSubTab::Images => (
                        state
                            .filtered_images()
                            .into_iter()
                            .position(|image| image_key(image) == id)?,
                        MonitorRow::Image(id),
                    ),
                    ContainerSubTab::Networks | ContainerSubTab::Volumes => return None,
                };
                let scroll = state.container_scrolls[tab as usize].handle(fullscreen);
                Some((row, below(scroll, index)?))
            }),
            MonitorTab::Services => state.selected_service.clone().and_then(|name| {
                let index = state
                    .filtered_services()
                    .iter()
                    .position(|service| service.name == name)?;
                Some((
                    MonitorRow::Service(name),
                    below(state.services_scroll.handle(fullscreen), index)?,
                ))
            }),
        };
        let Some((row, (area, top))) = found else {
            return false;
        };
        let position = point(
            area.left() + self.metrics().space(spacing::LOOSE),
            top.clamp(area.top(), area.bottom().max(area.top())),
        );
        self.open_monitor_row_menu(session_id, row, position, window, cx);
        true
    }

    /// Opens the menu of the first container's row, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_row_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((session, row)) = self.active.and_then(|id| {
            let overview = self.monitor.get(id)?.container_overview.as_ref()?;
            Some((
                id,
                MonitorRow::Container(overview.containers.first()?.id.clone()),
            ))
        }) else {
            return;
        };
        let at = point(self.viewport_width * 0.7, self.viewport_height * 0.4);
        self.open_monitor_row_menu(session, row, at, window, cx);
    }

    /// Everything the details of `row` offer, in their order.
    fn monitor_row_commands(
        &self,
        session_id: SessionId,
        row: &MonitorRow,
    ) -> Vec<(PickerItem, RowCommand)> {
        let (Some(state), Some(kind)) = (
            self.monitor.get(session_id),
            self.monitor_source_kind(session_id),
        ) else {
            return Vec::new();
        };
        let ux = monitor_ux_for(self.workspace.locale());
        let wb = workbench_ux_for(self.workspace.locale());
        let mut commands = Vec::new();
        let ask = match row {
            MonitorRow::Process(pid) => {
                let Some(process) = state.processes.iter().find(|process| process.pid == *pid)
                else {
                    return Vec::new();
                };
                commands.push((
                    entry("copy_pid", ux.copy_pid, Icon::Copy),
                    RowCommand::Copy {
                        text: pid.to_string(),
                        key: format!("monitor.pid.{session_id:?}.{pid}"),
                    },
                ));
                commands.push((
                    entry("copy_cmd", ux.copy_command, Icon::Copy),
                    RowCommand::Copy {
                        text: process.command_line.clone(),
                        key: format!("monitor.cmd.{session_id:?}.{pid}"),
                    },
                ));
                for &action in process_actions_for(kind) {
                    let selector = process_action_selector(action);
                    let tag = selector.trim_start_matches("monitor.process.").to_owned();
                    commands.push((
                        entry(&tag, process_action_label(action, ux), Icon::Stop)
                            .danger(action.requires_confirmation()),
                        RowCommand::Signal(process.clone(), action),
                    ));
                }
                RowCommand::AskProcess(process.clone())
            }
            MonitorRow::Port(key) => {
                let Some(port) = state
                    .ports
                    .data()
                    .and_then(|ports| ports.iter().find(|port| port_key(port) == *key))
                else {
                    return Vec::new();
                };
                let (text, key) = Self::port_copy_key(session_id, port);
                commands.push((
                    entry("copy_endpoint", ux.copy_endpoint, Icon::Copy),
                    RowCommand::Copy { text, key },
                ));
                if kind == MonitorSourceKind::Ssh && port.protocol.is_tcp() {
                    commands.push((
                        entry("forward", wb.monitor_forward_port, Icon::Forward),
                        RowCommand::Forward {
                            host: port.forward_target_host().to_owned(),
                            port: port.local_port,
                            hint: port.process_name.clone(),
                        },
                    ));
                }
                RowCommand::AskPort(port.clone())
            }
            MonitorRow::Container(id) => {
                let Some((overview, item)) = state.container_overview.as_ref().and_then(|found| {
                    Some((found, found.containers.iter().find(|item| item.id == *id)?))
                }) else {
                    return Vec::new();
                };
                let (engine, privilege) = (overview.engine, overview.privilege);
                let name = container_name(item).to_owned();
                let running = container_running(item);
                for (logs, label, tag, icon) in [
                    (true, ux.action_logs, "logs", Icon::File),
                    (false, ux.action_shell, "shell", Icon::Terminal),
                ] {
                    if logs || running {
                        commands.push((
                            entry(tag, label, icon),
                            RowCommand::ContainerTerminal {
                                engine,
                                privilege,
                                id: id.clone(),
                                name: name.clone(),
                                logs,
                            },
                        ));
                    }
                }
                if kind == MonitorSourceKind::Ssh {
                    let targets = item
                        .port_mappings()
                        .into_iter()
                        .filter_map(|mapping| mapping.forward_target());
                    for (index, (host, port)) in targets.enumerate() {
                        commands.push((
                            entry(
                                &format!("forward.{index}"),
                                wb.monitor_forward_port,
                                Icon::Forward,
                            )
                            .detail(port.to_string()),
                            RowCommand::Forward {
                                host,
                                port,
                                hint: Some(name.clone()),
                            },
                        ));
                    }
                }
                for (action, label, tag) in container_lifecycle(running, ux) {
                    let icon = match action {
                        ContainerAction::Start => Icon::Play,
                        ContainerAction::Restart => Icon::Refresh,
                        ContainerAction::Stop | ContainerAction::ForceStop => Icon::Stop,
                        ContainerAction::Remove => Icon::Trash,
                    };
                    commands.push((
                        entry(tag, label, icon).danger(action.requires_confirmation()),
                        RowCommand::Container {
                            engine,
                            privilege,
                            action,
                            id: id.clone(),
                            name: name.clone(),
                        },
                    ));
                }
                RowCommand::AskContainer(
                    Box::new(item.clone()),
                    Box::new(state.container_runtime.stats_for(id).cloned()),
                    state.container_runtime.mounts_for(id).map(<[_]>::to_vec),
                )
            }
            MonitorRow::Image(key) => {
                return state
                    .container_overview
                    .as_ref()
                    .and_then(|found| {
                        let image = found.images.iter().find(|image| image_key(image) == *key)?;
                        Some((
                            entry("remove", ux.action_remove, Icon::Trash).danger(true),
                            RowCommand::RemoveImage {
                                engine: found.engine,
                                privilege: found.privilege,
                                id: image.id.clone(),
                                reference: format!("{}:{}", image.repository, image.tag),
                            },
                        ))
                    })
                    .into_iter()
                    .collect();
            }
            MonitorRow::Service(name) => {
                let Some((manager, service)) = state.services.data().and_then(|found| {
                    let service = found.services.iter().find(|item| item.name == *name)?;
                    Some((found.manager, service))
                }) else {
                    return Vec::new();
                };
                for &action in service_actions(service.state) {
                    if !action.supported_by(manager) {
                        continue;
                    }
                    let icon = match action {
                        ServiceAction::Start => Icon::Play,
                        ServiceAction::Stop => Icon::Stop,
                        ServiceAction::Restart | ServiceAction::Reload => Icon::Refresh,
                    };
                    commands.push((
                        entry(action.id(), service_action_label(action, ux), icon),
                        RowCommand::Service(manager, action, name.clone()),
                    ));
                }
                if manager == ServiceManagerKind::Systemd {
                    commands.push((
                        entry("logs", ux.action_logs, Icon::File),
                        RowCommand::ServiceLogs(name.clone()),
                    ));
                }
                RowCommand::AskService(manager, service.clone())
            }
        };
        if self.ai_enabled {
            commands.push((entry("ask_ai", ux.ask_ai, Icon::Sparkle), ask));
        }
        commands
    }

    /// The open menu, drawn where it was asked for. One whose row is gone is not drawn,
    /// and the monitor takes its keyboard.
    pub(super) fn monitor_row_popover(
        &self,
        session_id: SessionId,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.picker_is_open(PickerKind::MonitorRow) {
            return None;
        }
        let menu = self
            .monitor_row_menu
            .as_ref()
            .filter(|menu| menu.session == session_id)?;
        let state = self.monitor.get(session_id)?;
        let tab = match menu.row {
            MonitorRow::Process(_) => MonitorTab::Processes,
            MonitorRow::Port(_) => MonitorTab::Ports,
            MonitorRow::Container(_) | MonitorRow::Image(_) => MonitorTab::Containers,
            MonitorRow::Service(_) => MonitorTab::Services,
        };
        if state.active_tab != tab || !menu.current(state) {
            return None;
        }
        let live = connected && !state.sample_predates_connection(tab);
        let (items, commands): (Vec<_>, Vec<_>) = menu
            .commands
            .iter()
            .cloned()
            .map(|(item, command)| {
                let enabled = match command {
                    RowCommand::Signal(..) => live && !state.process_action_busy,
                    RowCommand::Container { .. } | RowCommand::RemoveImage { .. } => {
                        live && !state.container_action_busy
                    }
                    RowCommand::Service(..) => live && !state.service_action_busy,
                    RowCommand::Forward { .. }
                    | RowCommand::ContainerTerminal { .. }
                    | RowCommand::ServiceLogs(_) => live,
                    RowCommand::Copy { .. }
                    | RowCommand::AskProcess(_)
                    | RowCommand::AskPort(_)
                    | RowCommand::AskContainer(..)
                    | RowCommand::AskService(..) => true,
                };
                (item.enabled(enabled), command)
            })
            .unzip();
        let position = menu.position;
        let popover = self.picker_popover(
            PickerKind::MonitorRow,
            items,
            move |view, index, _window, cx| {
                if let Some(command) = commands.get(index) {
                    view.run_monitor_row_command(session_id, command, cx);
                }
            },
            cx,
        )?;
        Some(
            gpui::anchored()
                .position(position)
                .child(div().child(popover))
                .into_any_element(),
        )
    }

    /// Runs one command through the request its button in the details makes.
    fn run_monitor_row_command(
        &mut self,
        session_id: SessionId,
        command: &RowCommand,
        cx: &mut Context<Self>,
    ) {
        self.monitor_row_menu = None;
        let Some(kind) = self.monitor_source_kind(session_id) else {
            return;
        };
        match command.clone() {
            RowCommand::Copy { text, key } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.mark_copied_feedback(key, cx);
            }
            RowCommand::Signal(process, action) => {
                self.monitor_request_process_action(session_id, &process, action, cx);
            }
            RowCommand::Forward { host, port, hint } => {
                self.open_forward_prefilled(session_id, &host, port, hint.as_deref(), cx);
            }
            RowCommand::ContainerTerminal {
                engine,
                privilege,
                id,
                name,
                logs,
            } => self.monitor_open_container_command(
                session_id, engine, privilege, &id, &name, logs, cx,
            ),
            RowCommand::Container {
                engine,
                privilege,
                action,
                id,
                name,
            } => self.monitor_request_container_action(
                session_id, engine, privilege, action, id, name, cx,
            ),
            RowCommand::RemoveImage {
                engine,
                privilege,
                id,
                reference,
            } => {
                self.monitor_request_image_remove(session_id, engine, privilege, id, reference, cx);
            }
            RowCommand::Service(manager, action, name) => {
                self.monitor_request_service_action(session_id, manager, action, name, cx);
            }
            RowCommand::ServiceLogs(unit) => {
                self.monitor_open_service_logs(session_id, kind, &unit, cx);
            }
            RowCommand::AskProcess(process) => {
                self.monitor_ask_ai_about_process(session_id, kind, &process, cx);
            }
            RowCommand::AskPort(port) => {
                self.monitor_ask_ai_about_port(session_id, kind, &port, cx);
            }
            RowCommand::AskContainer(container, stats, mounts) => self
                .monitor_ask_ai_about_container(
                    session_id,
                    kind,
                    &container,
                    stats.as_ref().as_ref(),
                    mounts.as_deref(),
                    cx,
                ),
            RowCommand::AskService(manager, service) => {
                self.monitor_ask_ai_about_service(session_id, kind, manager, &service, cx);
            }
        }
    }
}
