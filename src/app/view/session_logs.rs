//! Non-blocking virtualized Session Logs workspace (`Destination::Logs`, R2, R4).
//!
//! Replaces 5-row / 4 KiB manual paging with a `uniform_list` log catalog and a
//! line-indexed virtualized continuous viewer supporting multi-MB logs and live search.

use super::*;
use shellune_storage::session_logs::{
    LogEntry, LogFileIndex, LogOutcome, MAX_INDEXED_LINE_BYTES, SessionLogs,
};
use shellune_terminal::{LogFormat, LogReport, PlainText};
use std::cell::RefCell;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

mod find;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Chunk size used by `find::scan` when streaming decoded log searches.
const PAGE_BYTES: u64 = 4096;
/// Streaming read chunk size when decoding raw ANSI/OSC logs into display lines.
const DECODE_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum height of the `logs.hit` match card above the continuous viewer.
const HIT_CARD_MAX_HEIGHT: f32 = 96.0;
/// Width of the monospace line-number gutter in the continuous log viewer.
const LINE_GUTTER_WIDTH: f32 = 56.0;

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

/// Backing line store for a log opened in the continuous virtualized viewer (R4).
enum LogContent {
    /// Plain log with zero ANSI/OSC escape bytes: visible lines stream directly from
    /// disk on demand via `LogFileIndex` (zero text RAM for multi-MB logs).
    Indexed {
        index: LogFileIndex,
        cache: RefCell<Option<(Range<usize>, Vec<String>)>>,
    },
    /// Raw log containing ANSI/OSC escape sequences: streamed through `PlainText` so
    /// arbitrarily long control strings spanning chunks are stripped cleanly.
    Decoded { lines: Vec<String>, file_len: u64 },
}

impl LogContent {
    fn open(path: &Path) -> std::io::Result<Self> {
        let index = LogFileIndex::build(path)?;
        if !index.has_escape() {
            return Ok(Self::Indexed {
                index,
                cache: RefCell::new(None),
            });
        }
        let file_len = index.file_len();
        let mut file = std::fs::File::open(path)?;
        let mut parser = PlainText::default();
        let mut buf = vec![0u8; DECODE_CHUNK_BYTES];
        let mut lines: Vec<String> = Vec::new();
        let mut current = String::new();
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let decoded = parser.feed(&buf[..n]);
            append_decoded_lines(&decoded, &mut current, &mut lines);
        }
        if !current.is_empty() {
            push_wrapped_line(&current, &mut lines);
        }
        Ok(Self::Decoded { lines, file_len })
    }

    fn line_count(&self) -> usize {
        match self {
            Self::Indexed { index, .. } => index.line_count(),
            Self::Decoded { lines, .. } => lines.len(),
        }
    }

    fn file_len(&self) -> u64 {
        match self {
            Self::Indexed { index, .. } => index.file_len(),
            Self::Decoded { file_len, .. } => *file_len,
        }
    }

    fn read_range(&self, range: Range<usize>) -> Result<Vec<String>, String> {
        let total = self.line_count();
        let start = range.start.min(total);
        let end = range.end.min(total);
        if start >= end {
            return Ok(Vec::new());
        }
        match self {
            Self::Indexed { index, cache } => {
                if let Some((cached_range, cached_lines)) = cache.borrow().as_ref()
                    && cached_range.start <= start
                    && cached_range.end >= end
                {
                    let offset = start - cached_range.start;
                    return Ok(cached_lines[offset..offset + (end - start)].to_vec());
                }
                let fetch_start = start.saturating_sub(32);
                let fetch_end = (end + 32).min(total);
                let fetched = index
                    .read_lines(fetch_start, fetch_end - fetch_start)
                    .map_err(|error| error.to_string())?;
                let slice_start = start.saturating_sub(fetch_start);
                let slice_end = (slice_start + (end - start)).min(fetched.len());
                let result = fetched[slice_start..slice_end].to_vec();
                *cache.borrow_mut() = Some((fetch_start..fetch_start + fetched.len(), fetched));
                Ok(result)
            }
            Self::Decoded { lines, .. } => Ok(lines[start..end].to_vec()),
        }
    }

    /// Finds the approximate line index corresponding to a 1-based 4 KiB page offset from `find::scan`.
    fn line_for_page(&self, page: u64) -> usize {
        let total = self.line_count();
        if total == 0 {
            return 0;
        }
        let target_byte = page.saturating_sub(1).saturating_mul(PAGE_BYTES);
        match self {
            Self::Indexed { index, .. } => {
                let mut lo = 0;
                let mut hi = total;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if index.line_offset(mid).unwrap_or(u64::MAX) < target_byte {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo.min(total.saturating_sub(1))
            }
            Self::Decoded { file_len, .. } => {
                if *file_len == 0 {
                    0
                } else {
                    let ratio = (target_byte as f64 / *file_len as f64).clamp(0.0, 1.0);
                    ((ratio * total as f64) as usize).min(total.saturating_sub(1))
                }
            }
        }
    }

    /// Joined text snapshot for unit/UI tests (capped to keep multi-MB tests fast).
    #[cfg(test)]
    fn joined_preview_for_test(&self) -> String {
        let count = self.line_count().min(256);
        self.read_range(0..count).unwrap_or_default().join("\n")
    }
}

fn append_decoded_lines(chunk: &str, current: &mut String, out: &mut Vec<String>) {
    let mut rest = chunk;
    while let Some(nl) = rest.find('\n') {
        current.push_str(&rest[..nl]);
        if current.ends_with('\r') {
            current.pop();
        }
        push_wrapped_line(current, out);
        current.clear();
        rest = &rest[nl + 1..];
    }
    current.push_str(rest);
}

fn push_wrapped_line(line: &str, out: &mut Vec<String>) {
    if line.is_empty() {
        out.push(String::new());
        return;
    }
    let mut start = 0;
    while start < line.len() {
        let end = (start + MAX_INDEXED_LINE_BYTES).min(line.len());
        let split = if end == line.len() {
            end
        } else {
            let mut boundary = end;
            while boundary > start && !line.is_char_boundary(boundary) {
                boundary -= 1;
            }
            if boundary == start {
                line.ceil_char_boundary(start + 1)
            } else {
                boundary
            }
        };
        out.push(line[start..split].to_owned());
        start = split;
    }
}

struct Preview {
    entry: LogEntry,
    stamp: Option<find::Stamp>,
    content: Result<Rc<LogContent>, String>,
    read_error: Option<String>,
    viewer_scroll: gpui::UniformListScrollHandle,
    #[cfg(test)]
    cached_test_text: Option<String>,
}

fn check_file(path: &Path) -> std::io::Result<()> {
    if !path.symlink_metadata()?.is_file() || path.extension().is_none_or(|ext| ext != "log") {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn format_byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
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
    Refresh,
    Options,
    Back,
    ChooseFolder,
    Format(bool),
    Open,
    Reveal,
    Forget,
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
    list_scroll: gpui::UniformListScrollHandle,
    scroll: gpui::ScrollHandle,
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
                if preview.content.is_ok() && preview.read_error.is_none() {
                    actions.extend([Action::Find, Action::Open, Action::Reveal]);
                } else {
                    actions.push(Action::Refresh);
                }
                actions.push(Action::Forget);
                actions.push(Action::Back);
            }
        }
        actions
    }

    fn preview(&mut self, entry: LogEntry) {
        let stamp = find::Stamp::at(&entry.path);
        let content = LogContent::open(&entry.path)
            .map(Rc::new)
            .map_err(|error| error.to_string());
        #[cfg(test)]
        let cached_test_text = content.as_ref().ok().map(|c| c.joined_preview_for_test());
        self.page = Page::Preview(Box::new(Preview {
            entry,
            stamp,
            content,
            read_error: None,
            viewer_scroll: gpui::UniformListScrollHandle::new(),
            #[cfg(test)]
            cached_test_text,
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
        self.list_scroll
            .scroll_to_item(self.cursor, gpui::ScrollStrategy::Center);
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

    /// Returns the effective `(directory, raw)` session log settings, caching the last read
    /// from `session_logs.json` so Settings rendering does not hit disk on every frame (R9).
    pub(super) fn session_logs_prefs_cached(&self) -> (PathBuf, bool) {
        if let Some((dir, raw)) = self.session_logs_prefs.borrow().as_ref() {
            let resolved = dir
                .clone()
                .unwrap_or_else(|| SessionLogs::default().directory(self.store.root()));
            return (resolved, *raw);
        }
        let logs = SessionLogs::load(self.store.root()).unwrap_or_default();
        let resolved = logs.directory(self.store.root());
        let raw = logs.raw;
        *self.session_logs_prefs.borrow_mut() = Some((logs.directory, raw));
        (resolved, raw)
    }

    /// Updates the default session log recording format (`false` = plain text, `true` = raw ANSI)
    /// directly in `session_logs.json` (R9).
    pub(super) fn set_session_logs_raw(&mut self, raw: bool, cx: &mut Context<Self>) {
        self.update_session_logs(|logs| logs.raw = raw, cx);
    }

    /// Prompts for a local folder to store future recorded session logs (R9).
    pub(super) fn choose_session_logs_folder(&mut self, cx: &mut Context<Self>) {
        let answer = crate::app::file_prompt::choose_paths(
            cx,
            crate::app::file_prompt::PathRequest::DIRECTORY,
        );
        cx.spawn(async move |this, cx| {
            let Ok(Some(paths)) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.update_session_logs(|logs| logs.directory = Some(path), cx);
            });
        })
        .detach();
    }

    fn update_session_logs(&mut self, edit: impl FnOnce(&mut SessionLogs), cx: &mut Context<Self>) {
        match SessionLogs::update(self.store.root(), edit) {
            Ok(logs) => {
                *self.session_logs_prefs.borrow_mut() = Some((logs.directory.clone(), logs.raw));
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
        *self.session_logs_prefs.borrow_mut() = Some((logs.directory.clone(), logs.raw));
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
                    browser
                        .list_scroll
                        .scroll_to_item(0, gpui::ScrollStrategy::Top);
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
            list_scroll: gpui::UniformListScrollHandle::new(),
            scroll: gpui::ScrollHandle::new(),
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
            matches!(&browser.page, Page::Preview(p) if p.content.is_err())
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
    pub(crate) fn log_line_count_for_test(&self) -> Option<usize> {
        let browser = self.log_browser.as_ref()?;
        let Page::Preview(preview) = &browser.page else {
            return None;
        };
        preview.content.as_ref().ok().map(|c| c.line_count())
    }

    #[cfg(test)]
    pub(crate) fn log_viewer_scroll_y_for_test(&self) -> Option<f32> {
        let browser = self.log_browser.as_ref()?;
        let Page::Preview(preview) = &browser.page else {
            return None;
        };
        let y = preview.viewer_scroll.0.borrow().base_handle.offset().y;
        Some(f32::from(y))
    }

    #[cfg(test)]
    pub(crate) fn log_read_error_for_test(&self) -> Option<&str> {
        let browser = self.log_browser.as_ref()?;
        let Page::Preview(preview) = &browser.page else {
            return None;
        };
        preview
            .content
            .as_ref()
            .err()
            .or(preview.read_error.as_ref())
            .map(String::as_str)
    }

    #[cfg(test)]
    pub(crate) fn log_find_open_for_test(&self) -> bool {
        self.log_browser
            .as_ref()
            .is_some_and(|browser| browser.find.is_some())
    }

    #[cfg(test)]
    pub(crate) fn session_logs_for_test(&self) -> Option<(usize, Option<&str>)> {
        let browser = self.log_browser.as_ref()?;
        let text = if let Page::Preview(preview) = &browser.page {
            Some(match &preview.content {
                Ok(_) => preview.cached_test_text.as_deref().unwrap_or(""),
                Err(err) => err.as_str(),
            })
        } else {
            None
        };
        Some((browser.filtered().count(), text))
    }

    /// Layered Escape handler invoked by `dismiss_window_overlay` below floating menus,
    /// popovers, bottom drawer, and left-sidebar overlay (T2-A2 review fix, R2, R4).
    pub(super) fn escape_session_logs(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(browser) = self.log_browser.as_ref() else {
            return false;
        };
        if browser.find.is_some() {
            self.session_log_action(Action::EndFind, cx);
        } else if !matches!(browser.page, Page::List) {
            self.session_log_action(Action::Back, cx);
        } else {
            self.close_session_logs(cx);
        }
        true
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
                if let Some(browser) = view.log_browser.as_mut()
                    && let Some(find) = browser.find.as_mut()
                    && Arc::ptr_eq(&token, &find.cancel)
                {
                    if let Ok(Some(hit)) = &result
                        && let Page::Preview(preview) = &browser.page
                        && let Ok(content) = &preview.content
                    {
                        let target_line = content.line_for_page(hit.page);
                        preview
                            .viewer_scroll
                            .scroll_to_item(target_line, gpui::ScrollStrategy::Center);
                    }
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
                    || !matches!(&browser.page, Page::Preview(p) if p.content.is_ok())
                {
                    return;
                }
                let field = cx.new(|cx| {
                    let mut field = TextField::new(strings.find_button, cx);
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
            Action::Refresh => {
                if let Page::Preview(preview) = &browser.page {
                    let entry = preview.entry.clone();
                    browser.end_find();
                    browser.preview(entry);
                }
            }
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
            browser.preview(entry);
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
        // Escape is intentionally NOT consumed here so `dismiss_window_overlay` handles
        // floating menus, popovers, bottom drawer, and left-sidebar overlay before
        // stepping through `Destination::Logs` (EndFind -> Back -> close_session_logs).
        if key == "escape" {
            return false;
        }
        match key {
            "f" if event.keystroke.modifiers.secondary()
                && event.keystroke.modifiers.number_of_modifiers() == 1
                && matches!(browser.page, Page::Preview(_)) =>
            {
                self.session_log_action(Action::Find, cx);
            }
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
                browser
                    .list_scroll
                    .scroll_to_item(browser.cursor, gpui::ScrollStrategy::Center);
                cx.notify();
            }
            "pageup" | "pagedown" | "up" | "down" => {
                match &browser.page {
                    Page::Preview(preview) => {
                        let base = preview.viewer_scroll.0.borrow().base_handle.clone();
                        scroll_by_key(&base, key);
                    }
                    Page::List => {
                        let base = browser.list_scroll.0.borrow().base_handle.clone();
                        scroll_by_key(&base, key);
                    }
                    Page::Options => {
                        scroll_by_key(&browser.scroll, key);
                    }
                }
                cx.notify();
            }
            "home" | "end"
                if !list
                    && (browser.find.is_none()
                        || !browser.search.read(cx).focus_handle().is_focused(window)) =>
            {
                match &browser.page {
                    Page::Preview(preview) => {
                        let base = preview.viewer_scroll.0.borrow().base_handle.clone();
                        scroll_by_key(&base, key);
                    }
                    Page::Options => {
                        scroll_by_key(&browser.scroll, key);
                    }
                    Page::List => {}
                }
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

    /// Renders the non-blocking Session Logs workspace (`Destination::Logs`) with a
    /// virtualized `uniform_list` catalog and continuous line-indexed viewer (R2, R4).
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
        let muted = theme::swatch(palette::TEXT_SECONDARY);
        let caption = || {
            div()
                .text_size(metrics.caption_size())
                .text_color(muted)
                .min_w_0()
        };
        let mut footer = components::modal_footer(metrics);
        let actions = browser.actions();
        let button = |action: Action| {
            let (id, label, active) = match action {
                Action::Find => ("logs.find", strings.find_button, false),
                Action::EndFind => ("logs.end_find", strings.find_cancel, false),
                Action::PrevHit => ("logs.prev_hit", strings.find_prev, false),
                Action::NextHit => ("logs.next_hit", strings.find_next, false),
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
                Action::Refresh => ("logs.refresh", strings.refresh, false),
                Action::Options => ("logs.options", strings.options, false),
                Action::ChooseFolder => ("logs.choose", strings.folder, false),
                Action::Format(false) => ("logs.plain", strings.plain, !browser.logs.raw),
                Action::Format(true) => ("logs.raw", strings.raw, browser.logs.raw),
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
                .h(metrics.hit_target())
                .when(browser.button == Some(action), |button| {
                    button
                        .border_1()
                        .border_color(theme::swatch(palette::FOCUS_RING))
                })
                .on_click(cx.listener(move |view, _, _, cx| view.session_log_action(action, cx)))
        };

        let main_content: gpui::AnyElement = match &browser.page {
            Page::List => {
                let entries: Vec<LogEntry> = browser.filtered().cloned().collect();
                let count = entries.len();
                let mut bar = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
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
                bar = bar.child(button(Action::Options));

                let list_area: gpui::AnyElement = if count == 0 {
                    div()
                        .id("logs.browser.body")
                        .debug_selector(|| "logs.browser.body".to_owned())
                        .flex_1()
                        .min_h_0()
                        .py(metrics.space(spacing::LOOSE))
                        .child(caption().whitespace_normal().child(
                            if browser.logs.entries.is_empty() {
                                strings.empty
                            } else {
                                strings.no_match
                            },
                        ))
                        .into_any_element()
                } else {
                    let entries_rc = Rc::new(entries);
                    let cursor = browser.cursor;
                    let active_paths: Rc<std::collections::HashSet<PathBuf>> = Rc::new(
                        self.panes
                            .iter()
                            .filter_map(|pane| match &pane.content {
                                PaneContent::Terminal(terminal) => terminal
                                    .read(cx)
                                    .logging()
                                    .map(|(path, _)| path.to_path_buf()),
                                _ => None,
                            })
                            .collect(),
                    );
                    let list = gpui::uniform_list(
                        "logs.catalog.list",
                        count,
                        cx.processor(move |_view, range: Range<usize>, _window, cx| {
                            let entries_rc = entries_rc.clone();
                            let active_paths = active_paths.clone();
                            range
                                .map(move |index| {
                                    let entry = &entries_rc[index];
                                    let (status, tone) = match entry.outcome {
                                        LogOutcome::Saved => (strings.saved, Tone::Positive),
                                        LogOutcome::Partial(_) => (strings.partial, Tone::Warning),
                                        LogOutcome::Failed => (strings.failed, Tone::Danger),
                                        LogOutcome::Unfinished
                                            if active_paths.contains(&entry.path) =>
                                        {
                                            (ux.terminal_log_indicator, Tone::Accent)
                                        }
                                        LogOutcome::Unfinished => {
                                            (strings.unfinished, Tone::Warning)
                                        }
                                    };
                                    let format = if entry.raw {
                                        strings.raw
                                    } else {
                                        strings.plain
                                    };
                                    let when = crate::app::hosts::format_unix(entry.started_at);
                                    let selector = format!("logs.row.{index}");
                                    div()
                                        .id(SharedString::from(selector.clone()))
                                        .debug_selector(move || selector.clone())
                                        .flex()
                                        .items_center()
                                        .w_full()
                                        .min_w_0()
                                        .gap(metrics.space(spacing::TIGHT))
                                        .p(metrics.space(spacing::TIGHT))
                                        .rounded(metrics.radius_medium())
                                        .cursor_pointer()
                                        .hover(|row| row.bg(theme::swatch(palette::SURFACE_HOVER)))
                                        .when(index == cursor, |row| {
                                            row.bg(theme::swatch(palette::SURFACE_SELECTED))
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
                                                    div()
                                                        .text_size(metrics.caption_size())
                                                        .text_color(muted)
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
                                                    div()
                                                        .text_size(metrics.caption_size())
                                                        .text_color(muted)
                                                        .whitespace_nowrap()
                                                        .debug_selector(move || {
                                                            format!("logs.time.{index}")
                                                        })
                                                        .child(when),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(metrics.caption_size())
                                                        .text_color(muted)
                                                        .whitespace_nowrap()
                                                        .child(format),
                                                ),
                                        )
                                        .child(components::chip(status, tone, metrics))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.preview_session_log(index, cx)
                                        }))
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(browser.list_scroll.clone())
                    .flex_1()
                    .w_full()
                    .min_h_0();
                    div()
                        .id("logs.browser.body")
                        .debug_selector(|| "logs.browser.body".to_owned())
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(list)
                        .into_any_element()
                };

                footer = footer.child(
                    caption()
                        .whitespace_nowrap()
                        .mr_auto()
                        .child(format!("{} · {count}", strings.local)),
                );

                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .px(metrics.space(spacing::BASE))
                    .pb(metrics.space(spacing::SNUG))
                    .gap(metrics.space(spacing::TIGHT))
                    .child(bar)
                    .child(list_area)
                    .into_any_element()
            }
            Page::Options => {
                let path = browser.logs.directory(self.store.root());
                footer = footer.child(button(Action::Back));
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
                    .px(metrics.space(spacing::BASE))
                    .pb(metrics.space(spacing::SNUG))
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .font_weight(metrics.medium_weight())
                            .child(strings.options),
                    )
                    .child(caption().whitespace_normal().child(strings.privacy))
                    .child(
                        div()
                            .flex()
                            .gap(metrics.space(spacing::HALF))
                            .child(button(Action::Format(false)))
                            .child(button(Action::Format(true))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                caption()
                                    .flex_1()
                                    .whitespace_normal()
                                    .child(path.display().to_string()),
                            )
                            .child(button(Action::ChooseFolder)),
                    )
                    .into_any_element()
            }
            Page::Preview(preview) => {
                let mut container = div()
                    .id("logs.browser.body")
                    .debug_selector(|| "logs.browser.body".to_owned())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .px(metrics.space(spacing::BASE))
                    .pb(metrics.space(spacing::SNUG))
                    .gap(metrics.space(spacing::TIGHT));

                if let Some(find) = &browser.find {
                    container = container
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
                        None if find.query.is_empty() => strings.find_hint,
                        None => strings.find_searching,
                        Some(Ok(None)) => strings.find_no_match,
                        Some(Err(find::Failure::Unavailable)) => strings.find_unavailable,
                        Some(Err(find::Failure::Interrupted)) => strings.find_interrupted,
                        Some(Ok(Some(_))) => "",
                    };
                    if let Some(Ok(Some(hit))) = &find.result {
                        let mut row = div()
                            .flex()
                            .flex_none()
                            .min_h(metrics.hit_target())
                            .items_center()
                            .gap(metrics.space(spacing::HALF))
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
                        container = container.child(row).child(
                            div()
                                .flex_none()
                                .w_full()
                                .min_w_0()
                                .max_h(metrics.scale(HIT_CARD_MAX_HEIGHT))
                                .overflow_hidden()
                                .p(metrics.space(spacing::TIGHT))
                                .bg(theme::swatch(palette::CANVAS))
                                .border_1()
                                .border_color(theme::swatch(palette::ACCENT))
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
                        container = container.child(
                            caption()
                                .flex_none()
                                .whitespace_normal()
                                .debug_selector(|| "logs.find_status".into())
                                .child(label),
                        );
                    }
                    footer = footer
                        .child(button(Action::Back))
                        .child(button(Action::EndFind));
                } else {
                    let location = preview.entry.path.display().to_string();
                    let meta_bar = div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.space(spacing::HALF))
                                .when(
                                    preview.content.is_ok() && preview.read_error.is_none(),
                                    |bar| bar.child(button(Action::Find)),
                                )
                                .when_some(preview.content.as_ref().ok(), |bar, content| {
                                    let lines_chip = copy::fill(
                                        strings.lines_count,
                                        &[("lines", &content.line_count().to_string())],
                                    );
                                    bar.child(components::chip(
                                        SharedString::from(lines_chip),
                                        Tone::Neutral,
                                        metrics,
                                    ))
                                    .child(components::chip(
                                        SharedString::from(format_byte_size(content.file_len())),
                                        Tone::Neutral,
                                        metrics,
                                    ))
                                }),
                        );
                    container = container
                        .child(meta_bar)
                        .child(
                            div()
                                .flex_none()
                                .w_full()
                                .whitespace_normal()
                                .font_weight(metrics.medium_weight())
                                .debug_selector(|| "logs.source".into())
                                .child(preview.entry.source.clone()),
                        )
                        .child(
                            caption()
                                .flex_none()
                                .w_full()
                                .whitespace_normal()
                                .font_family(terminal::monospace_family())
                                .debug_selector(|| "logs.target".into())
                                .child(preview.entry.target.clone()),
                        )
                        .child(caption().flex_none().w_full().truncate().child(location));
                    for action in [Action::Back, Action::Forget, Action::Reveal, Action::Open] {
                        if actions.contains(&action) {
                            footer = footer.child(button(action));
                        }
                    }
                }

                // Continuous line-indexed virtualized viewer (`uniform_list`).
                let read_error = preview
                    .content
                    .as_ref()
                    .err()
                    .or(preview.read_error.as_ref());
                let viewer: Div = if let Some(error) = read_error {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .p(metrics.space(spacing::BASE))
                        .bg(theme::swatch(palette::CANVAS))
                        .border_1()
                        .border_color(theme::swatch(palette::BORDER))
                        .rounded(metrics.radius_medium())
                        .debug_selector(|| "logs.preview".into())
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(metrics.space(spacing::TIGHT))
                                .p(metrics.space(spacing::TIGHT))
                                .rounded(metrics.radius_medium())
                                .bg(Tone::Danger.chip_background())
                                .border_1()
                                .border_color(theme::faded(Tone::Danger.text(), 0.25))
                                .debug_selector(|| "logs.read_error".into())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(metrics.label_size())
                                        .text_color(Tone::Danger.text())
                                        .font_family(terminal::monospace_family())
                                        .whitespace_normal()
                                        .child(format!("{} · {error}", strings.unavailable)),
                                )
                                .child(button(Action::Refresh)),
                        )
                } else if let Ok(content) = &preview.content {
                    if content.line_count() == 0 {
                        div()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .p(metrics.space(spacing::TIGHT))
                            .bg(theme::swatch(palette::CANVAS))
                            .rounded(metrics.radius_medium())
                            .text_size(metrics.label_size())
                            .text_color(muted)
                            .debug_selector(|| "logs.preview".into())
                            .child(strings.viewer_empty)
                    } else {
                        let line_count = content.line_count();
                        let content_rc = content.clone();
                        let active_query = browser
                            .find
                            .as_ref()
                            .map(|f| f.query.clone())
                            .unwrap_or_default();
                        let viewer_list = gpui::uniform_list(
                            "logs.viewer.list",
                            line_count,
                            cx.processor(move |view, range: Range<usize>, _window, cx| {
                                let lines = match content_rc.read_range(range.clone()) {
                                    Ok(lines) => lines,
                                    Err(error) => {
                                        let changed =
                                            view.log_browser.as_mut().is_some_and(|browser| {
                                                if let Page::Preview(preview) = &mut browser.page
                                                    && preview.read_error.as_deref()
                                                        != Some(error.as_str())
                                                {
                                                    preview.read_error = Some(error.clone());
                                                    return true;
                                                }
                                                false
                                            });
                                        if changed {
                                            let entity = cx.entity_id();
                                            cx.defer(move |cx| cx.notify(entity));
                                        }
                                        return vec![
                                            div()
                                                .flex()
                                                .items_center()
                                                .w_full()
                                                .min_w_0()
                                                .px(metrics.space(spacing::TIGHT))
                                                .text_size(metrics.caption_size())
                                                .text_color(Tone::Danger.text())
                                                .debug_selector(|| "logs.read_error".into())
                                                .child(SharedString::from(format!(
                                                    "{} · {error}",
                                                    strings.unavailable
                                                ))),
                                        ];
                                    }
                                };
                                let query = active_query.as_str();
                                lines
                                    .into_iter()
                                    .enumerate()
                                    .map(|(offset, text)| {
                                        let line_no = range.start + offset + 1;
                                        let matches = find_literal_ranges(&text, query);
                                        let line_body: gpui::AnyElement = if matches.is_empty() {
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(SharedString::from(text))
                                                .into_any_element()
                                        } else {
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(components::highlighted_text(text, matches))
                                                .into_any_element()
                                        };
                                        div()
                                            .flex()
                                            .items_center()
                                            .w_full()
                                            .min_w_0()
                                            .gap(metrics.space(spacing::TIGHT))
                                            .px(metrics.space(spacing::TIGHT))
                                            .font_family(terminal::monospace_family())
                                            .text_size(metrics.caption_size())
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .w(metrics.scale(LINE_GUTTER_WIDTH))
                                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                                    .child(SharedString::from(format!(
                                                        "{line_no}"
                                                    ))),
                                            )
                                            .child(line_body)
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(preview.viewer_scroll.clone())
                        .flex_1()
                        .w_full()
                        .min_h_0();
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .py(metrics.space(spacing::HAIRLINE))
                            .bg(theme::swatch(palette::CANVAS))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .rounded(metrics.radius_medium())
                            .debug_selector(|| "logs.preview".into())
                            .child(viewer_list)
                    }
                } else {
                    div()
                };
                container.child(viewer).into_any_element()
            }
        };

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
                    .children(subtitle)
                    .children(self.log_notices(browser.opened_after_toast)),
            )
            .child(main_content)
            .child(footer.flex_none().w_full());
        super::workspace_inset_sheet(surface, true, Some("logs.workspace.sheet"), metrics)
    }
}

fn find_literal_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while let Some(pos) = text[start..].find(query) {
        let abs = start + pos;
        let end = abs + query.len();
        ranges.push(abs..end);
        start = end;
    }
    ranges
}
