//! A session's context menu starts a local output log. History and recording
//! options share one transient browser, also reachable without a connection.
use super::*;
use shellune_storage::session_logs::{LogEntry, LogOutcome, SessionLogs};
use shellune_terminal::{LogFormat, LogReport, PlainText};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

mod find;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct BodySearch {
    list_field: Entity<TextField>,
    query: String,
    cancel: Arc<AtomicBool>,
    result: Option<Result<Option<find::Hit>, find::Failure>>,
}

impl Drop for BodySearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

const PAGE_BYTES: u64 = 4096;
const PAGE_ROWS: usize = 5;

struct Preview {
    entry: LogEntry,
    stamp: Option<find::Stamp>,
    offset: u64,
    more: bool,
    text: Result<String, String>,
    parser: Box<PlainText>,
}

fn check_file(path: &Path) -> std::io::Result<()> {
    if !path.symlink_metadata()?.is_file() || path.extension().is_none_or(|ext| ext != "log") {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn read_page(
    path: &Path,
    offset: u64,
    parser: &mut PlainText,
    resume: bool,
) -> std::io::Result<(String, bool)> {
    check_file(path)?;
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut bytes = [0; PAGE_BYTES as usize];
    // A raw control string can span arbitrarily many pages. Keep the parser
    // when moving forward and rebuild from the known initial state on rewind.
    if resume {
        file.seek(SeekFrom::Start(offset))?;
    } else {
        for _ in 0..offset / PAGE_BYTES {
            file.read_exact(&mut bytes)?;
            parser.feed(&bytes);
        }
    }
    let count = len.saturating_sub(offset).min(PAGE_BYTES) as usize;
    file.read_exact(&mut bytes[..count])?;
    Ok((parser.feed(&bytes[..count]), len > offset + PAGE_BYTES))
}

enum Page {
    List,
    Options,
    Preview(Box<Preview>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Filter,
    Find,
    EndFind,
    PrevHit,
    NextHit,
    Options,
    Back,
    ChooseFolder,
    Format(bool),
    Open,
    Reveal,
    Forget,
    Previous,
    Next,
}

struct LogTarget {
    label: String,
    proxy_host_id: Option<HostId>,
}

pub(super) struct LogBrowser {
    pub(super) opened_after_toast: u64,
    // The overlay focus guard always checks this handle. While searching a log,
    // retain the original list field and its caret in BodySearch.
    pub(super) search: Entity<TextField>,
    query: String,
    find: Option<BodySearch>,
    target: Option<LogTarget>,
    filter: bool,
    logs: SessionLogs,
    cursor: usize,
    page: Page,
    scroll: gpui::ScrollHandle,
    reveal: std::rc::Rc<std::cell::Cell<bool>>,
    button: Option<Action>,
}

impl LogBrowser {
    pub(super) fn focus(&self, root: &FocusHandle, cx: &gpui::App) -> FocusHandle {
        if matches!(self.page, Page::List) || self.find.is_some() {
            self.search.read(cx).focus_handle().clone()
        } else {
            root.clone()
        }
    }

    fn filtered(&self) -> impl Iterator<Item = &LogEntry> {
        self.logs.entries.iter().filter(|entry| {
            (!self.filter
                || self.target.as_ref().is_some_and(|target| {
                    target.label == entry.target && target.proxy_host_id == entry.proxy_host_id
                }))
                && (self.query.is_empty()
                    || entry.source.to_lowercase().contains(&self.query)
                    || entry.target.to_lowercase().contains(&self.query))
        })
    }

    fn actions(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        match &self.page {
            Page::List => {
                if self.target.is_some() {
                    actions.push(Action::Filter);
                }
                actions.push(Action::Options);
                if self.cursor >= PAGE_ROWS {
                    actions.push(Action::Previous);
                }
                if (self.cursor / PAGE_ROWS + 1) * PAGE_ROWS < self.filtered().count() {
                    actions.push(Action::Next);
                }
            }
            Page::Options => {
                actions.extend([
                    Action::ChooseFolder,
                    Action::Format(false),
                    Action::Format(true),
                    Action::Back,
                ]);
            }
            Page::Preview(preview) => {
                if let Some(find) = &self.find {
                    if matches!(&find.result, Some(Ok(Some(hit))) if hit.total > 1) {
                        actions.extend([Action::PrevHit, Action::NextHit]);
                    }
                    actions.extend([Action::EndFind, Action::Back]);
                    return actions;
                }
                if preview.offset > 0 {
                    actions.push(Action::Previous);
                }
                if preview.more {
                    actions.push(Action::Next);
                }
                if preview.text.is_ok() {
                    actions.extend([Action::Find, Action::Open, Action::Reveal]);
                }
                actions.push(Action::Forget);
                actions.push(Action::Back);
            }
        }
        actions
    }

    fn preview(&mut self, entry: LogEntry, offset: u64) {
        let (mut parser, resume) = match &mut self.page {
            Page::Preview(previous)
                if previous.entry.path == entry.path
                    && previous.text.is_ok()
                    && previous.offset + PAGE_BYTES == offset =>
            {
                (std::mem::take(&mut previous.parser), true)
            }
            _ => (Box::default(), false),
        };
        let stamp = find::Stamp::at(&entry.path);
        let (text, more) = match read_page(&entry.path, offset, &mut parser, resume) {
            Ok((text, more)) => (Ok(text), more),
            Err(error) => (Err(error.to_string()), false),
        };
        self.page = Page::Preview(Box::new(Preview {
            entry,
            stamp,
            offset,
            more,
            text,
            parser,
        }));
        self.scroll.set_offset(Default::default());
        self.button = None;
    }

    fn end_find(&mut self) {
        if let Some(find) = self.find.take() {
            self.search = find.list_field.clone();
            self.button = None;
            self.scroll.set_offset(Default::default());
        }
    }

    fn back(&mut self) {
        self.end_find();
        self.page = Page::List;
        self.button = None;
        self.reveal.set(true);
        self.scroll.set_offset(Default::default());
    }
}

impl ShelluneView {
    fn log_target(&self, session: &Session) -> LogTarget {
        let route = self
            .panes
            .iter()
            .find(|pane| pane.tag == session.tag())
            .and_then(|pane| pane.resume.as_ref());
        let proxy_host_id = match session.kind() {
            SessionKind::Remote { host } | SessionKind::Telnet { host }
                if route.is_some_and(home::ResumeIdentity::has_proxy_command) =>
            {
                Some(*host)
            }
            _ => None,
        };
        LogTarget {
            label: route
                .map(home::ResumeIdentity::log_target)
                .unwrap_or_else(|| self.target_of(session)),
            proxy_host_id,
        }
    }

    pub(crate) fn start_session_log(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Some(pane) = self.pane_for(id).cloned() else {
            return;
        };
        let Some(session) = self.workspace.session(id) else {
            return;
        };
        if !pane.read(cx).can_start_log() {
            return;
        }
        let ux = copy::ux_for(self.workspace.locale());
        let strings = copy::session_logs_for(self.workspace.locale());
        let root = self.store.root();
        let started_at = remote::now_unix();
        let source = session.title().to_owned();
        let target = self.log_target(session);
        let start = || -> Result<PathBuf, String> {
            let logs = SessionLogs::load(root)?;
            let dir = logs.prepare_directory(root)?;
            let name = pane.read(cx).default_log_name(started_at);
            let suffix = uuid::Uuid::new_v4().simple().to_string();
            let path = dir.join(format!(
                "{}-{}.log",
                name.trim_end_matches(".log"),
                &suffix[..12]
            ));
            let format = if logs.raw {
                LogFormat::Raw
            } else {
                LogFormat::Plain
            };
            pane.update(cx, |pane, cx| pane.start_log(&path, format, cx))?;
            let entry = LogEntry {
                source,
                target: target.label,
                proxy_host_id: target.proxy_host_id,
                started_at,
                path: path.clone(),
                raw: logs.raw,
                outcome: LogOutcome::Unfinished,
            };
            if let Err(error) = SessionLogs::update(root, |logs| {
                let index = logs
                    .entries
                    .partition_point(|existing| existing.started_at > started_at);
                logs.entries.insert(index, entry);
            }) {
                pane.update(cx, |pane, cx| pane.stop_log(cx));
                return Err(error);
            }
            Ok(path)
        };
        match start() {
            Ok(path) => self.toast(
                Tone::Positive,
                copy::fill(ux.terminal_log_started, &[("name", &file_label(&path))]),
                Some(path.display().to_string()),
                cx,
            ),
            Err(reason) => self.toast(
                Tone::Danger,
                ux.terminal_log_start_failed,
                Some(format!("{} {reason}", strings.retry)),
                cx,
            ),
        };
    }

    pub(crate) fn stop_session_log(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let Some(pane) = self.pane_for(id).cloned() else {
            return;
        };
        let report = pane.update(cx, |pane, cx| pane.stop_log(cx));
        self.report_log_end(report, cx);
    }

    pub(super) fn report_log_end(&mut self, report: Option<LogReport>, cx: &mut Context<Self>) {
        let Some(report) = report else { return };
        let ux = copy::ux_for(self.workspace.locale());
        let strings = copy::session_logs_for(self.workspace.locale());
        let outcome = if report.error.is_some() {
            LogOutcome::Failed
        } else if report.dropped > 0 {
            LogOutcome::Partial(report.dropped)
        } else {
            LogOutcome::Saved
        };
        self.update_session_logs(
            |logs| {
                if let Some(entry) = logs
                    .entries
                    .iter_mut()
                    .find(|entry| entry.path == report.path)
                {
                    entry.outcome = outcome;
                }
            },
            cx,
        );
        let (tone, title, detail) = if let Some(error) = report.error {
            (Tone::Danger, ux.terminal_log_failed, error)
        } else if report.dropped > 0 {
            (
                Tone::Warning,
                strings.partial,
                copy::fill(
                    ux.terminal_log_dropped,
                    &[("bytes", &report.dropped.to_string())],
                ),
            )
        } else {
            (
                Tone::Positive,
                ux.terminal_log_stopped,
                strings.after.to_owned(),
            )
        };
        self.toast(
            tone,
            copy::fill(title, &[("name", &file_label(&report.path))]),
            Some(detail),
            cx,
        );
    }

    fn update_session_logs(&mut self, edit: impl FnOnce(&mut SessionLogs), cx: &mut Context<Self>) {
        match SessionLogs::update(self.store.root(), edit) {
            Ok(logs) => {
                if let Some(browser) = self.log_browser.as_mut() {
                    browser.logs = logs;
                }
            }
            Err(error) => {
                self.toast(
                    Tone::Danger,
                    copy::session_logs_for(self.workspace.locale()).read_error,
                    Some(error),
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn open_session_logs(&mut self, id: Option<SessionId>, cx: &mut Context<Self>) {
        let strings = copy::session_logs_for(self.workspace.locale());
        let logs = match SessionLogs::load(self.store.root()) {
            Ok(logs) => logs,
            Err(error) => {
                self.toast(Tone::Danger, strings.read_error, Some(error), cx);
                return;
            }
        };
        let search = cx.new(|cx| {
            let mut field = TextField::new(strings.search, cx);
            field.set_clearable(true, cx);
            field.set_leading_icon(Icon::Search, cx);
            field
        });
        cx.observe(&search, |view, field, cx| {
            if let Some(browser) = view.log_browser.as_mut()
                && browser.search == field
            {
                let query = field.read(cx).text().trim().to_lowercase();
                if browser.query != query {
                    browser.query = query;
                    browser.cursor = 0;
                    browser.button = None;
                    browser.scroll.set_offset(Default::default());
                    cx.notify();
                }
            }
        })
        .detach();
        let target = id
            .and_then(|id| self.workspace.session(id))
            .map(|session| self.log_target(session));
        let current = self.workspace.destination();
        if current != crate::app::nav::Destination::Logs {
            self.logs_return_destination = Some(current);
        }
        let search_focus = search.read(cx).focus_handle().clone();
        self.toasts_hovered = false;
        self.toast_cards_hovered.clear();
        self.log_browser = Some(LogBrowser {
            find: None,
            opened_after_toast: self.next_toast,
            search,
            query: String::new(),
            filter: target.is_some(),
            target,
            logs,
            cursor: 0,
            page: Page::List,
            scroll: gpui::ScrollHandle::new(),
            reveal: Default::default(),
            button: None,
        });
        if current != crate::app::nav::Destination::Logs {
            self.open_fullscreen_destination(crate::app::nav::Destination::Logs, cx);
        }
        self.restore_focus_pending = false;
        self.field_focus_pending = Some(search_focus);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn log_preview_unavailable_for_test(&self) -> bool {
        self.log_browser.as_ref().is_some_and(|browser| {
            matches!(&browser.page, Page::Preview(p) if p.text.is_err())
                && !browser
                    .actions()
                    .iter()
                    .any(|a| matches!(a, Action::Find | Action::Open | Action::Reveal))
        })
    }

    #[cfg(test)]
    pub(crate) fn log_highlight_starts_at_top_for_test(&self, expected: &str) -> bool {
        matches!(self.log_browser.as_ref().and_then(|b|b.find.as_ref()).and_then(|f|f.result.as_ref()),
            Some(Ok(Some(hit))) if hit.highlight.start == 0 && &hit.text[hit.highlight.clone()] == expected)
    }

    /// Keep the completion queued until both transitions have run in one update.
    #[cfg(test)]
    pub(crate) fn switch_during_log_search_for_test(&mut self, cx: &mut Context<Self>) {
        self.preview_session_log(0, cx);
        self.session_log_action(Action::Find, cx);
        self.log_browser
            .as_mut()
            .unwrap()
            .find
            .as_mut()
            .unwrap()
            .query = "error".into();
        self.find_in_log(0, cx);
        self.session_log_action(Action::Back, cx);
        self.preview_session_log(1, cx);
        self.session_log_action(Action::Find, cx);
    }

    #[cfg(test)]
    pub(crate) fn log_search_is_empty_for_test(&self) -> bool {
        self.log_browser
            .as_ref()
            .and_then(|b| b.find.as_ref())
            .is_some_and(|f| f.result.is_none() && f.query.is_empty())
    }

    #[cfg(test)]
    pub(crate) fn log_match_for_test(&self) -> Option<(usize, usize, u64)> {
        let find = self.log_browser.as_ref()?.find.as_ref()?;
        let hit = find.result.as_ref()?.as_ref().ok()?.as_ref()?;
        Some((hit.index, hit.total, hit.page))
    }

    #[cfg(test)]
    pub(crate) fn session_logs_for_test(&self) -> Option<(usize, Option<&str>)> {
        let browser = self.log_browser.as_ref()?;
        let text = if let Page::Preview(preview) = &browser.page {
            Some(preview.text.as_deref().unwrap_or_else(|e| e.as_str()))
        } else {
            None
        };
        Some((browser.filtered().count(), text))
    }

    pub(super) fn close_session_logs(&mut self, cx: &mut Context<Self>) {
        self.log_browser = None;
        if self.workspace.destination() == crate::app::nav::Destination::Logs {
            let back = self
                .logs_return_destination
                .take()
                .filter(|dest| *dest != crate::app::nav::Destination::Logs)
                .unwrap_or_else(|| {
                    if self.workspace.layout().tabs().is_empty() {
                        crate::app::nav::Destination::Hosts
                    } else {
                        crate::app::nav::Destination::LocalShells
                    }
                });
            self.workspace.select(back);
            self.monitor_follow_surface(cx);
        }
        self.restore_focus_pending = true;
        cx.notify();
    }

    fn find_in_log(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(browser) = &mut self.log_browser else {
            return;
        };
        let (Page::Preview(preview), Some(find)) = (&browser.page, &mut browser.find) else {
            return;
        };
        find.cancel.store(true, Ordering::Relaxed);
        find.cancel = Arc::new(AtomicBool::new(false));
        find.result = None;
        browser.scroll.set_offset(Default::default());
        browser.button = None;
        cx.notify();
        if find.query.is_empty() {
            return;
        }
        let Some(stamp) = preview.stamp.clone() else {
            find.result = Some(Err(find::Failure::Unavailable));
            return;
        };
        let path = preview.entry.path.clone();
        let query = find.query.clone();
        let token = find.cancel.clone();
        let cancel = token.clone();
        let work = cx
            .background_executor()
            .spawn(async move { find::scan(&path, &stamp, &query, index, &cancel) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(find) = view.log_browser.as_mut().and_then(|b| b.find.as_mut())
                    && Arc::ptr_eq(&token, &find.cancel)
                {
                    find.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn session_log_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(browser) = self.log_browser.as_mut() else {
            return;
        };
        browser.button = None;
        let strings = copy::session_logs_for(self.workspace.locale());
        match action {
            Action::Find => {
                if browser.find.is_some()
                    || !matches!(&browser.page, Page::Preview(p) if p.text.is_ok())
                {
                    return;
                }
                let prompt = if self.workspace.locale() == copy::Locale::Chinese {
                    "查找正文"
                } else {
                    "Find in log"
                };
                let field = cx.new(|cx| {
                    let mut field = TextField::new(prompt, cx);
                    field.set_clearable(true, cx);
                    field.set_clear_on_escape(false, cx);
                    field.set_leading_icon(Icon::Search, cx);
                    field
                });
                cx.observe(&field, |view, field, cx| {
                    if let Some(browser) = &mut view.log_browser
                        && browser.search == field
                        && let Some(find) = &mut browser.find
                        && find.query != field.read(cx).text()
                    {
                        find.query = field.read(cx).text().to_owned();
                        view.find_in_log(0, cx);
                    }
                })
                .detach();
                browser.find = Some(BodySearch {
                    list_field: std::mem::replace(&mut browser.search, field),
                    query: String::new(),
                    cancel: Arc::new(AtomicBool::new(false)),
                    result: None,
                });
                browser.scroll.set_offset(Default::default());
            }
            Action::EndFind => browser.end_find(),
            Action::PrevHit | Action::NextHit => {
                if let Some(Ok(Some(hit))) = browser.find.as_ref().and_then(|f| f.result.as_ref()) {
                    let step = if action == Action::NextHit {
                        1
                    } else {
                        hit.total - 1
                    };
                    let index = (hit.index + step) % hit.total;
                    self.find_in_log(index, cx);
                }
            }
            Action::Filter => {
                browser.filter = !browser.filter;
                browser.cursor = 0;
                browser.back();
            }
            Action::Back => browser.back(),
            Action::Options => browser.page = Page::Options,
            Action::ChooseFolder => {
                let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: None,
                });
                let origin = browser.search.entity_id();
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = answer.await else {
                        return;
                    };
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let _ = this.update(cx, |view, cx| {
                        if view
                            .log_browser
                            .as_ref()
                            .is_some_and(|browser| browser.search.entity_id() == origin)
                        {
                            view.update_session_logs(|logs| logs.directory = Some(path), cx);
                        }
                    });
                })
                .detach();
            }
            Action::Format(raw) => self.update_session_logs(|logs| logs.raw = raw, cx),
            Action::Previous | Action::Next => {
                let next = action == Action::Next;
                if let Page::Preview(preview) = &browser.page {
                    let offset = if next {
                        preview.offset + PAGE_BYTES
                    } else {
                        preview.offset.saturating_sub(PAGE_BYTES)
                    };
                    browser.preview(preview.entry.clone(), offset);
                } else {
                    let offset = browser.cursor / PAGE_ROWS * PAGE_ROWS;
                    browser.cursor = if next {
                        offset + PAGE_ROWS
                    } else {
                        offset.saturating_sub(PAGE_ROWS)
                    };
                    browser.scroll.set_offset(Default::default());
                }
            }
            Action::Open | Action::Reveal | Action::Forget => {
                let Page::Preview(preview) = &browser.page else {
                    return;
                };
                let path = preview.entry.path.clone();
                if action == Action::Forget {
                    browser.cursor = 0;
                    browser.back();
                    self.update_session_logs(
                        |logs| logs.entries.retain(|entry| entry.path != path),
                        cx,
                    );
                } else if let Err(error) = check_file(&path) {
                    self.toast(
                        Tone::Danger,
                        strings.unavailable,
                        Some(error.to_string()),
                        cx,
                    );
                } else if action == Action::Open {
                    cx.open_with_system(&path);
                } else {
                    cx.reveal_path(&path);
                }
            }
        }
        if let Some(browser) = self.log_browser.as_ref() {
            self.field_focus_pending = Some(browser.focus(&self.root_focus, cx));
        }
        cx.notify();
    }

    fn preview_session_log(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(browser) = self.log_browser.as_mut() else {
            return;
        };
        let entry = browser.filtered().nth(index).cloned();
        if let Some(entry) = entry {
            browser.cursor = index;
            browser.preview(entry, 0);
            self.field_focus_pending = Some(self.root_focus.clone());
            cx.notify();
        }
    }

    pub(super) fn session_logs_key(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.workspace.destination() != crate::app::nav::Destination::Logs {
            return false;
        }
        let Some(browser) = self.log_browser.as_mut() else {
            return false;
        };
        let list = matches!(browser.page, Page::List);
        let key = event.keystroke.key.as_str();
        match key {
            "escape" if browser.find.is_some() => self.session_log_action(Action::EndFind, cx),
            "f" if event.keystroke.modifiers.secondary()
                && event.keystroke.modifiers.number_of_modifiers() == 1
                && matches!(browser.page, Page::Preview(_)) =>
            {
                self.session_log_action(Action::Find, cx)
            }
            "escape" if list => self.close_session_logs(cx),
            "escape" => self.session_log_action(Action::Back, cx),
            "tab" => {
                let buttons = browser.actions();
                let index = browser
                    .button
                    .and_then(|button| buttons.iter().position(|&action| action == button));
                let position = index.map_or(0, |i| i + 1);
                let step = if event.keystroke.modifiers.shift {
                    buttons.len()
                } else {
                    1
                };
                let next = (position + step) % (buttons.len() + 1);
                browser.button = next.checked_sub(1).map(|idx| buttons[idx]);
                cx.notify();
            }
            "enter" if !event.is_held => {
                if let Some(action) = browser.button {
                    self.session_log_action(action, cx);
                } else if browser.find.is_some() {
                    let action = if event.keystroke.modifiers.shift {
                        Action::PrevHit
                    } else {
                        Action::NextHit
                    };
                    self.session_log_action(action, cx);
                } else if list {
                    let index = browser.cursor;
                    self.preview_session_log(index, cx);
                }
            }
            "up" | "down" if list => {
                let count = browser.filtered().count();
                browser.cursor = if key == "up" {
                    browser.cursor.saturating_sub(1)
                } else {
                    (browser.cursor + 1).min(count.saturating_sub(1))
                };
                browser.button = None;
                if browser.cursor.is_multiple_of(PAGE_ROWS) {
                    browser.scroll.set_offset(Default::default());
                } else {
                    browser.reveal.set(true);
                }
                cx.notify();
            }
            "pageup" | "pagedown" | "up" | "down" => {
                scroll_by_key(&browser.scroll, key);
                cx.notify();
            }
            _ => {
                if event.keystroke.modifiers.secondary() {
                    return false;
                }
                return (!list && browser.find.is_none())
                    || !browser.search.read(cx).focus_handle().is_focused(window);
            }
        }
        true
    }

    /// Renders the non-blocking Session Logs workspace (`Destination::Logs`) inside the
    /// workspace inset sheet without blocking other tabs or sidebar navigation (R2).
    pub(super) fn session_logs_workspace_page(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let Some(browser) = self.log_browser.as_ref() else {
            let strings = copy::session_logs_for(self.workspace.locale());
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            let empty = div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .bg(theme::swatch(palette::SURFACE))
                .p(metrics.space(spacing::BASE))
                .debug_selector(|| "logs.browser".to_owned())
                .child(components::empty_state(
                    Icon::Clock,
                    wb.nav_logs_label,
                    Some(SharedString::from(strings.empty)),
                    None,
                    metrics,
                ));
            return super::workspace_inset_sheet(
                empty,
                true,
                Some("logs.workspace.sheet"),
                metrics,
            );
        };
        let ux = copy::ux_for(self.workspace.locale());
        let strings = copy::session_logs_for(self.workspace.locale());
        let (header, subtitle) = self.modal_header(
            Some(Icon::Clock),
            ux.terminal_log_history.trim_end_matches('…').to_owned(),
            None,
            "logs.close",
            cx,
            Self::close_session_logs,
        );
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::BASE))
            .pb(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT));
        let muted = theme::swatch(palette::TEXT_SECONDARY);
        let caption = || {
            div()
                .text_size(metrics.caption_size())
                .text_color(muted)
                .min_w_0()
        };
        let mut footer = components::modal_footer(metrics);
        let actions = browser.actions();
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let button = |action: Action| {
            let (id, label, active) = match action {
                Action::Find => (
                    "logs.find",
                    if zh { "查找正文" } else { "Find in log" },
                    false,
                ),
                Action::EndFind => (
                    "logs.end_find",
                    if zh { "取消查找" } else { "Cancel search" },
                    false,
                ),
                Action::PrevHit => (
                    "logs.prev_hit",
                    if zh { "上一处" } else { "Previous match" },
                    false,
                ),
                Action::NextHit => (
                    "logs.next_hit",
                    if zh { "下一处" } else { "Next match" },
                    false,
                ),
                Action::Filter => (
                    "logs.scope",
                    if browser.filter {
                        strings.current
                    } else {
                        strings.all_hosts
                    },
                    browser.filter,
                ),
                Action::Back => ("logs.back", strings.back, false),
                Action::Options => ("logs.options", strings.options, false),
                Action::ChooseFolder => ("logs.choose", strings.folder, false),
                Action::Format(false) => ("logs.plain", strings.plain, !browser.logs.raw),
                Action::Format(true) => ("logs.raw", strings.raw, browser.logs.raw),
                Action::Previous => ("logs.previous", strings.previous, false),
                Action::Next => ("logs.next", strings.next, false),
                Action::Open => ("logs.open", strings.open, false),
                Action::Reveal => ("logs.reveal", strings.reveal, false),
                Action::Forget => ("logs.forget", strings.forget, false),
            };
            let variant = if active || action == Action::Open {
                Variant::Primary
            } else {
                Variant::Secondary
            };
            components::compact_button(label, variant, metrics)
                .id(id)
                .debug_selector(move || id.to_owned())
                .when(browser.button == Some(action), |button| {
                    button
                        .border_1()
                        .border_color(theme::swatch(palette::FOCUS_RING))
                })
                .on_click(cx.listener(move |view, _, _, cx| view.session_log_action(action, cx)))
        };
        match &browser.page {
            Page::List => {
                let count = browser.filtered().count();
                let mut bar = div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "logs.search".into())
                            .child(browser.search.clone()),
                    );
                if actions.contains(&Action::Filter) {
                    bar = bar.child(button(Action::Filter));
                }
                body = body.child(bar.child(button(Action::Options)));
                if count == 0 {
                    body = body.child(
                        caption()
                            .py(metrics.scale(spacing::LOOSE))
                            .whitespace_normal()
                            .child(if browser.logs.entries.is_empty() {
                                strings.empty
                            } else {
                                strings.no_match
                            }),
                    );
                }
                let first = browser.cursor / PAGE_ROWS * PAGE_ROWS;
                for (index, entry) in browser.filtered().enumerate().skip(first).take(PAGE_ROWS) {
                    let (status, tone) = match entry.outcome {
                        LogOutcome::Saved => (strings.saved, Tone::Positive),
                        LogOutcome::Partial(_) => (strings.partial, Tone::Warning),
                        LogOutcome::Failed => (strings.failed, Tone::Danger),
                        LogOutcome::Unfinished if self.panes.iter().any(|pane| {
                            matches!(&pane.content, PaneContent::Terminal(terminal) if terminal.read(cx).logging().is_some_and(|(path, _)| path == entry.path))
                        }) => (ux.terminal_log_indicator, Tone::Accent),
                        LogOutcome::Unfinished => (strings.unfinished, Tone::Warning),
                    };
                    let format = if entry.raw {
                        strings.raw
                    } else {
                        strings.plain
                    };
                    let when = crate::app::hosts::format_unix(entry.started_at);
                    let row_index = index - first;
                    let selector = format!("logs.row.{row_index}");
                    let reveal = browser.reveal.clone();
                    let scroll = browser.scroll.clone();
                    body = body.child(
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .relative()
                            .flex()
                            .flex_none()
                            .items_center()
                            .w_full()
                            .min_w_0()
                            .gap(metrics.scale(spacing::TIGHT))
                            .p(metrics.space(spacing::TIGHT))
                            .rounded(metrics.radius_medium())
                            .cursor_pointer()
                            .hover(|row| row.bg(theme::swatch(palette::SURFACE_HOVER)))
                            .when(index == browser.cursor, |row| {
                                row.bg(theme::swatch(palette::SURFACE_SELECTED)).child(
                                    gpui::canvas(
                                        move |bounds, window, _cx| {
                                            let area = scroll.bounds();
                                            if area.size.height <= px(0.0) || !reveal.replace(false)
                                            {
                                                return;
                                            }
                                            let delta = (area.top() - bounds.top()).max(px(0.0))
                                                - (bounds.bottom() - area.bottom()).max(px(0.0));
                                            if delta != px(0.0) {
                                                let mut offset = scroll.offset();
                                                offset.y += delta;
                                                scroll.set_offset(offset);
                                                window.refresh();
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(metrics.medium_weight())
                                            .child(entry.source.clone()),
                                    )
                                    .child(
                                        caption()
                                            .font_family(terminal::monospace_family())
                                            .truncate()
                                            .child(entry.target.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_none()
                                    .items_end()
                                    .child(
                                        caption()
                                            .whitespace_nowrap()
                                            .debug_selector(move || {
                                                format!("logs.time.{row_index}")
                                            })
                                            .child(when),
                                    )
                                    .child(caption().whitespace_nowrap().child(format)),
                            )
                            .child(components::chip(status, tone, metrics))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.preview_session_log(index, cx)
                            })),
                    );
                }
                footer = footer.child(caption().whitespace_nowrap().mr_auto().child(format!(
                    "{} · {}/{}",
                    strings.local,
                    first / PAGE_ROWS + 1,
                    count.div_ceil(PAGE_ROWS).max(1)
                )));
                for action in [Action::Previous, Action::Next] {
                    if actions.contains(&action) {
                        footer = footer.child(button(action));
                    }
                }
            }
            Page::Options => {
                let path = browser.logs.directory(self.store.root());
                body = body
                    .child(
                        div()
                            .font_weight(metrics.medium_weight())
                            .child(strings.options),
                    )
                    .child(caption().whitespace_normal().child(strings.privacy))
                    .child(
                        div()
                            .flex()
                            .gap(metrics.scale(spacing::HALF))
                            .child(button(Action::Format(false)))
                            .child(button(Action::Format(true))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .child(
                                caption()
                                    .flex_1()
                                    .whitespace_normal()
                                    .child(path.display().to_string()),
                            )
                            .child(button(Action::ChooseFolder)),
                    );
                footer = footer.child(button(Action::Back));
            }
            Page::Preview(preview) if browser.find.is_some() => {
                let find = browser.find.as_ref().unwrap();
                body = body
                    .child(caption().truncate().child(format!(
                        "{} · {}",
                        preview.entry.source, preview.entry.target
                    )))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .flex_none()
                            .h(metrics.control_height())
                            .debug_selector(|| "logs.find_field".into())
                            .child(browser.search.clone()),
                    );
                let label = match &find.result {
                    None if find.query.is_empty() => {
                        if zh {
                            "仅查找当前记录的可见正文"
                        } else {
                            "Search visible text in this log only"
                        }
                    }
                    None => {
                        if zh {
                            "正在查找…"
                        } else {
                            "Searching…"
                        }
                    }
                    Some(Ok(None)) => {
                        if zh {
                            "没有匹配的正文"
                        } else {
                            "No matching text"
                        }
                    }
                    Some(Err(find::Failure::Unavailable)) => {
                        if zh {
                            "文件已更改或不可用，请重新打开"
                        } else {
                            "File changed or unavailable. Reopen the log."
                        }
                    }
                    Some(Err(find::Failure::Interrupted)) => {
                        if zh {
                            "读取中断，请重试"
                        } else {
                            "Reading interrupted. Try again."
                        }
                    }
                    Some(Ok(Some(_))) => "",
                };
                if let Some(Ok(Some(hit))) = &find.result {
                    let mut row = div()
                        .flex()
                        .flex_none()
                        .h(metrics.compact_control_height())
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .child(caption().mr_auto().child(format!(
                            "{} / {} · #{}",
                            hit.index + 1,
                            hit.total,
                            hit.page
                        )));
                    if hit.total > 1 {
                        row = row
                            .child(button(Action::PrevHit))
                            .child(button(Action::NextHit));
                    }
                    body = body.child(row).child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p(metrics.space(spacing::TIGHT))
                            .bg(theme::swatch(palette::CANVAS))
                            .rounded(metrics.radius_medium())
                            .text_size(metrics.label_size())
                            .font_family(terminal::monospace_family())
                            .whitespace_normal()
                            .debug_selector(|| "logs.hit".into())
                            .child(components::highlighted_text(
                                hit.text.clone(),
                                vec![hit.highlight.clone()],
                            )),
                    );
                } else {
                    body = body.child(
                        caption()
                            .whitespace_normal()
                            .debug_selector(|| "logs.find_status".into())
                            .child(label),
                    );
                }
                footer = footer
                    .child(button(Action::Back))
                    .child(button(Action::EndFind));
            }
            Page::Preview(preview) => {
                if preview.text.is_ok() {
                    body = body.child(div().flex().child(button(Action::Find)));
                }
                let location = preview.entry.path.display().to_string();
                body = body
                    .child(
                        div()
                            .w_full()
                            .whitespace_normal()
                            .font_weight(metrics.medium_weight())
                            .debug_selector(|| "logs.source".into())
                            .child(preview.entry.source.clone()),
                    )
                    .child(
                        caption()
                            .w_full()
                            .whitespace_normal()
                            .font_family(terminal::monospace_family())
                            .debug_selector(|| "logs.target".into())
                            .child(preview.entry.target.clone()),
                    )
                    .child(caption().w_full().whitespace_normal().child(location));
                if preview.more || preview.offset != 0 {
                    let mut pages = div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::HALF))
                        .child(caption().child(format!("#{}", preview.offset / PAGE_BYTES + 1)));
                    for action in [Action::Previous, Action::Next] {
                        if actions.contains(&action) {
                            pages = pages.child(button(action));
                        }
                    }
                    body = body.child(pages);
                }
                let text = match &preview.text {
                    Ok(text) if text.is_empty() => strings.no_output.to_owned(),
                    Ok(text) => text.clone(),
                    Err(error) => format!("{} · {error}", strings.unavailable),
                };
                body = body.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(metrics.space(spacing::TIGHT))
                        .bg(theme::swatch(palette::CANVAS))
                        .rounded(metrics.radius_medium())
                        .text_size(metrics.label_size())
                        .font_family(terminal::monospace_family())
                        .whitespace_normal()
                        .debug_selector(|| "logs.preview".into())
                        .child(text),
                );
                for action in [Action::Back, Action::Forget, Action::Reveal, Action::Open] {
                    if actions.contains(&action) {
                        footer = footer.child(button(action));
                    }
                }
            }
        }
        let scroll_body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id("logs.browser.body")
                    .debug_selector(|| "logs.browser.body".to_owned())
                    .track_scroll(&browser.scroll)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(subtitle)
                    .child(body),
            );
        let surface = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "logs.browser".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .child(header)
                    .children(self.log_notices(browser.opened_after_toast)),
            )
            .child(scroll_body)
            .child(footer.flex_none().w_full());
        super::workspace_inset_sheet(surface, true, Some("logs.workspace.sheet"), metrics)
    }
}
