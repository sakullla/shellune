//! Take a snapshot of the available attachment sources when the menu opens.
//! Filtering and clicking share that snapshot even as terminal output changes.
use super::*;
use shellune_core::EventTag;

#[derive(Clone)]
enum Action {
    Browse,
    Selection,
    RecentOutput,
    HostMetadata,
    CommandBlock(CommandBlockId),
    Note(NoteId),
    File(AiMentionFileTarget),
    Monitor(MonitorContextKind),
    OpenMonitor,
    Snippet(SnippetId),
    Disabled,
}

pub(in crate::app::view) struct AttachCatalog {
    items: Rc<Vec<PickerItem>>,
    actions: Vec<Action>,
    conversation: String,
    origin: Option<EventTag>,
}

pub(super) fn source_preview(raw: &str) -> String {
    let safe = shellune_core::redact::redact_sensitive_text(raw, &[]).text;
    safe.lines()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .replace('\t', " ")
}

impl ShelluneView {
    pub(super) fn ai_attach_button(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::ai_for(self.workspace.locale());
        let open = self.picker_is_open(PickerKind::AiAttach);
        let menu = self
            .open_picker
            .as_ref()
            .filter(|_| open)
            .and_then(|picker| {
                let catalog = picker
                    .attach_catalog
                    .get_or_init(|| Rc::new(self.ai_attach_catalog(cx)))
                    .clone();
                self.picker_popover(
                    PickerKind::AiAttach,
                    catalog.items.clone(),
                    move |this, index, _, cx| this.ai_attach_pick(&catalog, index, cx),
                    cx,
                )
            });
        div()
            .relative()
            .flex()
            .flex_none()
            .child(
                components::toggle_icon_button(Icon::Plus, open, metrics)
                    .id("ai.attach.trigger")
                    .debug_selector(|| "ai.attach.trigger".to_owned())
                    .tooltip(components::tooltip(strings.attach_hint))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_picker(PickerKind::AiAttach, 0, window, cx);
                    })),
            )
            .children(menu)
    }

    fn ai_attach_catalog(&self, cx: &App) -> AttachCatalog {
        let locale = self.workspace.locale();
        let strings = copy::ai_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let active = self
            .active_pane()
            .filter(|_| self.shows_terminal(self.workspace.destination()));
        let terminal = active.is_some();
        let has_host = terminal
            && self
                .active_session_host_and_group()
                .0
                .and_then(|id| self.book.connection(id))
                .is_some();
        let selected = active.is_some_and(|pane| {
            pane.read(cx)
                .selected_text()
                .is_some_and(|text| !text.trim().is_empty())
        });
        let mut options = vec![(
            PickerItem::new("ai.attach.local", ux.attach_local)
                .icon(Icon::Folder)
                .detail(ux.attach_local_tip)
                .search_alias(ux.attach_local_query),
            Action::Browse,
        )];
        let mut session = Vec::new();
        let selection = PickerItem::new("ai.attach.selection", strings.attach_menu_selection)
            .group(strings.attach_group_terminal)
            .icon(Icon::Terminal)
            .enabled(selected);
        session.push((
            if terminal {
                selection.detail(if selected {
                    strings.attach_menu_selection_detail
                } else {
                    ux.attach_selection_empty
                })
            } else {
                selection.tooltip(strings.attach_requires_terminal)
            },
            Action::Selection,
        ));
        let output = PickerItem::new("ai.attach.recent_output", strings.attach_menu_recent_output)
            .group(strings.attach_group_terminal)
            .icon(Icon::Rows)
            .enabled(terminal);
        session.push((
            if terminal {
                output.detail(strings.attach_menu_recent_output_detail)
            } else {
                output.tooltip(strings.attach_requires_terminal)
            },
            Action::RecentOutput,
        ));
        let host_label = if terminal && !has_host {
            format!("{} · {}", strings.attach_menu_host, strings.no_host_toast)
        } else {
            strings.attach_menu_host.to_owned()
        };
        let host = PickerItem::new("ai.attach.host", host_label)
            .group(strings.attach_group_terminal)
            .icon(Icon::Server)
            .enabled(has_host);
        session.push((
            if has_host {
                host.detail(strings.attach_menu_host_detail)
            } else if !terminal {
                host.tooltip(strings.attach_requires_terminal)
            } else {
                host.wrapping()
            },
            Action::HostMetadata,
        ));
        let samples = self.ai_monitor_snapshots();
        if samples.is_empty() {
            let collect = self.ai_can_open_monitor();
            let item = PickerItem::new(
                "ai.attach.monitor",
                if collect {
                    wb.ai_monitor_collect
                } else {
                    wb.ai_mention_monitor
                },
            )
            .group(strings.attach_group_terminal)
            .icon(Icon::Monitor)
            .enabled(collect);
            session.push(if collect {
                (item, Action::OpenMonitor)
            } else {
                (item.tooltip(wb.ai_monitor_unavailable), Action::Disabled)
            });
        } else {
            for sample in samples {
                let id = if sample.scope == MonitorContextKind::Overview {
                    "ai.attach.monitor".to_owned()
                } else {
                    format!(
                        "ai.attach.monitor.{}",
                        sample.scope.label().to_ascii_lowercase()
                    )
                };
                let item = PickerItem::new(id, sample.title)
                    .group(wb.ai_mention_monitor)
                    .icon(Icon::Monitor)
                    .search_alias(format!("monitor 监控 {}", sample.keywords))
                    .badge(sample.age, sample.tone);
                session.push((item, Action::Monitor(sample.scope)));
            }
        }

        if let Some(pane) = active {
            options.append(&mut session);
            let (_, blocks) = pane.read(cx).recent_command_blocks(AI_ATTACH_BLOCKS);
            for (idx, block) in blocks.rev().enumerate() {
                let (status, tone) = block_badge(block.status, locale);
                let command = source_preview(&block.command);
                let label = if command.is_empty() {
                    format!("#{}", idx + 1)
                } else {
                    command
                };
                let mut item = PickerItem::new(format!("ai.block.pick.{idx}"), label)
                    .group(strings.attach_group_commands)
                    .icon(Icon::Play)
                    .badge(status, tone);
                if let Some(duration) = block.duration {
                    item = item.detail(block_duration(duration));
                }
                options.push((item, Action::CommandBlock(block.id)));
            }
        } else {
            session.insert(
                0,
                (
                    PickerItem::new(
                        "ai.block_picker.no_terminal",
                        strings.attach_requires_terminal,
                    )
                    .group(strings.attach_group_terminal)
                    .icon(Icon::Info)
                    .enabled(false),
                    Action::Disabled,
                ),
            );
        }

        if self.notes_enabled {
            let mut notes: Vec<_> = self.notes.notes().iter().enumerate().collect();
            notes.sort_by_key(|(_, note)| std::cmp::Reverse(note.updated_unix()));
            for (index, note) in notes {
                let (scope, tone) = self.scope_badge_label(note.scope());
                let mut item =
                    PickerItem::new(format!("ai.attach.note.{index}"), note.title().to_owned())
                        .group(strings.attach_group_notes)
                        .icon(Icon::File)
                        .badge(scope, tone);
                if !note.tags().is_empty() {
                    item = item.detail(
                        note.tags()
                            .iter()
                            .map(|tag| format!("#{tag}"))
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
                options.push((item, Action::Note(note.id())));
            }
        }
        for (index, (snippet, preview)) in self.snippets.chat_sources().enumerate() {
            let mut item = PickerItem::new(
                format!("ai.attach.snippet.{index}"),
                snippet.name().to_owned(),
            )
            .group(wb.ai_mention_snippet)
            .icon(Icon::Terminal)
            .search_alias(snippet.tags().join(" "));
            if !preview.line.is_empty() {
                item = item.detail(preview.line.clone());
            }
            if let Some(folder) = snippet.folder() {
                item = item.badge(folder.to_string(), Tone::Neutral);
            }
            options.push((item, Action::Snippet(snippet.id())));
        }

        if let Some(sid) = self.active
            && let Some(dir) = self.files.browser(sid).and_then(|browser| browser.path())
        {
            for (index, entry) in self
                .files
                .rows(sid, FileSource::Remote)
                .iter()
                .filter(|e| e.kind() == FileKind::File)
                .enumerate()
            {
                let remote_path = join_path(dir, entry.name());
                let mut item =
                    PickerItem::new(format!("ai.attach.file.{index}"), entry.name().to_owned())
                        .group(wb.ai_mention_file)
                        .icon(Icon::File)
                        .detail(dir.to_owned())
                        .search_alias(remote_path.clone())
                        .badge("SFTP", Tone::Accent);
                if entry
                    .size()
                    .is_some_and(|bytes| bytes > AI_FILE_ATTACH_MAX_BYTES)
                {
                    item = item.enabled(false).tooltip(wb.ai_file_too_large);
                }
                options.push((
                    item,
                    Action::File(AiMentionFileTarget::Sftp {
                        session_id: sid,
                        remote_path,
                    }),
                ));
            }
        }
        // Unavailable terminal sources still explain how to enable them.
        options.append(&mut session);
        let (items, actions) = options.into_iter().unzip();
        AttachCatalog {
            items: Rc::new(items),
            actions,
            conversation: self.ai_conversation_id(),
            origin: self.active_pane().map(|pane| pane.read(cx).tag()),
        }
    }

    fn ai_attach_pick(&mut self, catalog: &AttachCatalog, index: usize, cx: &mut Context<Self>) {
        let Some(action) = catalog.actions.get(index).cloned() else {
            return;
        };
        if !self.ai_enabled || !catalog.items[index].enabled {
            return;
        }
        let tied_to_terminal = !matches!(
            action,
            Action::Browse | Action::Note(_) | Action::Snippet(_)
        );
        if self.ai_conversation_id() != catalog.conversation
            || (tied_to_terminal
                && self.active_pane().map(|pane| pane.read(cx).tag()) != catalog.origin)
        {
            self.ai_attachment_changed(cx);
            return;
        }
        match action {
            Action::Browse => self.ai_browse_for_files(cx),
            Action::Selection => self.ai_attach_active_selection(cx),
            Action::RecentOutput => self.ai_attach_recent_terminal_output(cx),
            Action::HostMetadata => self.ai_attach_active_host_metadata(cx),
            Action::CommandBlock(id) => self.ai_attach_block_id(id, cx),
            Action::Note(id) => self.ai_attach_note_inline(id, cx),
            Action::File(target) => self.ai_attach_file_target(target, cx),
            Action::Monitor(scope) => self.ai_attach_monitor_snapshot(self.active, scope, cx),
            Action::OpenMonitor if self.ai_can_open_monitor() => self.open_monitor_panel(cx),
            Action::OpenMonitor => self.ai_attachment_changed(cx),
            Action::Snippet(id) => self.ai_attach_snippet(id, cx),
            Action::Disabled => {}
        }
    }

    pub(super) fn ai_attachment_changed(&mut self, cx: &mut Context<Self>) {
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        self.toast(Tone::Warning, ux.attach_catalog_stale, None, cx);
    }

    pub(super) fn ai_attach_block_id(&mut self, id: CommandBlockId, cx: &mut Context<Self>) {
        let Some(block) = self
            .active_pane()
            .and_then(|pane| pane.read(cx).command_block(id))
        else {
            self.ai_attachment_changed(cx);
            return;
        };
        let exit_code = match block.status {
            BlockStatus::Exited(code) => Some(code),
            BlockStatus::Running | BlockStatus::Unknown => None,
        };
        self.ai_attach_command_block(
            CommandBlockContext {
                command: block.command,
                output: block.output,
                exit_code,
                cwd: block.cwd.or_else(|| {
                    self.active_pane()
                        .and_then(|pane| pane.read(cx).directory())
                }),
                unredacted: false,
            },
            cx,
        );
    }

    fn ai_browse_for_files(&mut self, cx: &mut Context<Self>) {
        let conversation = self.ai_conversation_id();
        let edit = self.ai_panel.editing_turn.clone();
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(response) = answer.await else { return };
            let _ = this.update(cx, |view, cx| {
                let ux = copy::ai_ux::ai_ux_for(view.workspace.locale());
                let paths = match response {
                    Ok(Some(paths)) => paths,
                    Ok(None) => return,
                    Err(error) => {
                        view.toast(
                            Tone::Warning,
                            ux.attachment_failed,
                            Some(error.to_string()),
                            cx,
                        );
                        return;
                    }
                };
                if !view.ai_enabled
                    || view.ai_conversation_id() != conversation
                    || view.ai_panel.editing_turn != edit
                {
                    view.toast(Tone::Warning, ux.attachment_stale, None, cx);
                    return;
                }
                for path in paths {
                    view.ai_read_local_file(path, None, cx);
                }
            });
        })
        .detach();
    }
}

pub(super) fn block_badge(status: BlockStatus, locale: copy::Locale) -> (String, Tone) {
    let strings = copy::ai_for(locale);
    match status {
        BlockStatus::Running => (strings.block_running.to_owned(), Tone::Accent),
        BlockStatus::Unknown => (strings.block_ended.to_owned(), Tone::Neutral),
        BlockStatus::Exited(code) => (
            copy::fill(strings.block_exit, &[("code", &code.to_string())]),
            if code == 0 {
                Tone::Positive
            } else {
                Tone::Danger
            },
        ),
    }
}
