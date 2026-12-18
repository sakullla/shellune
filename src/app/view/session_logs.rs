//! A session's context menu starts a local output log. History and recording
//! options share one transient browser, also reachable without a connection.
use super::*;
use shellune_storage::session_logs::{LogEntry, LogOutcome, SessionLogs};
use shellune_terminal::{LogFormat, LogReport, PlainText};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const PAGE_BYTES: u64 = 4096;
const PAGE_ROWS: usize = 5;

struct Preview {
    entry: LogEntry,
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
    Preview(Preview),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Filter,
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
    pub(super) search: Entity<TextField>,
    query: String,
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
        if matches!(self.page, Page::List) {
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
                if preview.offset > 0 {
                    actions.push(Action::Previous);
                }
                if preview.more {
                    actions.push(Action::Next);
                }
                if preview.text.is_ok() {
                    actions.extend([Action::Open, Action::Reveal]);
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
        let (text, more) = match read_page(&entry.path, offset, &mut parser, resume) {
            Ok((text, more)) => (Ok(text), more),
            Err(error) => (Err(error.to_string()), false),
        };
        self.page = Page::Preview(Preview {
            entry,
            offset,
            more,
            text,
            parser,
        });
        self.scroll.set_offset(Default::default());
        self.button = None;
    }

    fn back(&mut self) {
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
            if let Some(browser) = view.log_browser.as_mut() {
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
        self.field_focus_pending = Some(search.read(cx).focus_handle().clone());
        self.toasts_hovered = false;
        self.toast_cards_hovered.clear();
        self.log_browser = Some(LogBrowser {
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
        cx.notify();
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
        self.restore_focus_pending = true;
        cx.notify();
    }

    fn session_log_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(browser) = self.log_browser.as_mut() else {
            return;
        };
        browser.button = None;
        let strings = copy::session_logs_for(self.workspace.locale());
        match action {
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
        let Some(browser) = self.log_browser.as_mut() else {
            return false;
        };
        let list = matches!(browser.page, Page::List);
        let key = event.keystroke.key.as_str();
        match key {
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
            _ => return !list || !browser.search.read(cx).focus_handle().is_focused(window),
        }
        true
    }

    pub(super) fn session_logs_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let browser = self.log_browser.as_ref()?;
        let metrics = self.metrics();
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
            .px(metrics.scale(spacing::BASE))
            .pb(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT));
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
                            .p(metrics.scale(spacing::TIGHT))
                            .rounded(px(radius::MEDIUM))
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
                footer = footer.child(caption().mr_auto().child(format!(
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
            Page::Preview(preview) => {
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
                        .p(metrics.scale(spacing::TIGHT))
                        .bg(theme::swatch(palette::CANVAS))
                        .rounded(px(radius::MEDIUM))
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
        Some(
            self.modal_with(
                window,
                "logs.browser",
                760.0,
                components::ModalContent {
                    header: div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .child(header)
                        .children(self.log_notices(browser.opened_after_toast)),
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                components::ModalBehaviour {
                    scroll: Some(browser.scroll.clone()),
                    ..Default::default()
                },
            ),
        )
    }
}
