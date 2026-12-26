//! Explicit references from the composer. File candidates are metadata only.
use super::*;

/// Filter before applying any per-group limit. Reserve places for every
/// matching source so a long note library cannot hide files or commands.
struct Suggestions<'a> {
    query: &'a str,
    groups: Vec<Vec<AiMentionItem>>,
}

impl<'a> Suggestions<'a> {
    fn new(query: &'a str) -> Self {
        Self {
            query,
            groups: Vec::new(),
        }
    }

    fn full(&self, category: AiMentionCategory) -> bool {
        let limit = if category == AiMentionCategory::File {
            AI_MENTION_FILE_LIMIT
        } else {
            AI_MENTION_MAX_ITEMS
        };
        self.groups
            .last()
            .is_some_and(|group| group.len() >= limit && group[0].category == category)
    }

    fn push(&mut self, item: AiMentionItem) {
        if self.full(item.category) || !item.search_haystack.contains(self.query) {
            return;
        }
        if let Some(group) = self.groups.last_mut()
            && group[0].category == item.category
        {
            group.push(item);
        } else {
            self.groups.push(vec![item]);
        }
    }

    fn finish(self) -> Vec<AiMentionItem> {
        let mut count = 0;
        let mut keep = vec![0; self.groups.len()];
        while count < AI_MENTION_MAX_ITEMS {
            let before = count;
            for (limit, group) in keep.iter_mut().zip(&self.groups) {
                if *limit < group.len() && count < AI_MENTION_MAX_ITEMS {
                    *limit += 1;
                    count += 1;
                }
            }
            if before == count {
                break;
            }
        }
        self.groups
            .into_iter()
            .zip(keep)
            .flat_map(|(group, limit)| group.into_iter().take(limit))
            .collect()
    }
}

fn local_names(report: &shellune_terminal::WorkingDirectory) -> Vec<std::ffi::OsString> {
    let Some(path) = report.local_start_directory() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut names = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|e| e.file_name())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

impl ShelluneView {
    pub(super) fn ai_sync_mention_directory(&mut self, active: bool, cx: &mut Context<Self>) {
        let Some((session, report)) = self
            .active_pane()
            .filter(|_| active && self.ai_enabled)
            .and_then(|pane| {
                let pane = pane.read(cx);
                Some((pane.tag(), pane.local_directory_report()?))
            })
        else {
            self.ai_panel.mention_directory = None;
            return;
        };
        if self
            .ai_panel
            .mention_directory
            .as_ref()
            .is_some_and(|old| old.session == session && old.report == report)
        {
            return;
        }
        let ticket = uuid::Uuid::new_v4();
        self.ai_panel.mention_directory = Some(crate::app::ai::MentionDirectory {
            session,
            report: report.clone(),
            ticket,
            names: Vec::new(),
        });
        let worker = cx
            .background_executor()
            .spawn(async move { local_names(&report) });
        cx.spawn(async move |this, cx| {
            let names = worker.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(current) = &mut view.ai_panel.mention_directory
                    && current.ticket == ticket
                {
                    current.names = names;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Searchable `@` multi-context mention candidates for the active AI composer
    /// (other & current open terminal sessions' recent output, current terminal
    /// command blocks, Runbook notes when enabled, and desensitized host metadata) (R7).
    pub(super) fn ai_mention_matches(&self, cx: &App) -> Vec<AiMentionItem> {
        let Some(area) = self.ai_panel.prompt.as_ref() else {
            return Vec::new();
        };
        let raw = area.read(cx).text();
        if self.ai_panel.mention_dismissed_text.as_deref() == Some(raw) {
            return Vec::new();
        }
        let Some(token) = area
            .read(cx)
            .completion_prefix()
            .and_then(parse_ai_mention_token)
        else {
            return Vec::new();
        };
        let query = token.query.to_lowercase();
        let locale = self.workspace.locale();
        let mention_strings = copy::ai_mention_diff_ux::ai_mention_diff_for(locale);
        let mut candidates = Suggestions::new(&query);

        // 1. Open terminal sessions in the current window (other sessions first so
        //    cross-session referencing from a side panel surfaces peers immediately).
        let mut session_ids = Vec::new();
        for tab in self.workspace.layout().tabs() {
            collect_mention_session_ids(tab.root(), &mut session_ids);
        }
        let mut other_sessions = Vec::new();
        let mut active_sessions = Vec::new();
        let mut open_host_ids = Vec::new();
        for sid in session_ids {
            if self.is_closed(sid) {
                continue;
            }
            let Some(pane) = self.pane_for(sid) else {
                continue;
            };
            let Some(session) = self.workspace.session(sid) else {
                continue;
            };
            let (protocol, host_id) = match session.kind() {
                SessionKind::Local { .. } => ("local", None),
                SessionKind::Remote { host } => ("ssh", Some(*host)),
                SessionKind::Serial { host } => ("serial", Some(*host)),
                SessionKind::Telnet { host } => ("telnet", Some(*host)),
                SessionKind::Rdp { host } => ("rdp", Some(*host)),
                SessionKind::Vnc { host } => ("vnc", Some(*host)),
            };
            if let Some(hid) = host_id
                && !open_host_ids.contains(&hid)
            {
                open_host_ids.push(hid);
            }
            let title = self.tab_trusted_title(sid);
            let cwd = pane.read(cx).directory();
            let is_active = self.active == Some(sid);
            let badge = if is_active {
                Some((
                    mention_strings.mention_badge_current.to_owned(),
                    Tone::Accent,
                ))
            } else {
                Some((protocol.to_ascii_uppercase(), Tone::Neutral))
            };
            let detail = match cwd.as_deref().filter(|d| !d.is_empty()) {
                Some(dir) => format!("{} · {dir}", mention_strings.mention_session_output_detail),
                None => mention_strings.mention_session_output_detail.to_owned(),
            };
            let haystack = format!(
                "{title} {protocol} {} terminal session output 终端 会话 输出",
                cwd.as_deref().unwrap_or("")
            )
            .to_lowercase();
            let entry = (sid, title, badge, detail, haystack);
            if is_active {
                active_sessions.push(entry);
            } else {
                other_sessions.push(entry);
            }
        }
        for (idx, (sid, title, badge, detail, search_haystack)) in other_sessions
            .into_iter()
            .chain(active_sessions)
            .enumerate()
        {
            candidates.push(AiMentionItem {
                selector: format!("ai.mention.session.{idx}"),
                category: AiMentionCategory::Session,
                icon: Icon::Terminal,
                title,
                badge,
                detail: Some(detail),
                search_haystack,
                kind: AiMentionKind::SessionOutput(sid),
            });
        }

        // 2. Current active terminal's recent OSC 133/633 command blocks.
        if let Some(pane) = self.active_pane() {
            let (_, blocks) = pane.read(cx).recent_command_blocks(AI_ATTACH_BLOCKS);
            for (idx, block) in blocks.rev().enumerate() {
                let (status, tone) = attach_menu::block_badge(block.status, locale);
                let label = attach_menu::source_preview(&block.command);
                let label = if label.is_empty() {
                    format!("#{}", idx + 1)
                } else {
                    label
                };
                let detail = block
                    .duration
                    .map(block_duration)
                    .or_else(|| block.cwd.clone());
                let search_haystack = format!(
                    "{label} {} {status} command block 命令 命令块",
                    block.cwd.as_deref().unwrap_or("")
                )
                .to_lowercase();
                candidates.push(AiMentionItem {
                    selector: format!("ai.mention.block.{idx}"),
                    category: AiMentionCategory::CommandBlock,
                    icon: Icon::Play,
                    title: label,
                    badge: Some((status, tone)),
                    detail,
                    search_haystack,
                    kind: AiMentionKind::CommandBlock(block.id),
                });
            }
        }

        // 3. Runbook notes (strictly gated on `notes_enabled`).
        if self.notes_enabled {
            let mut notes: Vec<&shellune_core::Note> = self.notes.notes().iter().collect();
            notes.sort_by_key(|note| std::cmp::Reverse(note.updated_unix()));
            for (idx, note) in notes.into_iter().enumerate() {
                if candidates.full(AiMentionCategory::Note) {
                    break;
                }
                let (scope_label, scope_tone) = self.scope_badge_label(note.scope());
                let tags_text = if note.tags().is_empty() {
                    None
                } else {
                    Some(
                        note.tags()
                            .iter()
                            .map(|tag| format!("#{tag}"))
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                };
                let search_haystack = format!(
                    "{} {} {scope_label} note runbook 笔记",
                    note.title(),
                    tags_text.as_deref().unwrap_or("")
                )
                .to_lowercase();
                candidates.push(AiMentionItem {
                    selector: format!("ai.mention.note.{idx}"),
                    category: AiMentionCategory::Note,
                    icon: Icon::File,
                    title: note.title().to_owned(),
                    badge: Some((scope_label, scope_tone)),
                    detail: tags_text,
                    search_haystack,
                    kind: AiMentionKind::Note(note.id()),
                });
            }
        }

        // 4. Desensitized saved host metadata (active/open session hosts first; zero credentials).
        let (active_host_id, _) = self.active_session_host_and_group();
        let mut seen = std::collections::HashSet::new();
        let priority = active_host_id
            .into_iter()
            .chain(open_host_ids)
            .filter_map(|id| {
                self.book
                    .connection(id)
                    .map(|record| (id, HostMetadataContext::from_connection(&record)))
            });
        let ssh = self
            .book
            .hosts()
            .iter()
            .map(|h| (h.id(), HostMetadataContext::from_host(h)));
        let other = self
            .book
            .connections()
            .iter()
            .map(|r| (r.id(), HostMetadataContext::from_connection(r)));
        for (idx, (hid, meta)) in priority
            .chain(ssh)
            .chain(other)
            .filter(|(id, _)| seen.insert(*id))
            .enumerate()
        {
            if candidates.full(AiMentionCategory::Host) {
                break;
            }
            let addr_port = match (meta.address.as_deref(), meta.port) {
                (Some(addr), Some(port)) => format!("{addr}:{port}"),
                (Some(addr), None) => addr.to_owned(),
                (None, _) => mention_strings.mention_host_desensitized.to_owned(),
            };
            let detail = match meta.group.as_deref() {
                Some(group) if !group.is_empty() => format!("{addr_port} · {group}"),
                _ => addr_port.clone(),
            };
            let search_haystack = format!(
                "{} {} {} {} host server 主机",
                meta.name,
                meta.protocol,
                addr_port,
                meta.group.as_deref().unwrap_or("")
            )
            .to_lowercase();
            candidates.push(AiMentionItem {
                selector: format!("ai.mention.host.{idx}"),
                category: AiMentionCategory::Host,
                icon: Icon::Server,
                title: meta.name,
                badge: Some((meta.protocol.to_ascii_uppercase(), Tone::Neutral)),
                detail: Some(detail),
                search_haystack,
                kind: AiMentionKind::HostMetadata(hid),
            });
        }

        // 5. `@file` candidates: files from the active session's SFTP/local browser or local cwd (R5).
        let mut file_idx = 0usize;
        if let Some(active_sid) = self.active {
            let active_label = self
                .workspace
                .session(active_sid)
                .map(|s| s.title().to_owned());
            if let Some(browser) = self.files.browser_in(active_sid, FileSource::Remote)
                && let Some(dir_path) = browser.path().map(str::to_owned)
            {
                for entry in self
                    .files
                    .rows(active_sid, FileSource::Remote)
                    .iter()
                    .filter(|e| e.kind() == FileKind::File)
                {
                    if candidates.full(AiMentionCategory::File) {
                        break;
                    }
                    if entry
                        .size()
                        .is_some_and(|size| size > AI_FILE_ATTACH_MAX_BYTES)
                    {
                        continue;
                    }
                    let name = entry.name().to_owned();
                    let remote_path = join_path(&dir_path, &name);
                    let search_haystack =
                        format!("file 文件 {name} {remote_path} sftp").to_lowercase();
                    candidates.push(AiMentionItem {
                        selector: format!("ai.mention.file.{file_idx}"),
                        category: AiMentionCategory::File,
                        icon: Icon::File,
                        title: name,
                        badge: Some(("SFTP".to_owned(), Tone::Accent)),
                        detail: Some(remote_path.clone()),
                        search_haystack,
                        kind: AiMentionKind::File(AiMentionFileTarget::Sftp {
                            session_id: active_sid,
                            remote_path,
                        }),
                    });
                    file_idx += 1;
                }
            } else if let Some(local) = &self.ai_panel.mention_directory
                && local.session.session == active_sid
                && self.pane_for(active_sid).is_some_and(|pane| {
                    let pane = pane.read(cx);
                    pane.tag() == local.session
                        && pane.local_directory_report().as_ref() == Some(&local.report)
                })
            {
                for file in &local.names {
                    if candidates.full(AiMentionCategory::File) {
                        break;
                    }
                    let name = file.to_string_lossy().into_owned();
                    if name.starts_with('.') && query.is_empty() {
                        continue;
                    }
                    let path = PathBuf::from(local.report.path()).join(file);
                    let path_text = path.to_string_lossy().into_owned();
                    let search_haystack =
                        format!("file 文件 {name} {path_text} local").to_lowercase();
                    candidates.push(AiMentionItem {
                        selector: format!("ai.mention.file.{file_idx}"),
                        category: AiMentionCategory::File,
                        icon: Icon::File,
                        title: name,
                        badge: Some(("LOCAL".to_owned(), Tone::Neutral)),
                        detail: Some(path_text),
                        search_haystack,
                        kind: AiMentionKind::File(AiMentionFileTarget::Local {
                            path,
                            session_label: active_label.clone(),
                        }),
                    });
                    file_idx += 1;
                }
            }
        }

        // 6. `@monitor` structured snapshot candidates for the active monitored session (R5).
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let samples = self.ai_monitor_snapshots();
        if samples.is_empty() && !query.is_empty() && self.ai_can_open_monitor() {
            candidates.push(AiMentionItem {
                selector: "ai.mention.monitor.open".to_owned(),
                category: AiMentionCategory::Monitor,
                icon: Icon::Monitor,
                title: wb.ai_monitor_collect.to_owned(),
                badge: None,
                detail: None,
                search_haystack: "monitor 监控".to_owned(),
                kind: AiMentionKind::OpenMonitor,
            });
        }
        if let Some(sid) = self.active
            && !samples.is_empty()
        {
            let target = self.tab_trusted_title(sid);
            for sample in samples {
                let title = sample.title;
                let search_haystack =
                    format!("monitor 监控 {title} {} {target}", sample.keywords).to_lowercase();
                candidates.push(AiMentionItem {
                    selector: format!(
                        "ai.mention.monitor.{}",
                        sample.scope.label().to_ascii_lowercase()
                    ),
                    category: AiMentionCategory::Monitor,
                    icon: Icon::Monitor,
                    title: title.to_owned(),
                    badge: Some((sample.age, sample.tone)),
                    detail: Some(target.clone()),
                    search_haystack,
                    kind: AiMentionKind::Monitor {
                        session_id: sid,
                        scope: sample.scope,
                    },
                });
            }
        }
        for (idx, (snippet, preview)) in self.snippets.chat_sources().enumerate() {
            if candidates.full(AiMentionCategory::Snippet) {
                break;
            }
            if !preview.search.contains(&query) {
                continue;
            }
            let folder = snippet.folder().map(ToString::to_string);
            candidates.push(AiMentionItem {
                selector: format!("ai.mention.snippet.{idx}"),
                category: AiMentionCategory::Snippet,
                icon: Icon::Terminal,
                title: snippet.name().to_owned(),
                badge: folder.map(|f| (f, Tone::Neutral)),
                detail: (!preview.line.is_empty()).then(|| preview.line.clone()),
                search_haystack: preview.search.clone(),
                kind: AiMentionKind::Snippet(snippet.id()),
            });
        }

        candidates.finish()
    }

    /// Removes the active `@query` token from the AI composer and attaches the
    /// chosen standard desensitized context chip (R7).
    pub(super) fn ai_apply_mention_item(
        &mut self,
        item: AiMentionItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = self.ai_panel.prompt.clone() else {
            return;
        };
        let Some(prefix) = area.read(cx).completion_prefix() else {
            return;
        };
        let Some(token) = parse_ai_mention_token(prefix) else {
            return;
        };
        if !self.ai_enabled
            || !self
                .ai_mention_matches(cx)
                .iter()
                .any(|i| i.kind == item.kind)
        {
            self.ai_attachment_changed(cx);
            return;
        }
        if item.kind == AiMentionKind::OpenMonitor {
            // Leave the query where it is. On return to Chat the newly
            // collected sample is offered in the original draft.
            self.open_monitor_panel(cx);
            return;
        }
        let mut remaining = strip_ai_mention_token(prefix, &token);
        if remaining.ends_with(' ') && area.read(cx).text()[prefix.len()..].starts_with(' ') {
            remaining.pop();
        }
        area.update(cx, |area, cx| area.replace_prefix(&remaining, cx));
        window.focus(area.read(cx).focus_handle());
        self.ai_panel.mention_dismissed_text = None;
        self.ai_panel.reset_mention_navigation();
        self.ai_panel.prompt_mention_active = false;

        match item.kind {
            AiMentionKind::SessionOutput(session_id) => {
                self.ai_attach_session_recent_output(session_id, cx);
            }
            AiMentionKind::CommandBlock(id) => self.ai_attach_block_id(id, cx),
            AiMentionKind::Note(note_id) => self.ai_attach_note_inline(note_id, cx),
            AiMentionKind::HostMetadata(host_id) => {
                self.ai_attach_host_metadata_by_id(host_id, cx);
            }
            AiMentionKind::File(target) => self.ai_attach_file_target(target, cx),
            AiMentionKind::Monitor { session_id, scope } => {
                self.ai_attach_monitor_snapshot(Some(session_id), scope, cx);
            }
            AiMentionKind::OpenMonitor => unreachable!("handled before editing"),
            AiMentionKind::Snippet(snippet_id) => self.ai_attach_snippet(snippet_id, cx),
        }
        cx.notify();
    }
}
