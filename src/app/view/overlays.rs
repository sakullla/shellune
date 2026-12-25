//! The floating layers of the window: the command palette and the tab menu.
//!
//! Both are keyboard-and-pointer shortcuts to things the window can already do; neither
//! holds state of its own beyond what is open and what is highlighted, so every action
//! they run goes through the same methods as the buttons elsewhere.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    App, Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Point, SharedString, Stateful, Window, div, px,
};
use shellune_core::{
    HostConfig, HostId, MAX_TAB_NAME_CHARS, PaneTarget, SessionId, SessionKind, SplitAxis,
    TabAccent, TabId, tab_name_in_limits,
};

use super::shell::ModalContent;
use super::{
    AccentRow, PaneKind, ShelluneView, TabMenuTarget, TabRenameLimit, destination_icon,
    program_label, session_target,
};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::layout::Node;
use crate::app::nav::Destination;
use crate::app::palette::{self, Command, Entry, Group};
use crate::app::snippets::body_preview;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette as colors, spacing};
use crate::app::workspace::UnreadNotices;
use shellune_terminal::paste_preview;

/// A template preview temporarily covers the palette. Keep its actual field so
/// the query, selection and caret survive while the result catalogue is refreshed.
pub(super) struct PaletteReturn {
    field: gpui::Entity<TextField>,
    focus: Option<gpui::WeakFocusHandle>,
    command: Command,
}

/// The tallest the palette's list grows before it scrolls, in logical pixels.
const PALETTE_LIST_MAX_HEIGHT: f32 = 380.0;

/// The edge of one round colour drop in a tab's colour row, before zoom.
const TAB_SWATCH_SIZE: f32 = 16.0;

/// The edge of the check on the chosen drop and of the cross on "no colour".
const TAB_SWATCH_MARK_SIZE: f32 = 10.0;
/// The width of the leading accent bar on the selected palette row.
const PALETTE_MARK_WIDTH: f32 = 2.0;
/// The corner radius of the leading accent bar on the selected palette row.
const PALETTE_MARK_CORNER: f32 = 1.0;

/// The height of the palette's "no result" line.
const PALETTE_EMPTY_HEIGHT: f32 = 72.0;
/// The widest a palette result's title is drawn before its detail.
const PALETTE_TITLE_MAX_WIDTH: f32 = 260.0;
/// The least height a menu keeps in a window too short for all its entries.
const MENU_MIN_HEIGHT: f32 = 120.0;
/// The width the host menu is kept inside the window by.
pub(super) const HOST_MENU_WIDTH: f32 = 210.0;
/// The width the tab menu is kept inside the window by.
const TAB_MENU_WIDTH: f32 = 230.0;
/// The narrowest the tab menu is drawn: a row of colours fits across it.
const TAB_MENU_MIN_WIDTH: f32 = 220.0;
/// The least width of a tab's name in the tab list.
const TAB_LIST_NAME_MIN_WIDTH: f32 = 120.0;
/// The least width of a tab's target in the tab list.
const TAB_LIST_TARGET_MIN_WIDTH: f32 = 96.0;
/// The tallest the paste preview grows before it scrolls.
const PASTE_PREVIEW_MAX_HEIGHT: f32 = 220.0;

/// The background marks of one tab, in the all-tabs list (R7).
///
/// The strip has room for one word, so the list writes the whole story: a chip per kind
/// with its tooltip saying what happened and that opening the tab clears it. Each chip
/// is a word, so the list is readable in both themes and needs no animation.
fn attention_rows(
    unread: UnreadNotices,
    strings: &copy::Strings,
    metrics: Metrics,
    index: usize,
) -> Vec<Stateful<Div>> {
    let kinds = [
        (
            unread.bell,
            strings.tab_mark_bell,
            strings.tab_mark_bell_hint,
            "bell",
        ),
        (
            unread.finished,
            strings.tab_mark_finished,
            strings.tab_mark_finished_hint,
            "finished",
        ),
    ];
    let mut marks = Vec::new();
    for (present, label, hint, name) in kinds {
        if !present {
            continue;
        }
        marks.push(
            components::chip(label, Tone::Accent, metrics)
                .id(SharedString::from(format!("tabs.list.mark.{name}.{index}")))
                .debug_selector(move || format!("tabs.list.mark.{name}.{index}"))
                .tooltip(components::tooltip(hint)),
        );
    }
    marks
}

/// What a session's kind is called in the lists that carry it (R8).
///
/// One mapping for the palette and the all-tabs list, so the two cannot disagree about
/// a tab: a remote desktop is never called local, and a serial session is named as the
/// character device it is. The second value is whether the badge wears the remote tint,
/// and the third is the stable word a test and the capture use to ask which kind a row
/// shows: the label itself is translated, the word is not.
pub(super) fn kind_badge_parts(
    kind: PaneKind,
    strings: &'static copy::Strings,
) -> (&'static str, bool, &'static str) {
    match kind {
        PaneKind::Local => (strings.session_kind_local, false, "local"),
        PaneKind::Remote => (strings.session_kind_remote, true, "ssh"),
        PaneKind::Desktop => (strings.session_kind_desktop, true, "desktop"),
        PaneKind::Serial => (strings.session_kind_serial, false, "serial"),
        PaneKind::Telnet => ("Telnet", true, "telnet"),
    }
}

/// How a host is described in the palette: its target, then a jump or ProxyCommand.
fn host_palette_detail(
    host: &HostConfig,
    locale: crate::app::copy::Locale,
    mut detail: String,
) -> String {
    let ux = copy::ux_for(locale);
    let jumps = host.jumps().len();
    if jumps == 1 {
        detail.push_str(" · ");
        detail.push_str(ux.palette_host_jumps_one);
    } else if jumps > 1 {
        detail.push_str(" · ");
        detail.push_str(&copy::fill(
            ux.palette_host_jumps,
            &[("count", &jumps.to_string())],
        ));
    }
    detail
}

/// One line of the palette list: a group heading or an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Heading(Group),
    Item(usize),
}

/// The lines the palette draws for `results`: headed by group when nothing is typed,
/// a flat ranking otherwise.
fn rows(results: &[Entry], searching: bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(results.len() + 5);
    let mut last = None;
    for (index, entry) in results.iter().enumerate() {
        if !searching && last != Some(entry.group) {
            rows.push(Row::Heading(entry.group));
            last = Some(entry.group);
        }
        rows.push(Row::Item(index));
    }
    rows
}

fn group_label(group: Group, strings: &copy::Strings, locale: copy::Locale) -> &'static str {
    match group {
        Group::Sessions => strings.palette_group_sessions,
        Group::Recent => strings.palette_group_recent,
        Group::Shells => strings.palette_group_shells,
        Group::Hosts => strings.palette_group_hosts,
        Group::Snippets => strings.palette_group_snippets,
        Group::Notes => copy::shared_for(locale).palette_group_notes,
        Group::Navigate => strings.palette_group_navigate,
        Group::Actions => strings.palette_group_actions,
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Command palette
    // -----------------------------------------------------------------------

    /// Whether the command palette is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn palette_open(&self) -> bool {
        self.palette.is_some()
    }

    /// Opens the palette with an empty search, or closes it when it is open.
    pub fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.host_menu = None;
        self.home_menu = None;
        self.session_menu = None;
        self.session_more = None;
        self.files_menu = None;
        self.settle_pending_tool_focus(window, cx);
        self.palette_search_ready = self
            .active
            .and_then(|id| self.pane_for(id))
            .is_some_and(|pane| pane.read(cx).can_search());
        self.palette_log = self.palette_log_state(cx);
        self.palette_login = self
            .active
            .and_then(|id| self.pane_for(id))
            .and_then(|pane| pane.read(cx).login_strip_state());
        // The field is made per opening so its placeholder is in the current language
        // and no earlier search is waiting in it.
        let placeholder = self.strings().palette_placeholder;
        let field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_clearable(true, cx);
            // The palette is the frame: a boxed field inside the boxed popover drew
            // two edges and two fills around one line of input.
            field.set_bare(true, cx);
            field
        });
        cx.observe(&field, |view, field, cx| {
            if view.palette.as_ref() != Some(&field) {
                return;
            }
            let query = field.read(cx).text().to_owned();
            if view.palette_query != query {
                view.palette_query = query;
                view.palette_selected = 0;
                view.palette_pointer_locked = true;
                view.palette_scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        let current = window.focused(cx);
        let modal_open = self.has_blocking_modal(cx);
        self.palette_focus_return = current
            .as_ref()
            .filter(|handle| {
                !self.is_page_focus(handle)
                    && (!modal_open || !self.is_background_surface_focus(handle, cx))
            })
            .map(|handle| handle.downgrade())
            .or_else(|| {
                (!modal_open)
                    .then(|| {
                        self.focus_return
                            .as_ref()
                            .and_then(|handle| handle.upgrade())
                            .filter(|handle| !self.is_page_focus(handle))
                            .map(|handle| handle.downgrade())
                    })
                    .flatten()
            })
            .or_else(|| {
                if modal_open {
                    Some(self.blocking_modal_fallback_focus(cx).downgrade())
                } else {
                    current.map(|handle| handle.downgrade())
                }
            });
        window.focus(field.read(cx).focus_handle());
        self.palette = Some(field);
        self.palette_query.clear();
        self.batch.palette_templates = self.batch_palette_templates();
        self.palette_cache = self.palette_entries();
        self.palette_selected = 0;
        self.palette_pointer_locked = false;
        self.palette_last_mouse = None;
        cx.notify();
    }

    pub(super) fn resume_template_palette(
        &mut self,
        search: &PaletteReturn,
        cx: &mut Context<Self>,
    ) {
        self.palette = Some(search.field.clone());
        self.palette_query = search.field.read(cx).text().to_owned();
        self.palette_focus_return = search.focus.clone();
        self.batch.palette_templates = self.batch_palette_templates();
        self.palette_cache = self.palette_entries();
        let results = self.palette_results();
        self.palette_selected = results
            .iter()
            .position(|entry| entry.command == search.command)
            .unwrap_or(0);
        self.palette_pointer_locked = true;
        self.palette_reveal(&results, cx);
        self.field_focus_pending = Some(search.field.read(cx).focus_handle().clone());
    }

    fn palette_log_state(&self, cx: &gpui::App) -> (Option<SessionId>, Option<Command>) {
        let target = self.active.filter(|&id| {
            self.shows_terminal(self.workspace.destination()) && self.pane_for(id).is_some()
        });
        let action = target.and_then(|id| {
            let pane = self.pane_for(id)?.read(cx);
            if pane.logging().is_some() {
                Some(Command::StopSessionLog(id))
            } else if pane.can_start_log() {
                Some(Command::StartSessionLog(id))
            } else {
                None
            }
        });
        (target, action)
    }

    /// A write failure or disconnect may change what can run while someone
    /// searches. Refresh only on a transition and retain the highlighted command.
    pub(super) fn refresh_palette_log(&mut self, cx: &mut Context<Self>) {
        if self.palette.is_none() {
            return;
        }
        let state = self.palette_log_state(cx);
        if state == self.palette_log {
            return;
        }
        let selected = self
            .palette_results()
            .get(self.palette_selected)
            .map(|entry| entry.command);
        self.palette_log = state;
        self.palette_cache = self.palette_entries();
        let results = self.palette_results();
        self.palette_selected = results
            .iter()
            .position(|entry| Some(entry.command) == selected)
            .unwrap_or_else(|| self.palette_selected.min(results.len().saturating_sub(1)));
        self.palette_pointer_locked = true;
        self.palette_reveal(&results, cx);
    }

    /// Closes the palette and gives the keyboard back to what was on screen.
    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_none() {
            return;
        }
        self.palette_query.clear();
        self.palette_cache.clear();
        self.palette_pointer_locked = false;
        self.palette_last_mouse = None;
        let modal_open = self.has_blocking_modal(cx);
        if let Some(handle) = self
            .palette_focus_return
            .take()
            .and_then(|handle| handle.upgrade())
        {
            let stale_work_surface = self.session_of_work_focus(&handle).is_some_and(|session| {
                !self.shows_terminal(self.workspace.destination()) || self.active != Some(session)
            });
            if modal_open && self.is_background_surface_focus(&handle, cx) {
                let fallback = self.blocking_modal_fallback_focus(cx);
                window.focus(&fallback);
            } else if !stale_work_surface {
                window.focus(&handle);
            } else if modal_open {
                let fallback = self.blocking_modal_fallback_focus(cx);
                window.focus(&fallback);
            } else {
                self.restore_focus(window, cx);
            }
        } else if modal_open {
            let fallback = self.blocking_modal_fallback_focus(cx);
            window.focus(&fallback);
        } else {
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    /// Remembers the focused element so an overlay can give it back.
    ///
    /// A page-level focus does not replace a field noted on the previous frame. The
    /// click that opens the overlay may already have blurred that field.
    pub(super) fn remember_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = window.focused(cx);
        if let Some(handle) = current.as_ref()
            && !self.is_page_focus(handle)
            && !self.is_overlay_internal_focus(handle, cx)
        {
            self.focus_return = Some(handle.downgrade());
            return;
        }
        let kept = self
            .focus_return
            .as_ref()
            .and_then(|handle| handle.upgrade());
        if kept.as_ref().is_some_and(|handle| {
            !self.is_page_focus(handle) && !self.is_overlay_internal_focus(handle, cx)
        }) {
            return;
        }
        if kept.is_some()
            && current
                .as_ref()
                .is_some_and(|handle| self.is_overlay_internal_focus(handle, cx))
        {
            return;
        }
        self.focus_return = current
            .filter(|handle| !self.is_overlay_internal_focus(handle, cx))
            .map(|handle| handle.downgrade());
    }

    /// Returns the keyboard to the element that opened the overlay, or to the page.
    pub(super) fn restore_overlay_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() || self.has_blocking_modal(cx) {
            let handle = self.blocking_modal_fallback_focus(cx);
            window.focus(&handle);
            return;
        }
        if let Some(handle) = self.focus_return.take().and_then(|handle| handle.upgrade()) {
            let stale_work_surface = self.session_of_work_focus(&handle).is_some_and(|session| {
                !self.shows_terminal(self.workspace.destination()) || self.active != Some(session)
            });
            if !stale_work_surface {
                window.focus(&handle);
                return;
            }
        }
        self.restore_focus(window, cx);
    }

    /// Focuses the active terminal or desktop surface on screen, or the current page when there is none.
    pub(super) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() || self.has_blocking_modal(cx) {
            let handle = self.blocking_modal_fallback_focus(cx);
            window.focus(&handle);
            return;
        }
        let destination = self.workspace.destination();
        if self.shows_terminal(destination)
            && let Some(handle) = self.active_work_focus(cx)
        {
            window.focus(&handle);
        } else {
            window.focus(&self.destination_focus(destination).clone());
        }
    }

    /// Every entry the palette can offer right now.
    ///
    /// Shortcuts come from the bindings in force, not from the catalogue's defaults,
    /// so a rebound or unbound action is shown as it really is (R5).
    #[cfg(test)]
    pub(crate) fn palette_entries_for_test(&self) -> Vec<Entry> {
        self.palette_entries()
    }

    fn palette_entries(&self) -> Vec<Entry> {
        let strings = self.strings();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let mut entries = Vec::new();

        for (index, id) in self.tab_sessions().into_iter().enumerate() {
            let Some(session) = self.workspace.session(id) else {
                continue;
            };
            let kind = PaneKind::of(session.kind());
            // The palette names the kind and nothing else of the badge: the tint and the
            // stable word belong to the lists that draw a badge (R8).
            let (kind_label, _, _) = kind_badge_parts(kind, strings);
            let target = match session.kind() {
                SessionKind::Local { .. } => program_label(&session_target(&self.book, session)),
                SessionKind::Remote { .. }
                | SessionKind::Rdp { .. }
                | SessionKind::Vnc { .. }
                | SessionKind::Serial { .. }
                | SessionKind::Telnet { .. } => self.target_of(session),
            };
            // A tab a program named is still found, and told apart, by its
            // automatic name, which the detail writes out before the target (R2).
            let (title, source) = self.tab_label(id);
            let auto = match source {
                super::TitleSource::Program => format!("{} · ", self.tab_auto_title(id)),
                super::TitleSource::Custom | super::TitleSource::Automatic => String::new(),
            };
            entries.push(Entry {
                command: Command::Switch(id),
                group: Group::Sessions,
                title,
                detail: format!(
                    "{auto}{kind_label} · {target} · {}",
                    copy::session_state_label(session.state(), locale)
                ),
                shortcut: (index < crate::app::TAB_JUMP_COUNT)
                    .then(|| crate::app::keymap::tab_jump_action(index + 1))
                    .flatten()
                    .and_then(|spec| self.keymap.label(spec.id)),
                icon: match kind {
                    PaneKind::Local => Icon::Terminal,
                    // A desktop is a remote machine; a serial session is a character
                    // device, so it keeps the prompt icon.
                    PaneKind::Remote => Icon::Server,
                    PaneKind::Desktop | PaneKind::Telnet => Icon::Server,
                    PaneKind::Serial => Icon::Terminal,
                },
                current: self.active == Some(id),
            });
        }

        let default_shell = self.workspace.shell_choice();
        for (index, shell) in self.workspace.shells().iter().enumerate() {
            entries.push(Entry {
                command: Command::Shell(index),
                group: Group::Shells,
                title: shell.name().to_owned(),
                detail: program_label(shell.program()),
                shortcut: (index == default_shell)
                    .then(|| self.keymap.label("shell.new"))
                    .flatten(),
                icon: Icon::Terminal,
                current: false,
            });
        }

        let mut seen = std::collections::HashSet::new();
        for (record, _, _) in self.book.recent_records() {
            seen.insert(record.id());
            let (detail, icon) = match &record {
                shellune_core::ConnectionRecord::Ssh(host) => (
                    host_palette_detail(host, locale, self.saved_ssh_target(host)),
                    Icon::Plug,
                ),
                other => (
                    format!(
                        "{} · {}",
                        other.protocol().label(),
                        self.record_target(other)
                    ),
                    match other.protocol() {
                        shellune_core::ProtocolKind::Serial => Icon::Terminal,
                        _ => Icon::Monitor,
                    },
                ),
            };
            entries.push(Entry {
                command: Command::Connect(record.id()),
                group: Group::Recent,
                title: record.name().to_owned(),
                detail,
                shortcut: None,
                icon,
                current: false,
            });
        }
        for host in self.book.hosts() {
            if seen.contains(&host.id()) {
                continue;
            }
            entries.push(Entry {
                command: Command::Connect(host.id()),
                group: Group::Hosts,
                title: host.name().to_owned(),
                detail: host_palette_detail(host, locale, self.saved_ssh_target(host)),
                shortcut: None,
                icon: Icon::Plug,
                current: false,
            });
        }
        for record in self.book.connections() {
            if seen.contains(&record.id()) {
                continue;
            }
            entries.push(Entry {
                command: Command::Connect(record.id()),
                group: Group::Hosts,
                title: record.name().to_owned(),
                detail: format!(
                    "{} · {}",
                    record.protocol().label(),
                    self.record_target(record)
                ),
                shortcut: None,
                icon: match record.protocol() {
                    shellune_core::ProtocolKind::Serial => Icon::Terminal,
                    _ => Icon::Monitor,
                },
                current: false,
            });
        }

        // The favourite mark of the record in front of the user: the row under the hosts
        // page's cursor, or the saved record behind the session on screen (R1). One entry
        // for the record that is meant, rather than one per saved record, so a search for
        // a host still finds the host and not a second line about marking it.
        if let Some(id) = self.palette_favorite_target()
            && let Some(record) = self.book.connection(id)
        {
            let favorite = self.book.is_favorite(id);
            let template = if favorite {
                ux.favorite_remove_named
            } else {
                ux.favorite_add_named
            };
            entries.push(Entry {
                command: Command::ToggleFavorite(id),
                group: Group::Actions,
                title: copy::fill(template, &[("name", record.name())]),
                detail: self.record_target(&record),
                shortcut: None,
                icon: if favorite {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                current: false,
            });
        }

        // The saved commands: one compact row per snippet so the unfiltered 10-item cap
        // holds 10 snippets instead of 5 pairs (R11). Primary action inserts into the
        // terminal; inline Run button or Shift+Enter runs immediately.
        for snippet in self.snippets.snippets() {
            let id = snippet.id();
            let name = snippet.name().to_owned();
            let lines = snippet.line_count();
            let mut detail = body_preview(snippet.body(), 60);
            if lines > 1 {
                detail.push_str(" · ");
                detail.push_str(&copy::fill(
                    ux.snippet_line_count,
                    &[("count", &lines.to_string())],
                ));
            }
            // Its folder and tags are part of what the palette searches (R2).
            if let Some(folder) = snippet.folder() {
                detail.push_str(" · ");
                detail.push_str(&folder.to_canonical());
            }
            for tag in snippet.tags() {
                detail.push_str(" #");
                detail.push_str(tag);
            }
            entries.push(Entry {
                command: Command::InsertSnippet(id),
                group: Group::Snippets,
                title: name,
                detail,
                shortcut: None,
                icon: Icon::Terminal,
                current: false,
            });
        }
        entries.push(Entry {
            command: Command::ManageSnippets,
            group: Group::Snippets,
            title: ux.snippet_manage_action.to_owned(),
            detail: format!(
                "{} · {}",
                ux.snippet_manage_hint, ux.snippet_palette_aliases
            ),
            shortcut: None,
            icon: Icon::Terminal,
            current: false,
        });
        entries.push(Entry {
            command: Command::NewSnippet,
            group: Group::Snippets,
            title: ux.snippet_new_action.to_owned(),
            detail: ux.snippet_storage_note.to_owned(),
            shortcut: None,
            icon: Icon::Plus,
            current: false,
        });

        // R1: Runbook notes palette entries exist ONLY while notes_enabled is true.
        if self.notes_enabled {
            let notes = copy::notes_for(locale);
            for note in self.notes.notes() {
                let (scope_label, _) = self.scope_badge_label(note.scope());
                let detail = if note.tags().is_empty() {
                    scope_label
                } else {
                    let tags = note
                        .tags()
                        .iter()
                        .map(|tag| format!("#{tag}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("{scope_label} · {tags}")
                };
                entries.push(Entry {
                    command: Command::OpenNote(note.id()),
                    group: Group::Notes,
                    title: note.title().to_owned(),
                    detail,
                    shortcut: None,
                    icon: Icon::File,
                    current: false,
                });
            }
            entries.push(Entry {
                command: Command::OpenNotes,
                group: Group::Actions,
                title: notes.palette_open.to_owned(),
                detail: notes.subtitle.to_owned(),
                shortcut: None,
                icon: Icon::File,
                current: false,
            });
            entries.push(Entry {
                command: Command::NewNote,
                group: Group::Actions,
                title: notes.palette_new.to_owned(),
                detail: notes.title.to_owned(),
                shortcut: self.keymap.label("notes.new"),
                icon: Icon::Plus,
                current: false,
            });
            if self.active.is_some() {
                entries.push(Entry {
                    command: Command::ToggleNotesPanel,
                    group: Group::Actions,
                    title: notes.palette_toggle_panel.to_owned(),
                    detail: notes.title.to_owned(),
                    shortcut: self.keymap.label("notes.toggle_panel"),
                    icon: Icon::Sidebar,
                    current: false,
                });
            }
        }

        // R1, R2: The monitor palette entry exists only while enabled and on an SSH or local terminal tab.
        if self.monitor_available_for_active() {
            let monitor = copy::monitor_ux::monitor_ux_for(locale);
            entries.push(Entry {
                command: Command::ToggleMonitorPanel,
                group: Group::Actions,
                title: monitor.palette_open_monitor.to_owned(),
                detail: monitor.palette_open_monitor_detail.to_owned(),
                shortcut: self.keymap.label("monitor.toggle_panel"),
                icon: Icon::Monitor,
                current: self.monitor_drawn(),
            });
            // The keyboard's way to the full-screen monitor: its panel's Expand button
            // stands beside a terminal that keeps Tab for itself (R8, R9).
            if self.workspace.destination() != Destination::Monitor && self.can_dock_to_side_panel()
            {
                entries.push(Entry {
                    command: Command::GoTo(Destination::Monitor),
                    group: Group::Actions,
                    title: monitor.palette_fullscreen.to_owned(),
                    detail: monitor.palette_open_monitor_detail.to_owned(),
                    shortcut: None,
                    icon: Icon::Maximize,
                    current: false,
                });
            }
        }

        // R5, R6: Cross-session command history, custom keyword highlights, and on-demand favorite snippets bar.
        {
            let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
            if self.command_history_enabled() {
                entries.push(Entry {
                    command: Command::OpenCommandHistory,
                    group: Group::Actions,
                    title: ops.history_title.to_owned(),
                    detail: ops.history_subtitle.to_owned(),
                    shortcut: self.keymap.label("history.open"),
                    icon: Icon::Clock,
                    current: self.command_history_modal.is_some(),
                });
            }
            entries.push(Entry {
                command: Command::CustomHighlights,
                group: Group::Actions,
                title: ops.highlights_title.to_owned(),
                detail: ops.highlights_desc.to_owned(),
                shortcut: None,
                icon: Icon::Sparkle,
                current: self.custom_highlights_modal.is_some(),
            });
            if self.active_pane().is_some() {
                entries.push(Entry {
                    command: Command::ToggleSnippetQuickBar,
                    group: Group::Actions,
                    title: ops.snippet_quick_bar_toggle.to_owned(),
                    detail: ops.snippet_quick_bar_title.to_owned(),
                    shortcut: None,
                    icon: Icon::Star,
                    current: self.snippet_quick_bar_open,
                });
            }
        }

        // R1: Built-in AI assistant palette entries exist ONLY while ai_enabled is true.
        if self.ai_enabled {
            let ai = copy::ai_for(locale);
            entries.push(Entry {
                command: Command::OpenAiAssistant,
                group: Group::Actions,
                title: ai.palette_open.to_owned(),
                detail: ai.context_privacy_hint.to_owned(),
                shortcut: self.keymap.label("ai.toggle_panel"),
                icon: Icon::Sparkle,
                current: false,
            });
            if self.active.is_some() {
                entries.push(Entry {
                    command: Command::AskAiWithSelection,
                    group: Group::Actions,
                    title: ai.palette_ask_selection.to_owned(),
                    detail: ai.panel_title.to_owned(),
                    shortcut: self.keymap.label("ai.ask_selection"),
                    icon: Icon::Sparkle,
                    current: false,
                });
            }
        }

        // R9: Expose MCP discovery (OpenMcpSettings and ToggleMcpServer) even while the
        // Local MCP Server module is disabled so users can find and enable it via palette;
        // CopyMcpConfig stays gated to when the module is enabled.
        {
            let mcp = copy::mcp_for(locale);
            let running = self.mcp.is_running();
            let status_detail = match self.mcp.endpoint_url() {
                Some(endpoint) => {
                    copy::fill(mcp.palette_detail_running, &[("endpoint", &endpoint)])
                }
                None => mcp.palette_detail_stopped.to_owned(),
            };
            entries.push(Entry {
                command: Command::OpenMcpSettings,
                group: Group::Actions,
                title: mcp.palette_open.to_owned(),
                detail: status_detail.clone(),
                shortcut: None,
                icon: Icon::Plug,
                current: false,
            });
            entries.push(Entry {
                command: Command::ToggleMcpServer,
                group: Group::Actions,
                title: if running {
                    mcp.palette_stop.to_owned()
                } else {
                    mcp.palette_start.to_owned()
                },
                detail: status_detail.clone(),
                shortcut: None,
                icon: if running { Icon::Stop } else { Icon::Play },
                current: false,
            });
            if self.mcp_enabled() {
                entries.push(Entry {
                    command: Command::CopyMcpConfig,
                    group: Group::Actions,
                    title: mcp.palette_copy_config.to_owned(),
                    detail: status_detail,
                    shortcut: None,
                    icon: Icon::Copy,
                    current: false,
                });
            }
        }

        let security = copy::security_for(locale);
        for destination in Destination::visible_pages(self.ai_enabled, self.notes_enabled) {
            entries.push(Entry {
                command: Command::GoTo(destination),
                group: Group::Navigate,
                title: destination.label(strings).to_owned(),
                detail: destination.summary(strings).to_owned(),
                shortcut: crate::app::keymap::page_action(destination)
                    .and_then(|spec| self.keymap.label(spec.id)),
                icon: destination_icon(destination),
                current: false,
            });
        }
        entries.push(Entry {
            command: Command::OpenTransfers,
            group: Group::Navigate,
            title: strings.nav_transfers.to_owned(),
            detail: strings.nav_transfers_summary.to_owned(),
            shortcut: None,
            icon: Icon::Transfer,
            current: false,
        });
        entries.push(Entry {
            command: Command::GoTo(Destination::Forwards),
            group: Group::Navigate,
            title: strings.nav_forwards.to_owned(),
            detail: strings.nav_forwards_summary.to_owned(),
            shortcut: None,
            icon: Icon::Forward,
            current: false,
        });
        entries.push(Entry {
            command: Command::OpenBatchTasks,
            group: Group::Actions,
            title: ux.hosts_batch_open.to_owned(),
            detail: ux.hosts_batch_open_hint.to_owned(),
            shortcut: None,
            icon: Icon::Layers,
            current: false,
        });
        entries.extend(self.batch_template_entries());
        entries.push(Entry {
            command: Command::OpenVault,
            group: Group::Navigate,
            title: security.palette_open_vault.to_owned(),
            detail: security.palette_open_vault_hint.to_owned(),
            shortcut: None,
            icon: Icon::Key,
            current: false,
        });
        entries.push(Entry {
            command: Command::OpenHostTrust,
            group: Group::Navigate,
            title: security.palette_open_trust.to_owned(),
            detail: security.trust_settings_hint.to_owned(),
            shortcut: None,
            icon: Icon::Check,
            current: false,
        });

        self.push_workspace_entries(&mut entries);

        if let Some(id) = self.reconnect_candidate() {
            entries.push(Entry {
                command: Command::Reconnect(id),
                group: Group::Actions,
                title: strings.session_reconnect.to_owned(),
                detail: self.tab_trusted_title(id),
                shortcut: self.keymap.label("session.reconnect"),
                icon: Icon::Refresh,
                current: false,
            });
        }
        if let Some(id) = self.active {
            entries.push(Entry {
                command: Command::CloseTab(id),
                group: Group::Actions,
                title: strings.palette_close_tab.to_owned(),
                detail: self
                    .workspace
                    .session(id)
                    .map(|session| session.title().to_owned())
                    .unwrap_or_default(),
                shortcut: self.keymap.label("tab.close"),
                icon: Icon::Close,
                current: false,
            });
            // Naming a tab and colouring it are tab actions, so the palette is how
            // they are reached without a pointer on the strip (R2, R4).
            let tab = self.workspace.tab_of_session(id);
            entries.push(Entry {
                command: Command::RenameTab(id),
                group: Group::Actions,
                title: strings.tab_menu_rename.to_owned(),
                detail: self.tab_trusted_title(id),
                shortcut: None,
                icon: Icon::Pencil,
                current: false,
            });
            let accent = tab.and_then(|tab| self.workspace.tab_accent(tab));
            entries.push(Entry {
                command: Command::CycleTabAccent(id),
                group: Group::Actions,
                title: strings.tab_accent_label.to_owned(),
                detail: format!(
                    "{} → {}",
                    accent.map_or(strings.tab_accent_none, |accent| {
                        copy::tab_accent_label(accent, locale)
                    }),
                    copy::tab_accent_label(
                        accent.map_or(TabAccent::ALL[0], TabAccent::next),
                        locale
                    )
                ),
                shortcut: None,
                icon: Icon::Layers,
                current: false,
            });
            // Only offer undo actions when the tab actually has a custom title or accent.
            let has_custom_title = tab
                .and_then(|tab| self.workspace.layout().tab(tab))
                .is_some_and(|tab| tab.custom_title().is_some());
            if has_custom_title {
                entries.push(Entry {
                    command: Command::RestoreTabTitle(id),
                    group: Group::Actions,
                    title: strings.palette_restore_tab_title.to_owned(),
                    detail: self.tab_trusted_title(id),
                    shortcut: None,
                    icon: Icon::Pencil,
                    current: false,
                });
            }
            if let Some(accent) = accent {
                entries.push(Entry {
                    command: Command::ClearTabAccent(id),
                    group: Group::Actions,
                    title: strings.palette_clear_tab_accent.to_owned(),
                    detail: copy::tab_accent_label(accent, locale).to_owned(),
                    shortcut: None,
                    icon: Icon::Layers,
                    current: false,
                });
            }
        }
        entries.push(Entry {
            command: Command::QuickConnect,
            group: Group::Actions,
            title: strings.quick_connect.to_owned(),
            detail: strings.quick_connect_hint.to_owned(),
            shortcut: None,
            icon: Icon::Plug,
            current: false,
        });
        entries.push(Entry {
            command: Command::OpenLayoutTemplates,
            group: Group::Actions,
            title: self.templates_title().to_owned(),
            detail: strings.nav_hosts.to_owned(),
            shortcut: None,
            icon: Icon::Grid,
            current: false,
        });
        entries.push(Entry {
            command: Command::NewWindow,
            group: Group::Actions,
            title: strings.new_window.to_owned(),
            detail: strings.new_window_hint.to_owned(),
            shortcut: self.keymap.label("window.new"),
            icon: Icon::Maximize,
            current: false,
        });
        entries.push(Entry {
            command: Command::NewHost,
            group: Group::Actions,
            title: strings.primary_hosts.to_owned(),
            detail: strings.nav_hosts_summary.to_owned(),
            shortcut: None,
            icon: Icon::Plus,
            current: false,
        });
        entries.push(Entry {
            command: Command::ImportSshConfig,
            group: Group::Actions,
            title: strings.import_open.to_owned(),
            detail: String::from("~/.ssh/config"),
            shortcut: None,
            icon: Icon::Import,
            current: false,
        });
        entries.push(Entry {
            command: Command::NewVaultCredential,
            group: Group::Actions,
            title: security.palette_new_password.to_owned(),
            detail: security.vault_nav_title.to_owned(),
            shortcut: None,
            icon: Icon::Lock,
            current: false,
        });
        entries.push(Entry {
            command: Command::GenerateSshKey,
            group: Group::Actions,
            title: security.palette_generate_key.to_owned(),
            detail: security.vault_nav_title.to_owned(),
            shortcut: None,
            icon: Icon::Plus,
            current: false,
        });
        entries.push(Entry {
            command: Command::ImportSshKey,
            group: Group::Actions,
            title: security.palette_import_key.to_owned(),
            detail: security.vault_nav_title.to_owned(),
            shortcut: None,
            icon: Icon::Import,
            current: false,
        });
        if self.security_topbar_lock_shown() {
            if self.vault_locked() {
                entries.push(Entry {
                    command: Command::UnlockVault,
                    group: Group::Actions,
                    title: security.palette_unlock_vault.to_owned(),
                    detail: security.lock_state_locked.to_owned(),
                    shortcut: None,
                    icon: Icon::Unlock,
                    current: false,
                });
            } else {
                entries.push(Entry {
                    command: Command::LockVault,
                    group: Group::Actions,
                    title: security.palette_lock_now.to_owned(),
                    detail: security.lock_state_open.to_owned(),
                    shortcut: None,
                    icon: Icon::Lock,
                    current: false,
                });
            }
        }
        entries.push(Entry {
            command: Command::ToggleLanguage,
            group: Group::Actions,
            title: strings.palette_language.to_owned(),
            detail: format!("{} → {}", locale.endonym(), locale.toggle().endonym()),
            shortcut: self.keymap.label("language.toggle"),
            icon: Icon::Globe,
            current: false,
        });
        entries.push(Entry {
            command: Command::CycleTheme,
            group: Group::Actions,
            title: strings.palette_theme.to_owned(),
            detail: self.theme_label().to_owned(),
            shortcut: None,
            icon: self.theme_icon(),
            current: false,
        });
        entries.push(Entry {
            command: Command::CycleMotion,
            group: Group::Actions,
            title: strings.palette_motion.to_owned(),
            detail: self.motion_label().to_owned(),
            shortcut: None,
            icon: Icon::Play,
            current: false,
        });
        entries.push(Entry {
            command: Command::CycleTextSize,
            group: Group::Actions,
            title: strings.palette_text_size.to_owned(),
            detail: self.workspace.zoom().label().to_owned(),
            shortcut: self.keymap.label("text.size"),
            icon: Icon::TextSize,
            current: false,
        });
        entries
    }

    /// The pane and window-layout actions, so every one of them can be found by name
    /// and not only by a shortcut the user has to know first (R5).
    ///
    /// Each entry is listed only while it would do something: a split needs a pane on
    /// screen, a zoom needs a second pane, a search needs a terminal whose screen is
    /// its own history, and the sidebar cannot unfold in a window too narrow for it.
    fn push_workspace_entries(&self, entries: &mut Vec<Entry>) {
        let strings = self.strings();
        let ux = copy::ux();
        let on_screen = self.shows_terminal(self.workspace.destination());
        let tab_title = self
            .active
            .map(|id| self.tab_trusted_title(id))
            .unwrap_or_default();

        if on_screen && self.workspace.layout().active_pane().is_some() {
            entries.push(Entry {
                command: Command::SplitRight,
                group: Group::Actions,
                title: strings.pane_split_right.to_owned(),
                detail: tab_title.clone(),
                shortcut: self.keymap.label("pane.split-right"),
                icon: Icon::SplitRight,
                current: false,
            });
            entries.push(Entry {
                command: Command::SplitDown,
                group: Group::Actions,
                title: strings.pane_split_down.to_owned(),
                detail: tab_title.clone(),
                shortcut: self.keymap.label("pane.split-down"),
                icon: Icon::SplitDown,
                current: false,
            });
        }
        if on_screen
            && let Some(tab) = self.workspace.layout().active_tab()
            && !matches!(tab.root(), Node::Leaf(_))
        {
            entries.push(Entry {
                command: Command::TogglePaneZoom,
                group: Group::Actions,
                title: if tab.zoomed().is_some() {
                    strings.pane_unzoom
                } else {
                    strings.pane_zoom
                }
                .to_owned(),
                detail: tab_title.clone(),
                shortcut: self.keymap.label("pane.zoom"),
                icon: Icon::Zoom,
                current: false,
            });
        }
        // Broadcast input of the tab on screen: started when the tab has two terminals,
        // and once it runs, its members can be chosen again or it can be stopped (R1).
        if on_screen && let Some(tab) = self.workspace.layout().active_tab_id() {
            let broadcast = copy::broadcast_for(self.workspace.locale());
            let running = self.broadcast_group(tab).is_some();
            if running || self.broadcast_possible(tab) {
                entries.push(Entry {
                    command: Command::ToggleBroadcast,
                    group: Group::Actions,
                    title: if running {
                        broadcast.stop
                    } else {
                        broadcast.start
                    }
                    .to_owned(),
                    detail: tab_title.clone(),
                    shortcut: self.keymap.label("broadcast.toggle"),
                    icon: Icon::Broadcast,
                    current: false,
                });
            }
            if running {
                entries.push(Entry {
                    command: Command::ChooseBroadcast,
                    group: Group::Actions,
                    title: broadcast.choose.to_owned(),
                    detail: tab_title.clone(),
                    shortcut: None,
                    icon: Icon::Broadcast,
                    current: false,
                });
            }
        }
        if on_screen
            && let Some(id) = self.active
            && self.palette_search_ready
            && self.pane_for(id).is_some()
        {
            entries.push(Entry {
                command: Command::SearchTerminal(id),
                group: Group::Actions,
                title: strings.terminal_search.to_owned(),
                detail: tab_title.clone(),
                shortcut: self.keymap.label("terminal.search"),
                icon: Icon::Search,
                current: false,
            });
        }
        let (log_target, log_action) = self.palette_log;
        if let Some(command) = log_action {
            let (title, icon) = if matches!(command, Command::StopSessionLog(_)) {
                (ux.terminal_log_stop, Icon::Stop)
            } else {
                (ux.terminal_log_start, Icon::Play)
            };
            entries.push(Entry {
                command,
                group: Group::Actions,
                title: title.to_owned(),
                detail: tab_title.clone(),
                shortcut: None,
                icon,
                current: false,
            });
        }
        entries.push(Entry {
            command: Command::SessionLogs(log_target),
            group: Group::Actions,
            title: ux.terminal_log_history.to_owned(),
            detail: copy::session_logs_for(self.workspace.locale())
                .local
                .to_owned(),
            shortcut: None,
            icon: Icon::Clock,
            current: false,
        });
        // The login script of the terminal on screen can be cancelled, and the line of
        // one that stopped dismissed, without the pointer (R3).
        if on_screen
            && let Some(id) = self.active
            && let Some(active) = self.palette_login
            && self.pane_for(id).is_some()
        {
            let automation = copy::automation_for(self.workspace.locale());
            entries.push(Entry {
                command: Command::EndLoginScript(id),
                group: Group::Actions,
                title: if active {
                    automation.palette_script_cancel
                } else {
                    automation.palette_script_dismiss
                }
                .to_owned(),
                detail: tab_title.clone(),
                shortcut: None,
                icon: if active { Icon::Stop } else { Icon::Close },
                current: false,
            });
        }
        // The terminal's own text size, found by name as well as by its keys.
        if on_screen
            && let Some(id) = self.active
            && self.pane_for(id).is_some()
        {
            let locale = self.workspace.locale();
            for (id_key, command) in [
                (
                    "terminal.font_increase",
                    Command::StepTerminalFont(id, true),
                ),
                (
                    "terminal.font_decrease",
                    Command::StepTerminalFont(id, false),
                ),
                ("terminal.font_reset", Command::ResetTerminalFont(id)),
            ] {
                let Some(spec) = crate::app::keymap::action(id_key) else {
                    continue;
                };
                entries.push(Entry {
                    command,
                    group: Group::Actions,
                    title: spec.name(locale).to_owned(),
                    detail: tab_title.clone(),
                    shortcut: self.keymap.label(id_key),
                    icon: Icon::TextSize,
                    current: false,
                });
            }
        }
        if self.focus_mode || self.can_focus_mode() {
            entries.push(Entry {
                command: Command::ToggleFocusMode,
                group: Group::Actions,
                title: if self.focus_mode {
                    ux.focus_mode_exit
                } else {
                    ux.focus_mode_enter
                }
                .to_owned(),
                detail: tab_title,
                shortcut: self.keymap.label("view.focus"),
                icon: Icon::Maximize,
                current: false,
            });
        }
        entries.push(Entry {
            command: Command::ToggleSidebar,
            group: Group::Actions,
            title: if self.home_sidebar_folded() {
                ux.home_sidebar_expand
            } else {
                ux.home_sidebar_collapse
            }
            .to_owned(),
            detail: String::new(),
            shortcut: self.keymap.label("sidebar.toggle"),
            icon: Icon::Sidebar,
            current: false,
        });
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        entries.push(Entry {
            command: Command::ToggleBottomDrawer,
            group: Group::Actions,
            title: wb.drawer_toggle_tooltip.to_owned(),
            detail: wb.drawer_title.to_owned(),
            shortcut: self.keymap.label("drawer.toggle"),
            icon: Icon::Layers,
            current: self.bottom_drawer.open,
        });
        entries.push(Entry {
            command: Command::OpenCommandBlocks,
            group: Group::Actions,
            title: wb.drawer_tab_blocks.to_owned(),
            detail: wb.drawer_title.to_owned(),
            shortcut: None,
            icon: Icon::Terminal,
            current: self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Blocks),
        });
    }

    /// The entries that match what is typed, best first.
    ///
    /// Uses the snapshot cached when the palette opened to avoid rebuilding the entire
    /// host/session catalog on every keystroke or frame, and prepends an inline quick
    /// connect entry whenever the query parses as a valid SSH target.
    fn palette_results(&self) -> Vec<Entry> {
        let (mode, effective_query) = palette::parse_query(&self.palette_query);
        let mut results = if !self.palette_cache.is_empty() {
            palette::rank_with_frecency(
                &self.palette_cache,
                &self.palette_query,
                &self.palette_frecency,
            )
        } else {
            palette::rank_with_frecency(
                &self.palette_entries(),
                &self.palette_query,
                &self.palette_frecency,
            )
        };
        if matches!(
            mode,
            palette::QueryMode::All | palette::QueryMode::Connections
        ) && let Some(target) = crate::app::hosts::parse_quick_target(effective_query)
        {
            let ux = copy::ux();
            let label = target.label();
            results.insert(
                0,
                Entry {
                    command: Command::QuickConnectDirect,
                    group: Group::Actions,
                    title: copy::fill(ux.home_quick_temporary, &[("target", &label)]),
                    detail: label,
                    shortcut: None,
                    icon: Icon::Plug,
                    current: false,
                },
            );
        }
        results
    }

    /// The palette's current search, for tests.
    #[allow(dead_code)]
    pub fn palette_titles(&self) -> Vec<String> {
        self.palette_results()
            .into_iter()
            .map(|entry| entry.title)
            .collect()
    }

    /// The detail line the palette shows under each current result, for tests.
    #[cfg(test)]
    pub fn palette_details(&self) -> Vec<(String, String)> {
        self.palette_results()
            .into_iter()
            .map(|entry| (entry.title, entry.detail))
            .collect()
    }

    /// The name the list of all tabs gives the tab of session `id`, for tests.
    #[cfg(test)]
    pub fn tab_list_name_for_test(&self, id: SessionId) -> String {
        self.tab_list_name(id)
    }

    /// The highlighted entry, for keyboard-navigation tests.
    #[cfg(test)]
    pub fn palette_selected_title(&self) -> Option<String> {
        self.palette_results()
            .get(self.palette_selected)
            .map(|entry| entry.title.clone())
    }

    /// The shortcut the palette lists for one entry, for the tests that check the
    /// palette reads the bindings in force rather than a copy of the defaults (R5).
    #[cfg(test)]
    pub fn palette_shortcut(&self, title: &str) -> Option<String> {
        self.palette_entries()
            .into_iter()
            .find(|entry| entry.title == title)
            .and_then(|entry| entry.shortcut)
    }

    /// All commands currently listed in the palette, for R1 module toggle tests.
    #[cfg(test)]
    pub fn palette_commands(&self) -> Vec<Command> {
        self.palette_entries()
            .into_iter()
            .map(|entry| entry.command)
            .collect()
    }

    /// Moves the highlight and keeps it in view.
    fn palette_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let results = self.palette_results();
        self.palette_selected = palette::step(self.palette_selected, delta, results.len());
        self.palette_pointer_locked = true;
        self.palette_reveal(&results, cx);
    }

    /// Jumps to the first or last result, including its group heading where there is one.
    fn palette_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let results = self.palette_results();
        self.palette_selected = if last {
            results.len().saturating_sub(1)
        } else {
            0
        };
        self.palette_pointer_locked = true;
        self.palette_reveal(&results, cx);
    }

    fn palette_reveal(&mut self, results: &[Entry], cx: &mut Context<Self>) {
        let (_, effective_query) = palette::parse_query(&self.palette_query);
        let searching = !effective_query.trim().is_empty();
        let drawn = rows(results, searching);
        if let Some(position) = drawn
            .iter()
            .position(|row| *row == Row::Item(self.palette_selected))
        {
            let position = if position > 0 && matches!(drawn[position - 1], Row::Heading(_)) {
                position - 1
            } else {
                position
            };
            self.palette_scroll.scroll_to_item(position);
        }
        cx.notify();
    }

    /// Runs the highlighted entry, honoring `Shift+Enter` for immediate snippet execution.
    pub fn palette_confirm_with_modifiers(
        &mut self,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let results = self.palette_results();
        if let Some(entry) = results.get(self.palette_selected) {
            let command = match (entry.command, shift) {
                (Command::InsertSnippet(id), true) => Command::RunSnippet(id),
                (command, _) => command,
            };
            self.run_palette(command, window, cx);
        }
    }

    /// Runs one palette command as if it were chosen from the palette, for a test.
    #[cfg(test)]
    pub(crate) fn run_palette_for_test(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_palette(command, window, cx);
    }

    /// Closes the palette and does what the entry says.
    fn run_palette(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_frecency.record(command);
        let search = if matches!(command, Command::PreviewBatchTemplate(_)) {
            self.palette.clone().map(|field| PaletteReturn {
                field,
                focus: self.palette_focus_return.clone(),
                command,
            })
        } else {
            None
        };
        if let Some(handle) = self
            .palette_focus_return
            .as_ref()
            .and_then(|weak| weak.upgrade())
            && self.is_overlay_internal_focus(&handle, cx)
        {
            self.retire_focus_handle(&handle);
        }
        let (_, effective_query) = palette::parse_query(&self.palette_query);
        let quick_target = (command == Command::QuickConnectDirect)
            .then(|| crate::app::hosts::parse_quick_target(effective_query))
            .flatten();
        // Closing first lets the action decide where the keyboard goes next: a new
        // shell takes it, a page takes it, a form takes it.
        self.close_palette(window, cx);
        match command {
            Command::Switch(id) => {
                self.close_tools_for_modal(cx);
                self.activate_in(id, window, cx);
            }
            Command::Shell(index) => {
                self.close_tools_for_modal(cx);
                self.launch_choice(index, window, cx);
            }
            Command::Connect(host) => {
                self.close_tools_for_modal(cx);
                self.security_reset_reveal();
                if let Some(host) = self.book.host(host).cloned() {
                    // The connection belongs to the workspace. The hosts page is the
                    // one place that already shows the form beside the saved record.
                    if !matches!(
                        self.workspace.destination(),
                        Destination::LocalShells | Destination::Sessions | Destination::Hosts
                    ) {
                        self.select(Destination::LocalShells, window, cx);
                    }
                    self.open_remote(&host, cx);
                } else if self.book.contains_connection(host) {
                    self.connect_saved_connection(host, cx);
                }
            }
            Command::ToggleFavorite(id) => self.toggle_favorite(id, cx),
            Command::GoTo(destination) => {
                if destination == Destination::Forwards {
                    self.open_global_forwards(window, cx);
                } else {
                    if destination != Destination::Transfers {
                        self.close_tools_for_modal(cx);
                    }
                    self.select(destination, window, cx);
                }
            }
            Command::OpenVault => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.show_home_section(crate::app::hosts::HomeSection::Vault, cx);
            }
            Command::OpenHostTrust => {
                self.close_tools_for_modal(cx);
                self.open_host_trust_settings(window, cx);
            }
            Command::NewVaultCredential => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.show_home_section(crate::app::hosts::HomeSection::Vault, cx);
                self.security_open_palette_action(
                    super::security::SecurityAction::NewCredential,
                    cx,
                );
            }
            Command::GenerateSshKey => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.show_home_section(crate::app::hosts::HomeSection::Vault, cx);
                self.security_open_palette_action(super::security::SecurityAction::Generate, cx);
            }
            Command::ImportSshKey => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.show_home_section(crate::app::hosts::HomeSection::Vault, cx);
                self.security_open_palette_action(super::security::SecurityAction::Import, cx);
            }
            Command::LockVault => self.security_lock_now(cx),
            Command::UnlockVault => {
                self.security_begin(Vec::new(), cx);
            }
            Command::NewWindow => {
                self.open_new_window(cx);
            }
            Command::NewHost => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.open_create_host(cx);
            }
            Command::ImportSshConfig => {
                self.close_tools_for_modal(cx);
                self.select(Destination::Hosts, window, cx);
                self.open_import(cx);
            }
            Command::QuickConnect => {
                self.close_tools_for_modal(cx);
                self.close_editors_for_replacement(cx);
                self.open_quick_connect(window, cx);
            }
            Command::QuickConnectDirect => {
                if let Some(target) = quick_target {
                    self.close_tools_for_modal(cx);
                    self.close_editors_for_replacement(cx);
                    self.connect_quick_target(&target, window, cx);
                }
            }
            Command::InsertSnippet(id) => self.use_snippet(id, false, cx),
            Command::RunSnippet(id) => self.use_snippet(id, true, cx),
            Command::ManageSnippets => self.open_snippets(false, cx),
            Command::NewSnippet => self.open_snippets(true, cx),
            Command::OpenNotes => self.open_notes_tool(cx),
            Command::OpenNote(id) => self.reveal_note(id, cx),
            Command::NewNote => self.open_new_note_tool(cx),
            Command::ToggleNotesPanel => self.toggle_notes_side_panel(cx),
            Command::ToggleMonitorPanel => {
                self.toggle_monitor(window, cx);
            }
            Command::OpenCommandHistory => self.open_command_history_modal(cx),
            Command::CustomHighlights => {
                self.open_custom_highlights_modal(shellune_core::HighlightScope::Global, cx)
            }
            Command::ToggleSnippetQuickBar => self.toggle_snippet_quick_bar(cx),
            Command::OpenAiAssistant => self.open_ai_panel(cx),
            Command::AskAiWithSelection => self.ai_attach_active_selection(cx),
            Command::OpenMcpSettings => self.open_mcp_settings(window, cx),
            Command::ToggleMcpServer => self.set_mcp_enabled(!self.mcp.is_running(), cx),
            Command::CopyMcpConfig => self.mcp_copy_active_config_or_warn(cx),
            Command::OpenTransfers => self.open_tool(super::shell::Tool::Transfers, cx),
            Command::OpenLayoutTemplates => self.open_templates(cx),
            Command::OpenBatchTasks => self.open_batch_tool(cx),
            Command::PreviewBatchTemplate(id) => {
                if let Some(search) = search {
                    self.preview_palette_template(id, search, window, cx);
                }
            }
            Command::CloseTab(id) => self.request_close_session(id, cx),
            Command::Reconnect(id) => {
                if self.may_reconnect_session(id) {
                    self.reconnect_session(id, cx);
                }
            }
            Command::RenameTab(id) => {
                if let Some(tab) = self.workspace.tab_of_session(id) {
                    self.open_tab_rename(tab, window, cx);
                }
            }
            Command::CycleTabAccent(id) => {
                if let Some(tab) = self.workspace.tab_of_session(id) {
                    let next = Some(
                        self.workspace
                            .tab_accent(tab)
                            .map_or(TabAccent::ALL[0], TabAccent::next),
                    );
                    self.set_tab_accent(tab, next, cx);
                }
            }
            Command::RestoreTabTitle(id) => {
                if let Some(tab) = self.workspace.tab_of_session(id) {
                    self.restore_tab_title(tab, cx);
                }
            }
            Command::ClearTabAccent(id) => {
                if let Some(tab) = self.workspace.tab_of_session(id) {
                    self.set_tab_accent(tab, None, cx);
                }
            }
            Command::SplitRight => self.split_active(SplitAxis::LeftRight, window, cx),
            Command::SplitDown => self.split_active(SplitAxis::TopBottom, window, cx),
            Command::TogglePaneZoom => self.toggle_active_zoom(window, cx),
            Command::ToggleBroadcast => self.toggle_active_broadcast(window, cx),
            Command::ChooseBroadcast => self.choose_active_broadcast(window, cx),
            Command::ToggleFocusMode => self.toggle_focus_mode(window, cx),
            Command::ToggleSidebar => self.toggle_rail(cx),
            Command::ToggleBottomDrawer => self.toggle_bottom_drawer(cx),
            Command::OpenCommandBlocks => {
                self.open_bottom_drawer_tab(crate::app::workbench::BottomDrawerTab::Blocks, cx);
            }
            Command::SearchTerminal(id) => {
                // The palette was built when it opened; the screen may have changed to a
                // full-screen program since, so the run asks the same check again.
                if let Some(pane) = self.pane_for(id).cloned()
                    && pane.read(cx).can_search()
                {
                    pane.update(cx, |pane, cx| pane.toggle_search(window, cx));
                }
            }
            Command::StartSessionLog(id) => self.start_session_log(id, cx),
            Command::SessionLogs(id) => self.open_session_logs(id, cx),
            Command::StopSessionLog(id) => self.stop_session_log(id, cx),
            Command::EndLoginScript(id) => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, crate::app::terminal::TerminalPane::end_login_script);
                }
            }
            Command::StepTerminalFont(id, larger) => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, |pane, cx| pane.step_font_size(larger, cx));
                }
            }
            Command::ResetTerminalFont(id) => {
                if let Some(pane) = self.pane_for(id).cloned() {
                    pane.update(cx, |pane, cx| pane.reset_font_size(cx));
                }
            }
            Command::ToggleLanguage => self.toggle_locale(cx),
            Command::CycleTheme => self.cycle_theme(cx),
            Command::CycleMotion => self.cycle_motion(cx),
            Command::CycleTextSize => {
                self.workspace.cycle_text_size();
                self.persist_preferences();
                cx.notify();
            }
        }
    }

    /// Handles the keys the palette reads before its field does.
    fn palette_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = &event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "up" => self.palette_step(-1, cx),
            "down" => self.palette_step(1, cx),
            "tab" if modifiers.shift => self.palette_step(-1, cx),
            "tab" => self.palette_step(1, cx),
            "pageup" => self.palette_step(-8, cx),
            "pagedown" => self.palette_step(8, cx),
            "home" => self.palette_edge(false, cx),
            "end" => self.palette_edge(true, cx),
            "enter" => self.palette_confirm_with_modifiers(modifiers.shift, window, cx),
            "escape" => self.close_palette(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The palette over a dimmed window.
    pub(super) fn palette_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let field = self.palette.clone()?;
        self.modal_drawn.set(true);
        let metrics = self.metrics();
        let strings = self.strings();
        let viewport = window.viewport_size();
        let results = self.palette_results();
        let (mode, effective_query) = palette::parse_query(&self.palette_query);
        let searching = !effective_query.trim().is_empty();
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let mode_chip_label = match mode {
            palette::QueryMode::All => None,
            palette::QueryMode::Commands => Some(wb.palette_mode_commands),
            palette::QueryMode::Connections => Some(wb.palette_mode_connections),
            palette::QueryMode::Library => Some(wb.palette_mode_library),
        };
        let width =
            px(components::PALETTE_WIDTH).min(viewport.width - metrics.space(spacing::LOOSE) * 2.0);
        let selected = self.palette_selected.min(results.len().saturating_sub(1));

        let mut list = div()
            .id("palette.list")
            .debug_selector(|| "palette.list".to_owned())
            .flex()
            .flex_col()
            .max_h(px(PALETTE_LIST_MAX_HEIGHT).min(viewport.height * 0.6))
            // The list is the part that gives way when the window is short: it
            // shrinks and scrolls, so the field and the key hints stay on screen.
            .min_h_0()
            .flex_shrink()
            .overflow_y_scroll()
            .track_scroll(&self.palette_scroll)
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, _window, _cx| {
                    if this.palette_last_mouse != Some(event.position) {
                        this.palette_last_mouse = Some(event.position);
                        this.palette_pointer_locked = false;
                    }
                }),
            )
            .px(metrics.space(spacing::HAIRLINE + 2.0))
            .pb(metrics.space(spacing::HAIRLINE + 2.0));
        for row in rows(&results, searching) {
            list = match row {
                Row::Heading(group) => list.child(
                    components::section_label(
                        group_label(group, strings, self.workspace.locale()),
                        metrics,
                    )
                    .px(metrics.space(spacing::TIGHT))
                    .pt(metrics.space(spacing::TIGHT + 2.0))
                    .pb(metrics.space(spacing::HAIRLINE)),
                ),
                Row::Item(index) => {
                    let entry = &results[index];
                    list.child(self.palette_row(entry, index, index == selected, searching, cx))
                }
            };
        }
        if results.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(metrics.scale(PALETTE_EMPTY_HEIGHT))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .debug_selector(|| "palette.empty".to_owned())
                    .child(strings.palette_empty),
            );
        }

        let hint = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE + 1.0))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        // The palette floats like a menu - the popover surface, its radius and the
        // overlay elevation (ADR-7) - over the window scrim, and settles into place like a
        // dialog (R6).
        let panel = components::popover_surface()
            .flex()
            .flex_col()
            .overflow_hidden()
            .occlude()
            .id("palette")
            .debug_selector(|| "palette".to_owned())
            .absolute()
            .top(viewport.height * 0.12)
            .left((viewport.width - width) / 2.0)
            .w(width)
            // Never past the window's bottom: at 200% in a short window the field
            // and the footer are taller, and the list makes the room (R4).
            .max_h(viewport.height * 0.88 - metrics.space(spacing::TIGHT))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.palette_key(event, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::SNUG))
                    .h(metrics.large_control_height())
                    .px(metrics.space(spacing::BASE))
                    .text_size(metrics.emphasis_size())
                    .child(icons::icon(
                        Icon::Search,
                        metrics.icon_size(),
                        theme::swatch(colors::TEXT_MUTED),
                    ))
                    .when_some(mode_chip_label, |bar, label| {
                        bar.child(
                            components::chip(label, Tone::Accent, metrics)
                                .debug_selector(|| "palette.mode_chip".to_owned()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .debug_selector(|| "palette.field".to_owned())
                            .child(field),
                    ),
            )
            .child(components::form_rule())
            .child(list)
            .child(crate::app::scrollbar::bar(
                "palette.scrollbar",
                self.palette_scroll.clone(),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::SNUG))
                    .h(metrics.compact_control_height())
                    .px(metrics.space(spacing::SNUG))
                    .border_t_1()
                    .border_color(theme::swatch(colors::BORDER))
                    .bg(theme::swatch(colors::CHROME))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::SNUG))
                            .child(hint("\u{2191}\u{2193}", strings.palette_key_move))
                            .child(hint("\u{21b5}", strings.palette_key_run))
                            .child(hint("Esc", strings.palette_key_close)),
                    )
                    .child(
                        div()
                            .flex_shrink()
                            .min_w_0()
                            .truncate()
                            .debug_selector(|| "palette.prefix_hint".to_owned())
                            .child(wb.palette_prefix_hint),
                    ),
            );

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("palette.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, window, cx| {
                                    this.close_palette(window, cx);
                                }),
                            ),
                    )
                    .child(theme::enter(panel, "palette.enter", theme::Enter::Settle)),
            ),
        )
    }

    /// One entry of the palette list.
    fn palette_row(
        &self,
        entry: &Entry,
        index: usize,
        selected: bool,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let metrics = self.metrics();
        let strings = self.strings();
        let command = entry.command;
        let accent = matches!(entry.group, Group::Sessions | Group::Shells | Group::Hosts);
        // What the search matched is drawn in the accent, so a list of answers says
        // why each one is there. Without a search nothing is marked.
        let (title_marks, detail_marks) = if searching {
            (
                crate::app::palette::highlights(&entry.title, &self.palette_query),
                crate::app::palette::highlights(&entry.detail, &self.palette_query),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        div()
            .id(("palette.item", index))
            .when(
                matches!(command, Command::Connect(_) | Command::Switch(_)),
                |row| row.tooltip(components::tooltip(entry.detail.clone())),
            )
            .debug_selector(move || format!("palette.item.{index}"))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT + 2.0))
            .h(metrics.large_control_height())
            .px(metrics.space(spacing::TIGHT))
            .rounded(metrics.radius_medium())
            .cursor_pointer()
            .text_size(metrics.label_size())
            .when(selected, |row| {
                row.bg(theme::swatch(colors::SURFACE_SELECTED)).child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(metrics.space(spacing::TIGHT))
                        .bottom(metrics.space(spacing::TIGHT))
                        .w(px(PALETTE_MARK_WIDTH))
                        .rounded(px(PALETTE_MARK_CORNER))
                        .bg(theme::swatch(colors::ACCENT)),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered && !this.palette_pointer_locked && this.palette_selected != index {
                    this.palette_selected = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.run_palette(command, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(metrics.scale(components::ICON_TILE))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch(if accent {
                        colors::ACCENT_TINT
                    } else {
                        colors::SURFACE_HOVER
                    }))
                    .child(icons::icon(
                        entry.icon,
                        metrics.small_icon_size(),
                        theme::swatch(if accent {
                            colors::ACCENT
                        } else {
                            colors::TEXT_SECONDARY
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_baseline()
                    .gap(metrics.space(spacing::TIGHT))
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .max_w(metrics.scale(PALETTE_TITLE_MAX_WIDTH))
                            .truncate()
                            .text_color(theme::swatch(colors::TEXT_PRIMARY))
                            .when(selected, |title| title.font_weight(FontWeight::MEDIUM))
                            .child(components::highlighted_text(
                                entry.title.clone(),
                                title_marks,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(colors::TEXT_MUTED))
                            .child(components::highlighted_text(
                                entry.detail.clone(),
                                detail_marks,
                            )),
                    ),
            )
            .when_some(
                match command {
                    Command::InsertSnippet(id) => Some(id),
                    _ => None,
                },
                |row, snippet_id| {
                    let ux = copy::ux();
                    let run_label = ux.snippet_run;
                    let run_tip = format!(
                        "{} (Shift+Enter)",
                        copy::fill(ux.snippet_run_action, &[("name", &entry.title)])
                    );
                    let insert_tip =
                        copy::fill(ux.snippet_insert_action, &[("name", &entry.title)]);
                    row.tooltip(components::tooltip(SharedString::from(insert_tip)))
                        .child(
                            components::compact_button(run_label, Variant::Ghost, metrics)
                                .id(("palette.snippet.run", index))
                                .debug_selector(move || format!("palette.snippet.run.{index}"))
                                .tooltip(components::tooltip(SharedString::from(run_tip)))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    cx.stop_propagation();
                                    this.run_palette(Command::RunSnippet(snippet_id), window, cx);
                                })),
                        )
                },
            )
            .when(entry.current, |row| {
                row.child(components::chip(
                    strings.palette_current,
                    Tone::Accent,
                    metrics,
                ))
            })
            .when(searching, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_MUTED))
                        .child(group_label(entry.group, strings, self.workspace.locale())),
                )
            })
            .children(
                entry
                    .shortcut
                    .clone()
                    .map(|shortcut| components::kbd(shortcut, metrics)),
            )
    }

    // -----------------------------------------------------------------------
    // Tab menu
    // -----------------------------------------------------------------------

    /// Opens the menu of one tab where the pointer is.
    pub(super) fn open_tab_menu(
        &mut self,
        id: SessionId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab_menu_at(TabMenuTarget::Session(id), event.position, window, cx);
    }

    pub(super) fn open_pending_tab_menu(
        &mut self,
        tab: TabId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab_menu_at(TabMenuTarget::Tab(tab), event.position, window, cx);
    }

    /// The menu takes the keyboard while it is open, so Escape closes it even when a
    /// terminal had the focus (Escape in a terminal belongs to the program in it).
    fn open_tab_menu_at(
        &mut self,
        target: TabMenuTarget,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.remember_focus(window, cx);
        self.accent_hover = None;
        self.tab_menu = Some((target, position));
        self.tab_menu_cursor = None;
        self.tab_menu_swatch = None;
        self.tab_menu_scroll = gpui::ScrollHandle::new();
        window.focus(&self.root_focus.clone());
        cx.notify();
    }

    /// Opens the menu of the strip's tab at `index` from the keyboard, under that tab
    /// and with its first command marked (R1, R9).
    pub(super) fn open_tab_menu_from_key(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = self.workspace.layout();
        let target = match layout.anchor_of(index) {
            Some(id) => TabMenuTarget::Session(id),
            None => match layout.tabs().get(index) {
                Some(tab) => TabMenuTarget::Tab(tab.id()),
                None => return,
            },
        };
        // The menu keeps itself below the header, so only its left edge is chosen here.
        // A compact row does not scroll: its one tab is at the row's start.
        let left = (!self.header_compact())
            .then(|| self.tab_scroll.bounds_for_item(index))
            .flatten()
            .map_or(px(0.0), |bounds| bounds.left() + self.tab_scroll.offset().x);
        self.open_tab_menu_at(target, gpui::point(left, px(0.0)), window, cx);
        self.tab_menu_cursor = self
            .tab_menu_rows(target, cx)
            .into_iter()
            .flatten()
            .find_map(|(action, enabled)| enabled.then_some(action));
    }

    pub(super) fn open_batch_tool(&mut self, cx: &mut Context<Self>) {
        if self.tool.is_some() {
            self.tool = None;
            self.forwards.close_editor();
            self.pending_exposure = None;
            self.forward_confirm = None;
            self.snippet_panel.keep();
            self.snippet_panel.end_edit();
        }
        self.close_import_for_replacement(cx);
        self.close_editors_for_replacement(cx);
        self.remember_tool_focus_pending = true;
        if self.batch.show_active_run() {
            self.enter_batch_destination(cx);
        } else {
            self.open_batch_preview(cx);
        }
    }

    /// Whether a tab menu is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn tab_menu_open(&self) -> bool {
        self.tab_menu.is_some()
    }

    /// The number the sidebar shows beside a destination.
    #[allow(dead_code)]
    #[must_use]
    pub fn sidebar_count(&self, destination: Destination) -> usize {
        self.badge_count(destination)
    }

    /// Closes the tab menu and gives the keyboard back to what was on screen.
    pub(super) fn close_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_menu.take().is_some() {
            self.accent_hover = None;
            self.tab_menu_cursor = None;
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Opens the right-click menu of a saved host or connection row at the pointer.
    pub(super) fn open_host_menu(
        &mut self,
        id: shellune_core::HostId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_host_menu_at(id, event.position, window, cx);
    }

    /// Opens a record's menu from its visible More button as well as a right press.
    pub(super) fn open_host_menu_at(
        &mut self,
        id: shellune_core::HostId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.remember_focus(window, cx);
        self.hosts_cursor = Some(id);
        self.host_menu = Some((id, position));
        window.focus(&self.root_focus.clone());
        cx.notify();
    }

    /// Whether a host right-click menu is open.
    #[cfg(test)]
    #[must_use]
    pub fn host_menu_open(&self) -> bool {
        self.host_menu.is_some()
    }

    /// Closes the host right-click menu and restores focus.
    pub(super) fn close_host_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_menu.take().is_some() {
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// The right-click context menu of a saved host or connection row.
    pub(super) fn host_menu_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let (id, position) = self.host_menu?;
        let record = self.book.connection(id)?;
        let is_ssh = record.protocol() == shellune_core::ProtocolKind::Ssh;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let viewport = window.viewport_size();
        // The shared menu entry and card: a host's menu is the same object as a tab's
        // or a file's (R6).
        let item = |label: &'static str, selector: &'static str, icon: Icon, danger: bool| {
            components::menu_entry(label, selector, Some(icon), true, danger, metrics)
        };
        let divider = || components::menu_divider(metrics);
        let max_height =
            (viewport.height - metrics.header_height() - metrics.space(spacing::LOOSE))
                .max(metrics.scale(MENU_MIN_HEIGHT));
        let mut menu = components::menu_card("host.menu", metrics)
            .id("host.menu")
            .max_h(max_height)
            .overflow_y_scroll()
            .child(
                item(
                    if self.record_is_open(id) {
                        copy::redesign_ux::redesign_ux_for(self.workspace.locale()).host_session_new
                    } else {
                        strings.remote_connect
                    },
                    "host.menu.connect",
                    Icon::Plug,
                    false,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_host_menu(window, cx);
                    this.connect_saved_connection(id, cx);
                })),
            );
        if self.workspace.layout().active_pane().is_some() {
            menu = menu
                .child(
                    item(
                        ux.host_connect_split_right,
                        "host.menu.split_right",
                        Icon::SplitRight,
                        false,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.connect_saved_connection_in(id, Some(SplitAxis::LeftRight), cx);
                    })),
                )
                .child(
                    item(
                        ux.host_connect_split_down,
                        "host.menu.split_down",
                        Icon::SplitDown,
                        false,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.connect_saved_connection_in(id, Some(SplitAxis::TopBottom), cx);
                    })),
                );
        }
        if is_ssh {
            menu = menu
                .child(
                    item(
                        ux.host_open_files,
                        "host.menu.files",
                        Icon::FolderOpen,
                        false,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.open_saved_files(id, window, cx);
                    })),
                )
                .child(
                    item(
                        strings.forward_open,
                        "host.menu.forwards",
                        Icon::Forward,
                        false,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.open_saved_forwards(id, cx);
                    })),
                );
        }
        if self.notes_enabled {
            menu = menu.child(
                item(
                    copy::notes_for(self.workspace.locale()).host_menu_notes,
                    "host.menu.notes",
                    Icon::File,
                    false,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_host_menu(window, cx);
                    this.open_notes_for_host(id, cx);
                })),
            );
        }
        let delete_label = if is_ssh {
            strings.host_delete
        } else {
            strings.connection_delete
        };
        let is_favorite = self.book.is_favorite(id);
        let (favorite_label, favorite_icon) = if is_favorite {
            (ux.favorite_remove, Icon::StarFilled)
        } else {
            (ux.favorite_add, Icon::Star)
        };
        menu = menu
            .child(
                item(favorite_label, "host.menu.favorite", favorite_icon, false).on_click(
                    cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.toggle_favorite(id, cx);
                    }),
                ),
            )
            .child(divider())
            .child(
                item(
                    ux.host_copy_target,
                    "host.menu.copy_target",
                    Icon::Copy,
                    false,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_host_menu(window, cx);
                    this.copy_host_address(id, window, cx);
                })),
            )
            .child(
                item(strings.host_edit, "host.menu.edit", Icon::Pencil, false).on_click(
                    cx.listener(move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.edit_saved_connection(id, cx);
                    }),
                ),
            )
            .child(
                item(
                    strings.connection_duplicate,
                    "host.menu.duplicate",
                    Icon::Copy,
                    false,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_host_menu(window, cx);
                    this.duplicate_saved_connection(id, cx);
                })),
            )
            .child(
                item(
                    ux.host_move_to_group,
                    "host.menu.move_group",
                    Icon::Folder,
                    false,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_host_menu(window, cx);
                    this.open_group_dialog(
                        crate::app::hosts::GroupAction::MoveSingle(id),
                        window,
                        cx,
                    );
                })),
            )
            .child(divider())
            .child(
                item(delete_label, "host.menu.delete", Icon::Trash, true).on_click(cx.listener(
                    move |this, _event, window, cx| {
                        this.close_host_menu(window, cx);
                        this.ask_delete_host(id, cx);
                    },
                )),
            );

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("host.menu.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.close_host_menu(window, cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(clamp_menu(
                                position,
                                viewport,
                                metrics.scale(HOST_MENU_WIDTH),
                                metrics.header_height() + metrics.space(spacing::HALF),
                            ))
                            .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .occlude()
                                    .child(components::menu_enter(menu, "host.menu.enter")),
                            ),
                    ),
            ),
        )
    }

    /// Opens another session like `id`: the same shell, or a new session tab for the
    /// same host directly inside the terminal workspace.
    pub fn duplicate_session(
        &mut self,
        id: SessionId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.workspace.session(id) else {
            return;
        };
        let kind = session.kind().clone();
        // A duplicate is a new tab, not a split of the pane that was armed.
        self.security_reset_reveal();
        self.workspace.clear_armed();
        match kind {
            SessionKind::Local { shell } => {
                if self.workspace.destination() != Destination::LocalShells {
                    self.workspace.select(Destination::LocalShells);
                }
                self.session_terminal = true;
                if let Some(shell) = self.shell_of_session(id, shell) {
                    self.start_shell_from(shell, Some(id), cx);
                }
            }
            SessionKind::Remote { host } => {
                if let Some(saved) = self.book.host(host).cloned() {
                    self.open_remote_duplicate(&saved, false, cx);
                } else if let Some((_, unsaved)) =
                    self.unsaved.iter().find(|(sid, _)| *sid == id).cloned()
                {
                    self.open_remote_duplicate(&unsaved, true, cx);
                }
            }
            SessionKind::Rdp { host }
            | SessionKind::Vnc { host }
            | SessionKind::Serial { host }
            | SessionKind::Telnet { host } => {
                if self.book.connection(host).is_some() {
                    if self.workspace.destination() != Destination::LocalShells {
                        self.workspace.select(Destination::LocalShells);
                    }
                    self.session_terminal = true;
                    self.connect_saved_connection(host, cx);
                }
            }
        }
    }

    /// Closes every tab in `ids`.
    ///
    /// Sessions with active transfers or forwards are never silently dropped: non-busy
    /// sessions close immediately, the first busy session prompts for confirmation, and
    /// subsequent busy sessions are queued in order so every one is confirmed or kept.
    pub fn close_sessions(&mut self, ids: Vec<SessionId>, cx: &mut Context<Self>) {
        for id in ids {
            if self.close_needs_confirmation(id) {
                if self.closing.is_none() {
                    self.closing = Some(id);
                } else if self.closing != Some(id) && !self.closing_queue.contains(&id) {
                    self.closing_queue.push_back(id);
                }
                continue;
            }
            self.close_session(id, cx);
        }
        cx.notify();
    }

    /// The tab a tab menu acts on: its place in the strip, itself, and the session it is
    /// known by when it has one.
    fn tab_menu_subject(
        &self,
        target: TabMenuTarget,
    ) -> Option<(usize, Option<TabId>, Option<SessionId>)> {
        let layout = self.workspace.layout();
        match target {
            TabMenuTarget::Session(id) => {
                let index =
                    (0..layout.tabs().len()).find(|index| layout.anchor_of(*index) == Some(id))?;
                Some((index, self.workspace.tab_of_session(id), Some(id)))
            }
            TabMenuTarget::Tab(tab) => {
                let index = layout.tabs().iter().position(|entry| entry.id() == tab)?;
                Some((index, Some(tab), layout.anchor_of(index)))
            }
        }
    }

    /// The rows of a tab's menu in the order they are drawn and walked, each with whether
    /// it can run now; `None` is the hairline between groups.
    fn tab_menu_rows(&self, target: TabMenuTarget, cx: &App) -> Vec<Option<(TabMenuAction, bool)>> {
        let Some((index, tab, session)) = self.tab_menu_subject(target) else {
            return Vec::new();
        };
        let layout = self.workspace.layout();
        let tab_count = layout.tabs().len();
        let mut rows = Vec::new();
        // The tab is known by the pane that has its keyboard, so that is the one a
        // reconnect restarts; the entry is only there when another attempt can help.
        match (session, tab) {
            (Some(id), _) if self.may_reconnect_session(id) => {
                rows.extend([Some((TabMenuAction::Reconnect, true)), None]);
            }
            (None, Some(tab)) => {
                let can_connect = self.pending_tab_can_connect(tab);
                rows.extend([Some((TabMenuAction::Connect, can_connect)), None]);
            }
            _ => {}
        }
        if tab.is_some_and(|tab| {
            self.shows_terminal(self.workspace.destination())
                && layout.active_pane().is_some()
                && layout.active_tab_id() != Some(tab)
        }) {
            rows.extend([
                Some((TabMenuAction::Merge(SplitAxis::LeftRight), true)),
                Some((TabMenuAction::Merge(SplitAxis::TopBottom), true)),
                None,
            ]);
        }
        let can_duplicate =
            session.is_some() || tab.is_some_and(|tab| self.pending_tab_can_duplicate(tab));
        rows.push(Some((TabMenuAction::Duplicate, can_duplicate)));
        rows.push(Some((TabMenuAction::Rename, tab.is_some())));
        if let Some(tab) = tab {
            if self.detachable_pane(tab).is_some() {
                rows.push(Some((TabMenuAction::DetachPane, true)));
            }
            // Broadcast input of this tab: offered only when it has two terminals; once
            // it runs, its members are chosen again or it is stopped from here (R1). A
            // tab with fewer has nothing to broadcast to, so it is not offered (R7).
            if self.broadcast_group(tab).is_some() {
                rows.push(Some((TabMenuAction::BroadcastChoose, true)));
                rows.push(Some((TabMenuAction::BroadcastStop, true)));
            } else if self.broadcast_possible(tab) {
                rows.push(Some((TabMenuAction::BroadcastStart, true)));
            }
        }
        if let Some(host) = self.tab_menu_forward_host(tab, session) {
            rows.push(Some((TabMenuAction::Forwards(host), true)));
        }
        rows.push(None);
        if tab.is_some() {
            rows.push(Some((TabMenuAction::Accents, true)));
        }
        rows.push(None);
        rows.push(Some((TabMenuAction::MoveLeft, index > 0)));
        rows.push(Some((TabMenuAction::MoveRight, index + 1 < tab_count)));
        if let Some(tab) = tab {
            let can_move = !self.tab_has_connecting_attempt(tab);
            rows.push(Some((TabMenuAction::MoveToNewWindow, can_move)));
            for (window, number, _handle) in
                crate::app::hub::AppHub::sibling_windows(self.window_id, self.store.root(), cx)
            {
                rows.push(Some((
                    TabMenuAction::MoveToWindow { window, number },
                    can_move,
                )));
            }
        }
        rows.push(None);
        rows.push(Some((TabMenuAction::Close, true)));
        rows.push(Some((TabMenuAction::CloseOthers, tab_count > 1)));
        rows.push(Some((TabMenuAction::CloseRight, index + 1 < tab_count)));
        rows
    }

    /// The saved host whose forwards a tab's menu opens, if it has one.
    fn tab_menu_forward_host(
        &self,
        tab: Option<TabId>,
        session: Option<SessionId>,
    ) -> Option<HostId> {
        let host = match session {
            Some(id) => match self.workspace.session(id)?.kind() {
                SessionKind::Remote { host } => *host,
                _ => return None,
            },
            None => match first_target(self.workspace.layout().tab(tab?)?.root())? {
                PaneTarget::Remote { host } => *host,
                _ => return None,
            },
        };
        self.book.host(host).map(|_| host)
    }

    /// The words, selector, icon and shortcut in force of one command of a tab's menu.
    fn tab_menu_visual(
        &self,
        action: TabMenuAction,
    ) -> (SharedString, &'static str, Icon, Option<String>) {
        let strings = self.strings();
        let ux = copy::ux_for(self.workspace.locale());
        let broadcast = copy::broadcast_for(self.workspace.locale());
        let shortcut = match action {
            TabMenuAction::Reconnect => self.keymap.label("session.reconnect"),
            TabMenuAction::BroadcastStart | TabMenuAction::BroadcastStop => {
                self.keymap.label("broadcast.toggle")
            }
            TabMenuAction::Close => self.keymap.label("tab.close"),
            _ => None,
        };
        let (label, selector, icon) = match action {
            TabMenuAction::Reconnect => (
                strings.session_reconnect,
                "tab.menu.reconnect",
                Icon::Refresh,
            ),
            TabMenuAction::Connect => (strings.pane_connect, "tab.menu.connect", Icon::Plug),
            TabMenuAction::Merge(SplitAxis::LeftRight) => (
                ux.tab_menu_merge_split_right,
                "tab.menu.merge_split_right",
                Icon::SplitRight,
            ),
            TabMenuAction::Merge(SplitAxis::TopBottom) => (
                ux.tab_menu_merge_split_down,
                "tab.menu.merge_split_down",
                Icon::SplitDown,
            ),
            TabMenuAction::Duplicate => {
                (strings.tab_menu_duplicate, "tab.menu.duplicate", Icon::Copy)
            }
            TabMenuAction::Rename => (strings.tab_menu_rename, "tab.menu.rename", Icon::Pencil),
            TabMenuAction::DetachPane => (
                ux.pane_detach_to_tab,
                "tab.menu.detach_pane",
                Icon::Maximize,
            ),
            TabMenuAction::BroadcastChoose => (
                broadcast.choose,
                "tab.menu.broadcast.choose",
                Icon::Broadcast,
            ),
            TabMenuAction::BroadcastStart => {
                (broadcast.start, "tab.menu.broadcast.start", Icon::Broadcast)
            }
            TabMenuAction::BroadcastStop => {
                (broadcast.stop, "tab.menu.broadcast.stop", Icon::Broadcast)
            }
            TabMenuAction::Forwards(_) => (ux.session_forwards, "tab.menu.forwards", Icon::Forward),
            TabMenuAction::Accents => (strings.tab_accent_label, "tab.menu.accents", Icon::Star),
            TabMenuAction::MoveLeft => (
                strings.tab_menu_move_left,
                "tab.menu.move_left",
                Icon::ChevronLeft,
            ),
            TabMenuAction::MoveRight => (
                strings.tab_menu_move_right,
                "tab.menu.move_right",
                Icon::ChevronRight,
            ),
            TabMenuAction::MoveToNewWindow => (
                strings.tab_menu_move_to_new_window,
                "tab.menu.move_new_window",
                Icon::Maximize,
            ),
            TabMenuAction::MoveToWindow { number, .. } => {
                let label = copy::fill(
                    strings.tab_menu_move_to_window,
                    &[("number", &number.to_string())],
                );
                return (label.into(), "tab.menu.move_window", Icon::ArrowRight, None);
            }
            TabMenuAction::Close => (strings.tab_menu_close, "tab.menu.close", Icon::Close),
            TabMenuAction::CloseOthers => (
                strings.tab_menu_close_others,
                "tab.menu.close_others",
                Icon::Layers,
            ),
            TabMenuAction::CloseRight => (
                strings.tab_menu_close_right,
                "tab.menu.close_right",
                Icon::ArrowRight,
            ),
        };
        (label.into(), selector, icon, shortcut)
    }

    /// Runs one command of a tab's menu, from its click or its key: one path, so the two
    /// cannot diverge. The menu closes first, except for a colour, which leaves it up to
    /// show the choice.
    fn run_tab_menu(
        &mut self,
        target: TabMenuTarget,
        action: TabMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, tab, session)) = self.tab_menu_subject(target) else {
            self.close_tab_menu(window, cx);
            return;
        };
        if action == TabMenuAction::Accents {
            if let Some(tab) = tab {
                self.set_tab_accent(tab, self.tab_menu_swatch, cx);
            }
            return;
        }
        self.close_tab_menu(window, cx);
        let count = self.workspace.layout().tabs().len();
        // Opened from the strip, the menu gives the keyboard back to its tab, which may
        // be about to leave the strip.
        let keyboard_on_tab = tab.is_some_and(|tab| {
            self.tab_focuses
                .borrow()
                .get(&tab)
                .is_some_and(|focus| focus.is_focused(window))
        });
        match (action, session, tab) {
            (TabMenuAction::Reconnect, Some(id), _) => {
                if self.may_reconnect_session(id) {
                    self.reconnect_session(id, cx);
                }
            }
            (TabMenuAction::Connect, _, Some(tab)) => {
                self.connect_pending_tab_from_menu(tab, window, cx);
            }
            (TabMenuAction::Merge(axis), _, Some(tab)) => {
                self.merge_tab_into_active_split(tab, axis, window, cx);
            }
            (TabMenuAction::Duplicate, Some(id), _) => self.duplicate_session(id, window, cx),
            (TabMenuAction::Duplicate, None, Some(tab)) => {
                self.duplicate_pending_tab(tab, window, cx);
            }
            (TabMenuAction::Rename, _, Some(tab)) => self.open_tab_rename(tab, window, cx),
            (TabMenuAction::DetachPane, _, Some(tab)) => {
                if let Some(pane) = self.detachable_pane(tab) {
                    self.detach_pane_to_tab(pane, window, cx);
                }
            }
            (TabMenuAction::BroadcastChoose | TabMenuAction::BroadcastStart, _, Some(tab)) => {
                self.start_broadcast(tab, window, cx);
            }
            (TabMenuAction::BroadcastStop, _, Some(tab)) => self.stop_broadcast(tab, window, cx),
            (TabMenuAction::Forwards(host), _, _) => {
                self.show_forwards_scope(crate::app::forwarding::ForwardScope::Host(host), cx);
            }
            (TabMenuAction::MoveLeft, Some(id), _) => self.reorder_tab(id, -1, cx),
            (TabMenuAction::MoveLeft, None, Some(tab)) => self.reorder_tab_by_id(tab, -1, cx),
            (TabMenuAction::MoveRight, Some(id), _) => self.reorder_tab(id, 1, cx),
            (TabMenuAction::MoveRight, None, Some(tab)) => self.reorder_tab_by_id(tab, 1, cx),
            (TabMenuAction::MoveToNewWindow, _, Some(tab)) => {
                self.move_tab_to_new_window(tab, None, cx);
            }
            (TabMenuAction::MoveToWindow { window, .. }, _, Some(tab)) => {
                self.move_tab_to_window(tab, window, cx);
            }
            (TabMenuAction::Close, Some(id), _) => self.request_close_tab_anchor(id, cx),
            (TabMenuAction::Close, None, Some(tab)) => self.close_tab_by_id(tab, cx),
            (TabMenuAction::CloseOthers, Some(id), _) => self.close_other_tabs(id, cx),
            (TabMenuAction::CloseOthers, None, Some(tab)) => self.close_other_tabs_by_id(tab, cx),
            (TabMenuAction::CloseRight, Some(id), _) => self.close_tabs_after(id, cx),
            (TabMenuAction::CloseRight, None, Some(tab)) => self.close_tabs_after_by_id(tab, cx),
            _ => {}
        }
        if keyboard_on_tab
            && matches!(
                action,
                TabMenuAction::Close
                    | TabMenuAction::MoveToNewWindow
                    | TabMenuAction::MoveToWindow { .. }
            )
        {
            self.refocus_strip_after_removal(index, count, window, cx);
        }
    }

    /// One key while a tab's menu is open: Up, Down, Home and End walk the commands that
    /// can run, Left and Right the colours of their row, and Enter or Space run the
    /// marked one; Escape closes the menu with the window's other layers. Says whether
    /// the key was the menu's (R1, R9).
    pub(super) fn tab_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((target, _)) = self.tab_menu else {
            return false;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.number_of_modifiers() != 0 {
            return false;
        }
        let key = keystroke.key.as_str();
        let rows = self.tab_menu_rows(target, cx);
        let enabled: Vec<TabMenuAction> = rows
            .iter()
            .flatten()
            .filter_map(|(action, enabled)| enabled.then_some(*action))
            .collect();
        // The mark is the command itself, not its place: a row that comes or goes while
        // the menu is open cannot slide another command under it.
        let at = self
            .tab_menu_cursor
            .and_then(|cursor| enabled.iter().position(|action| *action == cursor));
        let last = enabled.len().saturating_sub(1);
        let next = match key {
            "down" => at.map_or(0, |at| if at == last { 0 } else { at + 1 }),
            "up" => at.map_or(last, |at| at.checked_sub(1).unwrap_or(last)),
            "home" => 0,
            "end" => last,
            "left" | "right" => {
                if self.tab_menu_cursor == Some(TabMenuAction::Accents) {
                    let swatches: Vec<Option<TabAccent>> = std::iter::once(None)
                        .chain(TabAccent::ALL.into_iter().map(Some))
                        .collect();
                    let count = swatches.len();
                    let at = swatches
                        .iter()
                        .position(|swatch| *swatch == self.tab_menu_swatch)
                        .unwrap_or(0);
                    let step = if key == "left" { count - 1 } else { 1 };
                    self.tab_menu_swatch = swatches[(at + step) % count];
                    cx.notify();
                }
                return true;
            }
            "enter" | "space" => {
                // A key held down since before the menu opened chooses nothing.
                if !event.is_held
                    && let Some(at) = at
                {
                    self.run_tab_menu(target, enabled[at], window, cx);
                }
                return true;
            }
            _ => return false,
        };
        self.tab_menu_cursor = enabled.get(next).copied();
        if self.tab_menu_cursor == Some(TabMenuAction::Accents) {
            // The row starts at the colour that is set.
            self.tab_menu_swatch = self
                .tab_menu_subject(target)
                .and_then(|(_, tab, _)| tab)
                .and_then(|tab| self.workspace.tab_accent(tab));
        }
        if let Some(row) = rows
            .iter()
            .position(|row| row.is_some_and(|(action, _)| Some(action) == self.tab_menu_cursor))
        {
            self.tab_menu_scroll.scroll_to_item(row);
        }
        cx.notify();
        true
    }

    /// The rows of the menu of the tab known by session `id`, by selector, each with
    /// whether it can run, for a test.
    #[cfg(test)]
    pub fn tab_menu_selectors_for_test(
        &self,
        id: SessionId,
        cx: &App,
    ) -> Vec<(&'static str, bool)> {
        self.tab_menu_rows(TabMenuTarget::Session(id), cx)
            .into_iter()
            .flatten()
            .map(|(action, enabled)| (self.tab_menu_visual(action).1, enabled))
            .collect()
    }

    /// The selector of the tab menu's row the keyboard is on, and the colour marked in
    /// the row of colours, for a test.
    #[cfg(test)]
    pub fn tab_menu_keys_for_test(&self) -> (Option<&'static str>, Option<TabAccent>) {
        (
            self.tab_menu_cursor
                .map(|action| self.tab_menu_visual(action).1),
            self.tab_menu_swatch,
        )
    }

    /// The tab menu, where it was opened.
    pub(super) fn tab_menu_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let (target, position) = self.tab_menu?;
        let (_, tab, _) = self.tab_menu_subject(target)?;
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        // The menu holds more than it used to (a name, the colours and the close
        // actions), so it caps its own height and scrolls: at 200% text in the
        // smallest window the last entry still has to be reachable (R4).
        let max_height =
            (viewport.height - metrics.header_height() - metrics.space(spacing::LOOSE))
                .max(metrics.scale(MENU_MIN_HEIGHT));
        let mut menu = components::menu_card("tab.menu", metrics)
            .id("tab.menu")
            .min_w(metrics.scale(TAB_MENU_MIN_WIDTH))
            .max_h(max_height)
            .track_scroll(&self.tab_menu_scroll)
            .overflow_y_scroll();
        // One child for each row, so a row's place is also its place in the scroll.
        for row in self.tab_menu_rows(target, cx) {
            let Some((action, enabled)) = row else {
                menu = menu.child(components::menu_divider(metrics));
                continue;
            };
            let marked = self.tab_menu_cursor == Some(action);
            if action == TabMenuAction::Accents {
                let keyboard = marked.then_some(self.tab_menu_swatch);
                menu = menu.children(
                    tab.map(|tab| self.tab_accent_choices(tab, AccentRow::Menu, keyboard, cx)),
                );
                continue;
            }
            let (label, selector, icon, shortcut) = self.tab_menu_visual(action);
            // The shared menu entry, with the shortcut in force at its far end: the tab's
            // menu is the same object as every other menu (R2).
            let entry = components::menu_entry_selected(
                label,
                selector,
                Some(icon),
                enabled,
                false,
                marked,
                metrics,
            )
            .children(shortcut.map(|shortcut| components::menu_shortcut(shortcut, metrics)))
            .when(enabled, |entry| {
                entry.on_click(cx.listener(move |this, _event, window, cx| {
                    this.run_tab_menu(target, action, window, cx);
                }))
            });
            menu = menu.child(match action {
                TabMenuAction::MoveToWindow { number, .. } => entry
                    .id((selector, number))
                    .debug_selector(move || format!("{selector}.{number}"))
                    .into_any_element(),
                _ => entry.into_any_element(),
            });
        }

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("tab.menu.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.close_tab_menu(window, cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(clamp_menu(
                                position,
                                viewport,
                                metrics.scale(TAB_MENU_WIDTH),
                                metrics.header_height() + metrics.space(spacing::HALF),
                            ))
                            .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .occlude()
                                    .child(components::menu_enter(menu, "tab.menu.enter")),
                            ),
                    ),
            ),
        )
    }
}

/// A command of a tab's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabMenuAction {
    Reconnect,
    Connect,
    /// Take this tab's panes into the tab on screen.
    Merge(SplitAxis),
    Duplicate,
    Rename,
    DetachPane,
    BroadcastChoose,
    BroadcastStart,
    BroadcastStop,
    Forwards(HostId),
    /// The row of colours.
    Accents,
    MoveLeft,
    MoveRight,
    MoveToNewWindow,
    MoveToWindow {
        window: gpui::WindowId,
        number: usize,
    },
    Close,
    CloseOthers,
    CloseRight,
}

/// Places a tab menu at the pointer, inside the window and below the tab bar, so it
/// never covers the tab's own tooltip or the tab it belongs to.
pub(super) fn clamp_menu(
    position: Point<Pixels>,
    viewport: gpui::Size<Pixels>,
    width: Pixels,
    top: Pixels,
) -> Point<Pixels> {
    Point {
        x: position.x.min(viewport.width - width).max(px(0.0)),
        y: position.y.max(top),
    }
}

/// The first pane's target of a tab that has not been started.
///
/// A waiting tab has no session to describe it, so its target is read from the tree
/// the snapshot restored. Nothing here is opened.
fn first_target(node: &Node) -> Option<&PaneTarget> {
    match node {
        Node::Leaf(leaf) => Some(leaf.target()),
        Node::Split { first, second, .. } => first_target(first).or_else(|| first_target(second)),
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Tab identity: its own name, its colour and the list of every tab (R2)
    // -----------------------------------------------------------------------

    /// The colour choices of one tab, as a labelled row of swatches.
    ///
    /// The chosen colour carries a ring and the rest do not, so the row says which one
    /// is set without relying on the mark on the tab being visible. Choosing a colour
    /// changes the mark at once and nothing else: the state, the target and the name of
    /// every tab stay what they are.
    ///
    /// A swatch is a control like the button beside it, so it answers the pointer the
    /// same way: the fill and ring of a hovered or pressed swatch come from
    /// [`theme::accent_swatch_face`], and the chosen one keeps its ring in every state.
    /// The swatch named by `keyboard` wears the focus ring instead: the check on the
    /// chosen one still tells the two apart.
    fn tab_accent_choices(
        &self,
        tab: TabId,
        row: AccentRow,
        keyboard: Option<Option<TabAccent>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let chosen = self.workspace.tab_accent(tab);
        let prefix = row.selector();
        let mut swatches = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::NARROW))
            .py(metrics.space(spacing::HALF))
            .debug_selector(move || format!("{prefix}.accents"));
        // "No colour" is a swatch like the others - an empty ring with a cross - so
        // the row is seven equal choices rather than a button and six dots.
        let none_selector = format!("{prefix}.accent.none");
        let none_face = theme::accent_swatch_face(chosen.is_none(), theme::SwatchState::Resting);
        let none_hover = theme::accent_swatch_face(chosen.is_none(), theme::SwatchState::Hovered);
        swatches = swatches.child(
            div()
                .id(SharedString::from(none_selector.clone()))
                .debug_selector({
                    let selector = none_selector.clone();
                    move || selector.clone()
                })
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(metrics.hit_target())
                .rounded_full()
                .bg(none_face.fill_color())
                .border_1()
                .border_color(if keyboard == Some(None) {
                    theme::swatch(colors::FOCUS_RING)
                } else {
                    none_face.ring_color()
                })
                .cursor_pointer()
                .hover(move |style| {
                    style
                        .bg(none_hover.fill_color())
                        .border_color(none_hover.ring_color())
                })
                .tooltip(components::tooltip(strings.tab_accent_none))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.set_tab_accent(tab, None, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(metrics.scale(TAB_SWATCH_SIZE))
                        .rounded_full()
                        .border_1()
                        .border_color(theme::swatch(colors::TEXT_PLACEHOLDER))
                        .child(icons::icon(
                            Icon::Close,
                            metrics.scale(TAB_SWATCH_MARK_SIZE),
                            theme::swatch(colors::TEXT_MUTED),
                        )),
                ),
        );
        for accent in TabAccent::ALL {
            let selector = format!("{prefix}.accent.{}", accent_selector(accent));
            let selected = chosen == Some(accent);
            let face = self.accent_face(row, accent, chosen);
            let pressed = theme::accent_swatch_face(selected, theme::SwatchState::Pressed);
            swatches = swatches.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.clone()
                    })
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(metrics.hit_target())
                    .rounded_full()
                    .bg(face.fill_color())
                    .border_1()
                    .border_color(if keyboard == Some(Some(accent)) {
                        theme::swatch(colors::FOCUS_RING)
                    } else {
                        face.ring_color()
                    })
                    .cursor_pointer()
                    .active(move |style| {
                        style
                            .bg(pressed.fill_color())
                            .border_color(pressed.ring_color())
                    })
                    // The pointer's own position is what the row draws from, so the
                    // hover a person sees and the hover a test reads are one value.
                    .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                        let on_this_swatch = Some((row, accent));
                        if *hovered && this.accent_hover != on_this_swatch {
                            this.accent_hover = on_this_swatch;
                            cx.notify();
                        } else if !*hovered && this.accent_hover == on_this_swatch {
                            this.accent_hover = None;
                            cx.notify();
                        }
                    }))
                    .tooltip(components::tooltip(copy::tab_accent_label(accent, locale)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_tab_accent(tab, Some(accent), cx);
                    }))
                    // A round drop of the colour; the chosen one carries a check, so
                    // the choice is said by a mark and not only by the ring around it.
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(metrics.scale(TAB_SWATCH_SIZE))
                            .rounded_full()
                            .bg(theme::tab_accent_color(accent))
                            .when(selected, |drop| {
                                drop.child(icons::icon(
                                    Icon::Check,
                                    metrics.scale(TAB_SWATCH_MARK_SIZE),
                                    theme::swatch(colors::ON_ACCENT),
                                ))
                            }),
                    ),
            );
        }
        // The heading names the colour that is set, so the row is read without
        // hovering each drop for its name.
        let chosen_name = chosen.map(|accent| copy::tab_accent_label(accent, locale));
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HALF))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::NARROW))
                    .px(metrics.space(spacing::TIGHT + 2.0))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .child(strings.tab_accent_label)
                    .children(chosen_name.map(|name| {
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .text_color(theme::swatch(colors::TEXT_SECONDARY))
                            .debug_selector(move || format!("{prefix}.accent.chosen"))
                            .child("·")
                            .child(name)
                    })),
            )
            .child(swatches)
    }

    /// The face one swatch of `row` draws for `accent`.
    ///
    /// The drawing and the tests that check the hover and press feedback read this one
    /// place, so what a test asserts is what the swatch is painted with.
    fn accent_face(
        &self,
        row: AccentRow,
        accent: TabAccent,
        chosen: Option<TabAccent>,
    ) -> theme::SwatchFace {
        let state = if self.accent_hover == Some((row, accent)) {
            theme::SwatchState::Hovered
        } else {
            theme::SwatchState::Resting
        };
        theme::accent_swatch_face(chosen == Some(accent), state)
    }

    /// Drops the tab layers whose tab is gone.
    ///
    /// Closing a session can happen while its menu or its name dialog is open (the
    /// close shortcut works behind an overlay). A layer that names a tab nobody has any
    /// more would be describing something that no longer exists.
    pub(super) fn forget_closed_tab_layers(&mut self) {
        let alive = |view: &Self, tab: TabId| view.workspace.layout().tab(tab).is_some();
        if self
            .tab_rename
            .as_ref()
            .is_some_and(|dialog| !alive(self, dialog.tab))
        {
            self.tab_rename = None;
        }
        if let Some((target, _)) = self.tab_menu {
            let tab_alive = match target {
                TabMenuTarget::Session(id) => self
                    .workspace
                    .tab_of_session(id)
                    .is_some_and(|tab| alive(self, tab)),
                TabMenuTarget::Tab(tab) => alive(self, tab),
            };
            if !tab_alive {
                self.tab_menu = None;
            }
        }
    }

    /// Chooses the distinguishing colour of one tab, or clears it.
    fn set_tab_accent(&mut self, tab: TabId, accent: Option<TabAccent>, cx: &mut Context<Self>) {
        if self.workspace.recolor_tab(tab, accent) {
            // The colour is part of the saved layout, like the name and the order.
            self.checkpoint_layout();
        }
        cx.notify();
    }

    /// Opens the dialog that names one tab.
    ///
    /// The field is made per opening, so it starts with the name the tab has now (or
    /// empty when it has none) and its placeholder is in the language on screen.
    pub(super) fn open_tab_rename(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.layout().tab(tab).is_none() {
            return;
        }
        let current = self
            .workspace
            .tab_custom_title(tab)
            .unwrap_or_default()
            .to_owned();
        let placeholder = self.strings().tab_rename_placeholder;
        let field = cx.new(|cx| TextField::with_text(placeholder, &current, cx));
        let view = cx.entity().downgrade();
        field.update(cx, |text_field, _cx| {
            text_field.on_submit(move |_text, _window, app| {
                view.update(app, |view, cx| {
                    view.submit_tab_rename(cx);
                    // The field keeps its text: a refused name stays visible beside the
                    // reason it was refused.
                    false
                })
                .unwrap_or(false)
            });
        });
        let session = self
            .workspace
            .tab_anchors()
            .into_iter()
            .find(|id| self.workspace.tab_of_session(*id) == Some(tab));
        self.remember_focus(window, cx);
        window.focus(field.read(cx).focus_handle());
        self.accent_hover = None;
        self.tab_rename = Some(super::TabRename {
            tab,
            session,
            field,
            problem: None,
            shortened: false,
        });
        cx.notify();
    }

    /// Closes the name dialog and gives the keyboard back to what was on screen.
    pub(super) fn close_tab_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_rename.take().is_some() {
            self.accent_hover = None;
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Closes the name dialog from a control that has no window, returning the keyboard
    /// on the next frame.
    fn close_tab_rename_pending(&mut self, cx: &mut Context<Self>) {
        if self.tab_rename.take().is_some() {
            self.accent_hover = None;
            self.restore_focus_pending = true;
            cx.notify();
        }
    }

    /// Names the tab the dialog is about, or says why the name cannot be used.
    ///
    /// A name longer than [`MAX_TAB_NAME_CHARS`] is not refused. The tab keeps the
    /// first [`MAX_TAB_NAME_CHARS`] characters, and the dialog stays open on that name
    /// with a line saying what was kept and how to change it, so the shortening is
    /// never the quiet difference between what was typed and what the tab says.
    fn submit_tab_rename(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.tab_rename.as_ref() else {
            return;
        };
        let tab = dialog.tab;
        let field = dialog.field.clone();
        let entered = field.read(cx).text().to_owned();
        let name = entered.trim().to_owned();
        if name.is_empty() {
            let reason = self.strings().tab_rename_empty.to_owned();
            if let Some(dialog) = self.tab_rename.as_mut() {
                dialog.problem = Some(reason);
            }
            cx.notify();
            return;
        }
        let kept = tab_name_in_limits(&name);
        let cut = kept.chars().count() < name.chars().count();
        if self.workspace.rename_tab(tab, Some(kept.clone())) {
            self.checkpoint_layout();
        }
        if !cut {
            self.close_tab_rename_pending(cx);
            return;
        }
        // The dialog stays open, holding the name the tab kept, so the line about the
        // cut sits beside what was saved instead of closing over it.
        field.update(cx, |field, cx| field.set_text(kept, cx));
        if let Some(dialog) = self.tab_rename.as_mut() {
            dialog.problem = None;
            dialog.shortened = true;
        }
        cx.notify();
    }

    /// One line of the name dialog about the length limit, with its own selector so a
    /// test can tell the line shown while typing from the one shown after saving.
    fn tab_rename_notice(&self, selector: &'static str, template: &'static str) -> Div {
        let metrics = self.metrics();
        let text = copy::fill(template, &[("max", &MAX_TAB_NAME_CHARS.to_string())]);
        components::banner(Tone::Warning, metrics)
            .debug_selector(move || selector.to_owned())
            .text_color(theme::swatch(colors::TEXT_PRIMARY))
            .child(SharedString::from(text))
    }

    /// Which line the name dialog shows about the length limit, if any.
    ///
    /// The drawing and the tests read this one place, so the line a person sees and the
    /// line a test expects cannot drift apart.
    fn tab_rename_limit(&self, cx: &App) -> Option<TabRenameLimit> {
        let dialog = self.tab_rename.as_ref()?;
        if dialog.field.read(cx).text().trim().chars().count() > MAX_TAB_NAME_CHARS {
            return Some(TabRenameLimit::Typing);
        }
        dialog.shortened.then_some(TabRenameLimit::Saved)
    }

    /// Returns one tab to its automatic title, keeping its colour and its panes.
    fn restore_tab_title(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if self.workspace.rename_tab(tab, None) {
            self.checkpoint_layout();
        }
        self.close_tab_rename_pending(cx);
    }

    /// Whether the list of every tab is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn tab_list_open(&self) -> bool {
        self.tab_list_open
    }

    /// Whether the tab-name dialog is open.
    #[allow(dead_code)]
    #[must_use]
    pub fn tab_rename_open(&self) -> bool {
        self.tab_rename.is_some()
    }

    /// Why the name dialog refused the name that was entered, if it did.
    #[allow(dead_code)]
    #[must_use]
    pub fn tab_rename_problem(&self) -> Option<&str> {
        self.tab_rename
            .as_ref()
            .and_then(|dialog| dialog.problem.as_deref())
    }

    /// Opens the all-tabs list, or closes it when it is open.
    pub(crate) fn toggle_tab_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_list_open {
            self.close_tab_list(window, cx);
            return;
        }
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.host_menu = None;
        self.home_menu = None;
        self.session_menu = None;
        self.session_more = None;
        self.files_menu = None;
        self.remember_focus(window, cx);
        let strings = self.strings();
        let search_field = cx.new(|cx| {
            let mut field = TextField::new(strings.tab_list_search_placeholder, cx);
            field.set_bare(true, cx);
            field
        });
        cx.observe(&search_field, |view, field, cx| {
            let query = field.read(cx).text().to_owned();
            if view.tab_list_query != query {
                view.tab_list_query = query;
                view.tab_list_selected = 0;
                view.tab_list_reveal.set(true);
                cx.notify();
            }
        })
        .detach();
        // The list opens with the keyboard on the tab that is on screen, so Up and Down
        // start from where the user already is and Enter never guesses (R17).
        self.tab_list_selected = self
            .workspace
            .layout()
            .active_tab_id()
            .and_then(|active| {
                (0..self.workspace.layout().tabs().len())
                    .find(|index| self.workspace.layout().tabs()[*index].id() == active)
            })
            .unwrap_or(0);
        self.tab_list_query.clear();
        window.focus(search_field.read(cx).focus_handle());
        self.tab_list_search = Some(search_field);
        self.tab_list_open = true;
        self.tab_list_reveal.set(true);
        cx.notify();
    }

    /// The name the list of all tabs gives one tab: its label, followed by its
    /// automatic name when a program chose the label, so a search for the shell
    /// still finds it and the row never shows only what the program claims (R2).
    fn tab_list_name(&self, id: SessionId) -> String {
        match self.tab_label(id) {
            (title, super::TitleSource::Program) => {
                format!("{title} · {}", self.tab_auto_title(id))
            }
            (title, _) => title,
        }
    }

    /// Indices (into `layout().tabs()`) and identifiers matching the current all-tabs filter.
    fn filtered_tab_list_indices(&self) -> Vec<(usize, TabId, Option<SessionId>)> {
        let strings = self.strings();
        let locale = self.workspace.locale();
        let words: Vec<String> = self
            .tab_list_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let tabs = self.workspace.layout().tabs();
        let anchors = self.workspace.tab_anchors();
        let mut out = Vec::with_capacity(tabs.len());
        for (index, tab) in tabs.iter().enumerate() {
            let tab_id = tab.id();
            let session = anchors
                .iter()
                .copied()
                .find(|id| self.workspace.tab_of_session(*id) == Some(tab_id));
            if !words.is_empty() {
                let name = match session {
                    Some(id) => self.tab_list_name(id),
                    None => tab.display_title().to_owned(),
                };
                let (kind_label, target, state_label) =
                    match session.and_then(|id| self.workspace.session(id)) {
                        Some(sess) => {
                            let kind = PaneKind::of(sess.kind());
                            let (kind_label, _, _) = kind_badge_parts(kind, strings);
                            let target = match sess.kind() {
                                SessionKind::Local { .. } => {
                                    program_label(&session_target(&self.book, sess))
                                }
                                _ => self.target_of(sess),
                            };
                            (
                                kind_label,
                                target,
                                copy::session_state_label(sess.state(), locale),
                            )
                        }
                        None => {
                            let kind = first_target(tab.root())
                                .map(|target| match target {
                                    PaneTarget::Local { .. } => PaneKind::Local,
                                    PaneTarget::Remote { .. } => PaneKind::Remote,
                                    PaneTarget::Rdp { .. } | PaneTarget::Vnc { .. } => {
                                        PaneKind::Desktop
                                    }
                                    PaneTarget::Serial { .. } => PaneKind::Serial,
                                    PaneTarget::Telnet { .. } => PaneKind::Telnet,
                                })
                                .unwrap_or(PaneKind::Local);
                            let (kind_label, _, _) = kind_badge_parts(kind, strings);
                            let target = first_target(tab.root())
                                .map(|target| match target {
                                    PaneTarget::Local { shell, .. } => shell
                                        .as_deref()
                                        .map(program_label)
                                        .unwrap_or_else(|| strings.session_kind_local.to_owned()),
                                    PaneTarget::Remote { host }
                                    | PaneTarget::Rdp { host }
                                    | PaneTarget::Vnc { host }
                                    | PaneTarget::Serial { host }
                                    | PaneTarget::Telnet { host } => {
                                        self.saved_target(*host).unwrap_or_else(|| host.to_string())
                                    }
                                })
                                .unwrap_or_default();
                            (kind_label, target, strings.pane_pending.to_owned())
                        }
                    };
                let accent_text = tab
                    .accent()
                    .map(|accent| copy::tab_accent_label(accent, locale))
                    .unwrap_or_default();
                let haystack = format!(
                    "{} {} {} {} {}",
                    name, target, kind_label, state_label, accent_text
                )
                .to_lowercase();
                if !words.iter().all(|word| haystack.contains(word.as_str())) {
                    continue;
                }
            }
            out.push((index, tab_id, session));
        }
        out
    }

    /// The keys the all-tabs list reads while it has the keyboard.
    ///
    /// The list is a dialog of its own: it answers the arrow keys, Enter, F2 (rename),
    /// Delete (close) and Escape rather than letting them reach the terminal behind it.
    fn tab_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        let filtered = self.filtered_tab_list_indices();
        let count = filtered.len();
        match event.keystroke.key.as_str() {
            "down" => {
                self.tab_list_selected = palette::step(self.tab_list_selected, 1, count);
                self.tab_list_reveal.set(true);
                cx.notify();
                cx.stop_propagation();
            }
            "up" => {
                self.tab_list_selected = palette::step(self.tab_list_selected, -1, count);
                self.tab_list_reveal.set(true);
                cx.notify();
                cx.stop_propagation();
            }
            "enter" if count > 0 => {
                let pos = self.tab_list_selected.min(count - 1);
                let (index, _, _) = filtered[pos];
                self.close_tab_list(window, cx);
                self.select_tab(index, window, cx);
                cx.stop_propagation();
            }
            "f2" if count > 0 => {
                let pos = self.tab_list_selected.min(count - 1);
                let (_, tab_id, _) = filtered[pos];
                self.close_tab_list(window, cx);
                self.open_tab_rename(tab_id, window, cx);
                cx.stop_propagation();
            }
            "delete" if count > 0 => {
                let pos = self.tab_list_selected.min(count - 1);
                let (index, _, session) = filtered[pos];
                if let Some(id) = session {
                    self.request_close_tab_anchor(id, cx);
                    if self.closing.is_some() {
                        self.close_tab_list(window, cx);
                    }
                } else {
                    self.close_pending_tab(index, cx);
                }
                let remaining = self.filtered_tab_list_indices().len();
                if remaining == 0 && self.workspace.layout().tabs().is_empty() {
                    self.close_tab_list(window, cx);
                } else {
                    self.tab_list_selected =
                        self.tab_list_selected.min(remaining.saturating_sub(1));
                }
                cx.notify();
                cx.stop_propagation();
            }
            "escape" => {
                self.close_tab_list(window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    /// Closes the all-tabs list and gives the keyboard back to what was on screen.
    pub(super) fn close_tab_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.tab_list_open) {
            self.tab_list_search = None;
            self.tab_list_query.clear();
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn tab_list_open_for_test(&self) -> bool {
        self.tab_list_open
    }

    /// The list of every open tab, drawn over the page.
    ///
    /// The strip can only show the tabs that fit; this list shows all of them, in strip
    /// order, with the target, the kind and the state of each, so a session can be found
    /// by what it connects to and not only by its name (R2, R4). Choosing a row shows
    /// that tab; the pencil names it and the colours give it a mark.
    pub(super) fn tab_list_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if !self.tab_list_open {
            return None;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let filtered = self.filtered_tab_list_indices();
        let active = self.workspace.layout().active_tab_id();
        let selected = self.tab_list_selected.min(filtered.len().saturating_sub(1));
        let (header, subtitle) = self.modal_header(
            Some(Icon::Layers),
            strings.tab_list_title.to_owned(),
            Some(strings.tab_list_hint.to_owned()),
            "tabs.list.close",
            cx,
            |this, cx| {
                this.tab_list_open = false;
                this.tab_list_search = None;
                this.tab_list_query.clear();
                this.restore_focus_pending = true;
                cx.notify();
            },
        );
        let search_bar = self.tab_list_search.as_ref().map(|field| {
            let focused = field.read(cx).focus_handle().is_focused(window);
            div()
                .debug_selector(|| "tabs.list.search".to_owned())
                .child(components::search_field(
                    field.clone().into_any_element(),
                    None,
                    None,
                    if focused {
                        components::ControlState::Focused
                    } else {
                        components::ControlState::Resting
                    },
                    metrics,
                ))
        });
        let mut rows = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "tabs.list".to_owned());
        if filtered.is_empty() {
            rows = rows.child(
                div()
                    .py(metrics.space(spacing::WIDE))
                    .text_center()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .debug_selector(|| "tabs.list.empty".to_owned())
                    .child(strings.tab_list_empty_search),
            );
        }
        for (filtered_pos, &(index, tab_id, session)) in filtered.iter().enumerate() {
            let Some(tab) = self.workspace.layout().tabs().get(index) else {
                continue;
            };
            let name = match session {
                Some(id) => self.tab_list_name(id),
                None => tab.display_title().to_owned(),
            };
            let (kind_label, remote, kind_word, target, state_label, tone) = match session
                .and_then(|id| self.workspace.session(id))
            {
                Some(session) => {
                    let kind = PaneKind::of(session.kind());
                    let (kind_label, remote, kind_word) = kind_badge_parts(kind, strings);
                    let target = match session.kind() {
                        SessionKind::Local { .. } => {
                            program_label(&session_target(&self.book, session))
                        }
                        SessionKind::Remote { .. }
                        | SessionKind::Rdp { .. }
                        | SessionKind::Vnc { .. }
                        | SessionKind::Serial { .. }
                        | SessionKind::Telnet { .. } => self.target_of(session),
                    };
                    (
                        kind_label,
                        remote,
                        kind_word,
                        target,
                        copy::session_state_label(session.state(), locale),
                        super::session_tone(session.state()),
                    )
                }
                None => {
                    // A tab whose panes have no session yet still says what it would
                    // start: a waiting desktop pane is a desktop tab, not a local one.
                    let kind = first_target(tab.root())
                        .map(|target| match target {
                            PaneTarget::Local { .. } => PaneKind::Local,
                            PaneTarget::Remote { .. } => PaneKind::Remote,
                            PaneTarget::Rdp { .. } | PaneTarget::Vnc { .. } => PaneKind::Desktop,
                            PaneTarget::Serial { .. } => PaneKind::Serial,
                            PaneTarget::Telnet { .. } => PaneKind::Telnet,
                        })
                        .unwrap_or(PaneKind::Local);
                    let (kind_label, remote, kind_word) = kind_badge_parts(kind, strings);
                    let target = first_target(tab.root())
                        .map(|target| match target {
                            PaneTarget::Local { shell, .. } => shell
                                .as_deref()
                                .map(program_label)
                                .unwrap_or_else(|| strings.session_kind_local.to_owned()),
                            PaneTarget::Remote { host }
                            | PaneTarget::Rdp { host }
                            | PaneTarget::Vnc { host }
                            | PaneTarget::Serial { host }
                            | PaneTarget::Telnet { host } => {
                                self.saved_target(*host).unwrap_or_else(|| host.to_string())
                            }
                        })
                        .unwrap_or_default();
                    (
                        kind_label,
                        remote,
                        kind_word,
                        target,
                        strings.pane_pending.to_owned(),
                        Tone::Warning,
                    )
                }
            };
            let accent = tab.accent();
            // The strip shows a split tab's pane count as a badge beside its name; the
            // list names the tab the same way, so the count is said here as well (R2).
            let panes = (tab.pane_count() > 1).then(|| {
                crate::app::copy::tabs_panes_ux::tabs_panes_ux_for(locale)
                    .tab_list_panes
                    .replace("{count}", &tab.pane_count().to_string())
            });
            let selector = format!("tabs.list.row.{index}");
            let current = active == Some(tab_id);
            // The row the keyboard is on, drawn the same way the palette draws its own
            // highlight, so the two overlays answer the same keys the same way (R7).
            let on_keyboard = filtered_pos == selected;
            let jump = crate::app::keymap::tab_jump_action(index + 1)
                .and_then(|spec| self.keymap.label(spec.id));
            // What this tab is carrying from the background, spelled out: the strip has
            // room for one word, the list says which news it was and what clears it
            // (R7). Choosing the row shows the tab, which clears the marks.
            let unread = self.workspace.unread(tab_id);
            let marks = attention_rows(unread, strings, metrics, index);
            let hover = theme::swatch(colors::SURFACE_HOVER);
            let rename = tab_id;
            let reveal_row = on_keyboard.then(|| {
                let reveal = self.tab_list_reveal.clone();
                let scroll = self.tab_list_scroll.clone();
                let shell = cx.entity_id();
                let margin = metrics.space(spacing::TIGHT);
                gpui::canvas(
                    move |bounds, _window, cx| {
                        if !reveal.replace(false) {
                            return;
                        }
                        let view = scroll.bounds();
                        if view.size.height <= px(0.0) {
                            return;
                        }
                        let mut offset = scroll.offset();
                        let below = bounds.bottom() + margin - view.bottom();
                        let above = view.top() - (bounds.top() - margin);
                        if below > px(0.0) {
                            offset.y -= below;
                            scroll.set_offset(offset);
                            cx.defer(move |cx| cx.notify(shell));
                        } else if above > px(0.0) {
                            offset.y = (offset.y + above).min(px(0.0));
                            scroll.set_offset(offset);
                            cx.defer(move |cx| cx.notify(shell));
                        }
                    },
                    |_bounds, (), _window, _cx| {},
                )
                .absolute()
                .inset_0()
            });
            let row = div()
                .id(SharedString::from(selector.clone()))
                .debug_selector({
                    let selector = selector.clone();
                    move || selector.clone()
                })
                .relative()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(metrics.space(spacing::TIGHT))
                .min_h(metrics.hit_target())
                .px(metrics.space(spacing::TIGHT + 2.0))
                .py(metrics.space(spacing::HALF))
                .rounded(metrics.radius_small())
                .border_1()
                .border_color(if current {
                    theme::swatch(colors::BORDER_STRONG)
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .when(on_keyboard, |row| {
                    row.bg(theme::swatch(colors::SURFACE_SELECTED))
                })
                .hover(move |style| style.bg(hover))
                .children(reveal_row)
                // The pointer and the arrow keys move the same highlight, so the row a
                // click would choose is the row Enter would open.
                .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                    if *hovered && this.tab_list_selected != filtered_pos {
                        this.tab_list_selected = filtered_pos;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.close_tab_list(window, cx);
                    this.select_tab(index, window, cx);
                }))
                .children(accent.map(|accent| {
                    super::tab_accent_mark(accent, metrics, format!("tabs.list.accent.{index}"))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(metrics.scale(TAB_LIST_NAME_MIN_WIDTH))
                        .truncate()
                        .text_size(metrics.label_size())
                        .when(current, |name| name.font_weight(FontWeight::MEDIUM))
                        .text_color(theme::swatch(colors::TEXT_PRIMARY))
                        .child(SharedString::from(name)),
                )
                .children(panes.map(|panes| {
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_MUTED))
                        .debug_selector(move || format!("tabs.list.panes.{index}"))
                        .child(panes)
                }))
                .children(accent.map(|accent| {
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_MUTED))
                        .debug_selector(move || format!("tabs.list.accent-name.{index}"))
                        .child(copy::tab_accent_label(accent, locale))
                }))
                // What the tab is, in the same words the palette uses: a desktop tab is
                // never drawn as a local one, which is what it said while the badge only
                // knew local from remote (R8).
                .child(
                    components::kind_badge(kind_label, remote, metrics)
                        .debug_selector(move || format!("tabs.list.kind.{kind_word}.{index}")),
                )
                .child(
                    div()
                        .flex_1()
                        .id(("tabs.list.target", index))
                        .debug_selector(move || format!("tabs.list.target.{index}"))
                        .tooltip(components::tooltip(target.clone()))
                        .min_w(metrics.scale(TAB_LIST_TARGET_MIN_WIDTH))
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_MUTED))
                        .child(SharedString::from(target)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(components::status_dot(tone, metrics))
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(tone.text())
                                .child(SharedString::from(state_label)),
                        ),
                )
                .when(current, |row| {
                    row.child(components::chip(
                        strings.palette_current,
                        Tone::Accent,
                        metrics,
                    ))
                })
                .children(marks)
                // The shortcut that reaches this tab from anywhere, read from the
                // bindings in force rather than written down here (R5, R17).
                .children(jump.map(|shortcut| {
                    div()
                        .debug_selector(move || format!("tabs.list.jump.{index}"))
                        .child(components::kbd(shortcut, metrics))
                }))
                .child(
                    components::icon_only_button(Icon::Pencil, metrics)
                        .id(SharedString::from(format!("tabs.list.rename.{index}")))
                        .debug_selector(move || format!("tabs.list.rename.{index}"))
                        .tooltip(components::tooltip(strings.tab_menu_rename))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.close_tab_list(window, cx);
                            this.open_tab_rename(rename, window, cx);
                        })),
                )
                // The board exists because a crowded strip cannot be clicked; closing
                // has to be one press here too (R8) for both live and pending tabs.
                .child(
                    components::icon_only_button(Icon::Close, metrics)
                        .id(SharedString::from(format!("tabs.list.close.{index}")))
                        .debug_selector(move || format!("tabs.list.close.{index}"))
                        .tooltip(components::tooltip(strings.tab_menu_close))
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            cx.stop_propagation();
                            this.close_tab_list(window, cx);
                            if let Some(id) = session {
                                this.request_close_tab_anchor(id, cx);
                            } else {
                                this.close_pending_tab(index, cx);
                            }
                        })),
                );
            rows = rows.child(row);
        }
        // The list takes the keyboard while it is open, so its arrows, Enter, F2, Delete
        // and Escape work without a pointer and no key reaches the terminal behind it.
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .track_focus(&self.tab_list_focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.tab_list_key(event, window, cx);
            }))
            .children(search_bar)
            .child(rows)
            .into_any_element();
        let hint = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE + 1.0))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        let footer = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .min_h(metrics.compact_control_height())
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(colors::BORDER))
            .bg(theme::swatch(colors::CHROME))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(colors::TEXT_MUTED))
            .child(hint("\u{2191}\u{2193}", strings.palette_key_move))
            .child(hint("\u{21b5}", strings.palette_key_run))
            .child(hint("F2", strings.tab_menu_rename))
            .child(hint("Del", strings.tab_menu_close))
            .child(hint("Esc", strings.palette_key_close));
        let dismiss: components::ModalDismiss = Box::new(cx.listener(
            |this, _event: &gpui::MouseDownEvent, window, cx| {
                this.close_tab_list(window, cx);
            },
        ));
        Some(self.modal_with(
            window,
            "tabs.list.dialog",
            680.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            super::shell::ModalBehaviour {
                scroll: Some(self.tab_list_scroll.clone()),
                dismiss: Some(dismiss),
                ..Default::default()
            },
        ))
    }

    /// The dialog that names one tab and chooses its colour.
    pub(super) fn tab_rename_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self.tab_rename.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let tab = dialog.tab;
        // The dialog names the tab it is about by what the tab shows and by what it
        // connects to, so two tabs with one name are still told apart here (R2).
        let shown = self
            .workspace
            .layout()
            .tab(tab)
            .map(|tab| tab.display_title().to_owned());
        let target = dialog
            .session
            .and_then(|id| self.workspace.session(id))
            .map(|session| match session.kind() {
                SessionKind::Local { .. } => program_label(&session_target(&self.book, session)),
                SessionKind::Remote { .. }
                | SessionKind::Rdp { .. }
                | SessionKind::Vnc { .. }
                | SessionKind::Serial { .. }
                | SessionKind::Telnet { .. } => self.target_of(session),
            });
        let subtitle = shown.map(|shown| match target {
            Some(target) => format!("{shown} · {target}"),
            None => shown,
        });
        let has_name = self.workspace.tab_custom_title(tab).is_some();
        let tab_for_auto = tab;
        // What the field holds now: a name past the limit says so before it is saved,
        // so the cut is visible while the user can still shorten it by hand.
        let limit = self.tab_rename_limit(cx);
        let (header, hint) = self.modal_header(
            Some(Icon::Pencil),
            strings.tab_rename_title.to_owned(),
            subtitle,
            "tab.rename.close",
            cx,
            |this, cx| this.close_tab_rename_pending(cx),
        );
        // The field is the first thing in the body, because at the smallest window with
        // 200% text the body is only a few lines tall: the control the dialog exists for
        // has to be the one that is on screen without scrolling. What explains the name
        // and what changes the tab's mark follow it, and are reached by the body's own
        // scroll (R4); the body always has one line to show and never collapses, which it
        // did while the hint above the field was taller than the whole body.
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            .child(
                div()
                    .debug_selector(|| "tab.rename.field".to_owned())
                    // Escape closes the dialog; without this the field would take it to
                    // empty itself, and the name just typed would be lost.
                    .capture_key_down(cx.listener(
                        |this, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.close_tab_rename(window, cx);
                            }
                        },
                    ))
                    .child(dialog.field.clone()),
            )
            // What the dialog says about the name sits right under the name, above the
            // colours, so it is next to the field it is about.
            .children(
                dialog
                    .problem
                    .as_ref()
                    .map(|problem| self.notice_line(problem.clone(), Tone::Danger)),
            )
            .children(limit.map(|limit| {
                let (selector, template) = match limit {
                    TabRenameLimit::Typing => ("tab.rename.limit", strings.tab_rename_limit),
                    TabRenameLimit::Saved => ("tab.rename.shortened", strings.tab_rename_shortened),
                };
                self.tab_rename_notice(selector, template)
            }))
            .child(self.tab_accent_choices(tab, AccentRow::Rename, None, cx))
            // The explanation of the whole dialog closes the body, where it scrolls
            // rather than pushing the field out of the part of the body that is on screen.
            .child(
                div()
                    .debug_selector(|| "tab.rename.hint".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_SECONDARY))
                    .child(strings.tab_rename_hint),
            )
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .justify_between()
            .child(
                components::compact_button(strings.tab_rename_auto, Variant::Ghost, metrics)
                    .id("tab.rename.auto")
                    .debug_selector(|| "tab.rename.auto".to_owned())
                    .when(!has_name, |button| button.opacity(0.5))
                    .when(has_name, |button| {
                        button.on_click(cx.listener(move |this, _event, _window, cx| {
                            this.restore_tab_title(tab_for_auto, cx);
                        }))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(self.text_button(
                        SharedString::from("tab.rename.cancel"),
                        copy::ux().fwd_cancel,
                        Variant::Ghost,
                        cx,
                        |this, cx| this.close_tab_rename_pending(cx),
                    ))
                    .child(
                        components::button(strings.tab_rename_save, Variant::Primary, metrics)
                            .id("tab.rename.save")
                            .debug_selector(|| "tab.rename.save".to_owned())
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.submit_tab_rename(cx);
                            })),
                    ),
            );
        Some(self.modal(
            window,
            "tab.rename.dialog",
            520.0,
            ModalContent {
                header,
                subtitle: hint,
                body,
                footer: Some(footer),
            },
        ))
    }

    /// The control beside the strip that opens the list of every tab.
    ///
    /// It is only there when some tab is out of sight: the strip runs on past its
    /// width, or the row is compact and shows the current tab alone. While every tab is
    /// on the strip it would only repeat the strip, and it would stand in the gap
    /// between the last tab and "+". It is drawn outside the strip's clipped row, so it
    /// stays reachable however many tabs are open, and it says how many there are; an
    /// open list keeps it until the list is closed (R2, R4).
    pub(super) fn tab_list_control(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let count = self.workspace.layout().tabs().len();
        if count == 0 || !self.tab_list_wanted() {
            return None;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        let open = self.tab_list_open;
        let tooltip = match self.keymap.label("tabs.overview") {
            Some(shortcut) => format!("{} ({}) ({shortcut})", strings.tab_list_title, count),
            None => format!("{} ({})", strings.tab_list_title, count),
        };
        Some(
            // Its own drawing, not the stacked sheets of the task centre beside the page
            // tools: the two controls open different things (R2).
            components::icon_only_button(Icon::TabList, metrics)
                .size(metrics.hit_target())
                .rounded(metrics.radius_medium())
                .when(open, |button| {
                    button.bg(theme::swatch(colors::SURFACE_SELECTED))
                })
                .id("tabs.list.open")
                .debug_selector(|| "tabs.list.open".to_owned())
                .tooltip(components::tooltip(SharedString::from(tooltip)))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.toggle_tab_list(window, cx);
                })),
        )
    }
}

impl ShelluneView {
    /// Whether the row draws the control that lists every tab (R2).
    ///
    /// Shown only when more than one tab exists (or while the list is open) so a
    /// single-tab top bar stays free of redundant controls.
    pub(super) fn tab_list_wanted(&self) -> bool {
        self.tab_list_open || self.workspace.layout().tabs().len() > 1
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Paste confirmation (R17)
    // -----------------------------------------------------------------------

    /// The confirmation a multi-line or high-risk paste needs, as a centred dialog.
    ///
    /// The pane owns the text, the target and the answer; this draws them and nothing
    /// else, so what the dialog names is exactly the session that would receive the
    /// bytes. The terminal stays visible behind the dimmed layer but takes no input: a
    /// click outside does not dismiss the dialog, Escape and Cancel write nothing, and
    /// confirming writes into the pane that asked for it and into no other (R17).
    pub(super) fn paste_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let (id, pane) = self.paste_prompt(cx)?;
        let metrics = self.metrics();
        let strings = self.strings();
        let (target, text, runs) = {
            let pane = pane.read(cx);
            (
                pane.pending_paste_target()?.to_owned(),
                pane.pending_paste_text()?.to_owned(),
                pane.pending_paste_runs(),
            )
        };
        // A paste offered while broadcasting is answered once for every member: the
        // dialog says how many panes the answer writes into - the live ones, since a
        // member that is not connected is skipped (R1).
        let receivers = self.broadcast_paste_receivers(id, &pane, cx);
        let ux = copy::ux();
        // What will be written is the editor's text when the user changed it.
        let editor = self
            .paste_editor
            .as_ref()
            .filter(|editor| editor.session == id)
            .map(|editor| editor.area.clone());
        let editing = editor
            .as_ref()
            .is_some_and(|area| area.read(cx).focus_handle().is_focused(window));
        let current = editor
            .as_ref()
            .map_or_else(|| text.clone(), |area| area.read(cx).text().to_owned());
        // A final break is what submits the text; it is counted as what it does, not as
        // an extra empty line.
        let trailing = current.ends_with('\n') || current.ends_with('\r');
        let body_text = current.trim_end_matches(['\n', '\r']);
        let lines = if body_text.is_empty() {
            0
        } else {
            paste_preview(body_text, 1).0
        };
        // Where the text goes is named by the tab's own name or the user's, never
        // by a title the program in that terminal chose for itself.
        let session = self.tab_trusted_title(id);
        let (header, _hint) = self.modal_header(
            Some(Icon::Terminal),
            strings.terminal_paste_title.to_owned(),
            None,
            "terminal.paste.close",
            cx,
            |this, cx| {
                this.cancel_paste_prompt(cx);
            },
        );
        // One line names where the text goes: the tab, then the target it is connected
        // to, unless they are the same words.
        let destination = if session == target {
            target
        } else {
            format!("{session} · {target}")
        };
        let destination = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .child(strings.terminal_paste_target),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_PRIMARY))
                    .debug_selector(|| "terminal.paste.target".to_owned())
                    .child(SharedString::from(destination)),
            );
        // The whole block, editable: a long paste is read and corrected here rather
        // than cut down to a preview that hides what would be written (R17).
        let preview = div()
            .id("terminal.paste.preview")
            .debug_selector(|| "terminal.paste.preview".to_owned())
            .w_full()
            .min_w_0()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .when_some(editor, |preview, area| preview.child(area))
            .when(
                self.paste_editor.as_ref().is_none_or(|e| e.session != id),
                |preview| {
                    preview
                        .max_h(
                            px(PASTE_PREVIEW_MAX_HEIGHT).min(window.viewport_size().height * 0.4),
                        )
                        .overflow_y_scroll()
                        .track_scroll(&self.paste_scroll)
                        .rounded(metrics.radius_medium())
                        .border_1()
                        .border_color(theme::swatch(colors::BORDER))
                        .bg(theme::swatch(colors::CANVAS))
                        .p(metrics.space(spacing::TIGHT))
                        .text_color(theme::swatch(colors::TEXT_PRIMARY))
                        .child(SharedString::from(text.clone()))
                },
            );
        let confirm_key = match crate::app::nav::Platform::current() {
            crate::app::nav::Platform::MacOs => "\u{2318}\u{21a9}",
            _ => "Ctrl+Enter",
        };
        let hint = if editing {
            copy::fill(ux.paste_editing_hint, &[("confirm", confirm_key)])
        } else {
            ux.paste_edit_hint.to_owned()
        };
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::LOOSE))
            // The dialog holds the keyboard while it is up; the window's keystroke
            // interceptor turns the keys into answers, so nothing behind it is typed
            // into and no bound shortcut runs through it (R17). The editor takes the
            // keyboard only when it is clicked.
            .track_focus(&self.paste_focus)
            .child(destination)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        components::chip(
                            format!("{lines} {}", strings.terminal_paste_lines),
                            Tone::Neutral,
                            metrics,
                        )
                        .debug_selector(|| "terminal.paste.lines".to_owned()),
                    )
                    .when_some(receivers, |row, label| {
                        row.child(
                            div()
                                .debug_selector(|| "terminal.paste.broadcast".to_owned())
                                .child(components::chip(label, Tone::Warning, metrics)),
                        )
                    })
                    // A saved command asked to run says so before it is confirmed: the
                    // dialog is otherwise the one a paste gets, and what follows differs.
                    .when(runs, |row| {
                        row.child(
                            components::chip(strings.terminal_paste_runs, Tone::Warning, metrics)
                                .debug_selector(|| "terminal.paste.runs".to_owned()),
                        )
                    })
                    // A paste that ends in a line break runs the moment it lands; that
                    // is usually a copied newline nobody meant, so it can go in one press.
                    .when(trailing && !runs, |row| {
                        row.child(
                            components::chip(ux.paste_trailing_break, Tone::Warning, metrics)
                                .debug_selector(|| "terminal.paste.trailing".to_owned()),
                        )
                        .child(div().flex_1())
                        .child(
                            components::compact_button(
                                ux.paste_trim_break,
                                Variant::Ghost,
                                metrics,
                            )
                            .id("terminal.paste.trim")
                            .debug_selector(|| "terminal.paste.trim".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.trim_paste_break(cx);
                                },
                            )),
                        )
                    }),
            )
            .child(preview)
            .child(
                div()
                    .debug_selector(|| "terminal.paste.safe".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_SECONDARY))
                    .child(SharedString::from(hint)),
            )
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .child(self.text_button(
                SharedString::from("terminal.paste.cancel"),
                strings.terminal_paste_cancel,
                Variant::Ghost,
                cx,
                |this, cx| {
                    this.cancel_paste_prompt(cx);
                },
            ))
            .child(
                components::button(
                    if runs {
                        strings.terminal_paste_run_confirm
                    } else {
                        strings.terminal_paste_confirm
                    },
                    Variant::Primary,
                    metrics,
                )
                .id("terminal.paste.confirm")
                .debug_selector(|| "terminal.paste.confirm".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.confirm_paste_prompt(cx);
                })),
            );
        Some(self.modal(
            window,
            "terminal.paste",
            620.0,
            ModalContent {
                header,
                subtitle: None,
                body,
                footer: Some(footer),
            },
        ))
    }

    /// Drops the final line breaks of the waiting paste, so it is typed and not run.
    fn trim_paste_break(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.paste_editor.as_ref() {
            editor.area.update(cx, |area, cx| {
                let trimmed = area.text().trim_end_matches(['\n', '\r']).to_owned();
                area.replace_all(&trimmed, cx);
            });
        }
        cx.notify();
    }
}

/// The stable part of an accent's selector, for the tests that click one colour.
fn accent_selector(accent: TabAccent) -> &'static str {
    match accent {
        TabAccent::Iris => "iris",
        TabAccent::Violet => "violet",
        TabAccent::Teal => "teal",
        TabAccent::Lime => "lime",
        TabAccent::Orchid => "orchid",
        TabAccent::Clay => "clay",
    }
}

// ===========================================================================
// Command history and keyword highlight dialogs (ADR-2, ADR-3)
// ===========================================================================

/// The controls of a dialog that Tab walks, in the order they were drawn.
///
/// A control keeps its focus handle for as long as the dialog is open, by its name; the
/// order is noted again on every draw, so what is not on screen is never stepped onto.
/// Whatever covers the rest of the dialog - a question, a menu - is drawn last and calls
/// [`Self::begin`] once more, which leaves only its own controls in the walk.
#[derive(Clone, Default)]
pub(super) struct DialogRing {
    handles: Rc<RefCell<HashMap<SharedString, FocusHandle>>>,
    order: Rc<RefCell<Vec<(SharedString, FocusHandle)>>>,
}

impl DialogRing {
    /// Starts noting the order of a new draw, or of the layer drawn over the rest.
    fn begin(&self) {
        self.order.borrow_mut().clear();
    }

    /// The handle of the control `name`, without adding it to the walk.
    fn handle(&self, name: impl Into<SharedString>, cx: &App) -> FocusHandle {
        self.handles
            .borrow_mut()
            .entry(name.into())
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// Adds a text field to the walk.
    fn field(&self, name: impl Into<SharedString>, handle: FocusHandle) {
        self.order.borrow_mut().push((name.into(), handle));
    }

    /// Adds `control` to the walk: it takes the keyboard, shows that it has it, and
    /// Enter or Space press it like the pointer.
    fn control(
        &self,
        name: impl Into<SharedString>,
        control: Stateful<Div>,
        cx: &App,
    ) -> Stateful<Div> {
        let name = name.into();
        let handle = self.handle(name.clone(), cx);
        self.order.borrow_mut().push((name, handle.clone()));
        control.track_focus(&handle).focus(super::files_focus_ring)
    }

    /// Moves the keyboard to the next control whose name starts with `prefix`, or the
    /// previous one with `back`, around the end, and returns its name.
    fn step(&self, prefix: &str, back: bool, window: &mut Window) -> Option<SharedString> {
        let order = self.order.borrow();
        let len = order.len();
        let at = order
            .iter()
            .position(|(_, handle)| handle.is_focused(window));
        let next = (1..=len)
            .map(|offset| match (at, back) {
                (Some(at), false) => (at + offset) % len,
                (Some(at), true) => (at + len - offset) % len,
                (None, false) => offset - 1,
                (None, true) => len - offset,
            })
            .find(|index| order[*index].0.starts_with(prefix))?;
        let (name, handle) = &order[next];
        window.focus(handle);
        Some(name.clone())
    }

    /// The name of the pressable control that has the keyboard.
    fn focused_control(&self, window: &Window) -> Option<SharedString> {
        self.handles
            .borrow()
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(name, _)| name.clone())
    }
}

/// Room for the ring a control without a border of its own shows with the keyboard, so
/// nothing moves when it gets it.
fn ring_room(control: Stateful<Div>) -> Stateful<Div> {
    control.border_1().border_color(theme::clear())
}

/// The tallest the list of a dialog grows, before zoom.
const DIALOG_LIST_MAX_HEIGHT: f32 = 340.0;
/// What the dialog keeps for everything but its list, before zoom.
const DIALOG_LIST_REST: f32 = 270.0;
/// The least height of the list of a dialog in a short window, before zoom.
const DIALOG_LIST_MIN_HEIGHT: f32 = 96.0;

fn dialog_list_height(window: &Window, metrics: Metrics) -> Pixels {
    (window.viewport_size().height - metrics.scale(DIALOG_LIST_REST))
        .min(metrics.scale(DIALOG_LIST_MAX_HEIGHT))
        .max(metrics.scale(DIALOG_LIST_MIN_HEIGHT))
}

/// One automated command in the history that has not finished yet (R2).
pub(super) struct HistoryRun {
    /// The terminal it was sent from. A reconnected session keeps its id while its new
    /// terminal counts its runs from the start again.
    pane: gpui::EntityId,
    run: u64,
    entry: shellune_storage::CommandHistoryEntry,
}

/// The open command history dialog (R2).
pub(super) struct CommandHistoryModal {
    pub(super) search: gpui::Entity<TextField>,
    current_host_only: bool,
    failed_only: bool,
    selected: usize,
    /// Whether "clear" waits for its confirmation.
    confirm_clear: bool,
    focus_pending: Option<FocusHandle>,
    scroll: gpui::ScrollHandle,
    ring: DialogRing,
}

/// Names one listed rule. The global rules and those of a session are separate lists, so
/// an identifier alone may stand for one rule in each.
type HighlightRuleKey = (
    shellune_core::HighlightScope,
    shellune_core::HighlightRuleId,
);

fn highlight_rule_key(rule: &shellune_core::CustomHighlightRule) -> HighlightRuleKey {
    (rule.scope, rule.id)
}

/// What the keyword highlight dialog shows (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HighlightView {
    List,
    Edit {
        /// The rule being changed; `None` for a new one.
        key: Option<HighlightRuleKey>,
        /// Opened from a selection in the terminal: saving goes back there.
        from_selection: bool,
    },
    Import,
}

/// A question of the keyword highlight dialog about something it would remove.
enum HighlightQuestion {
    Delete(HighlightRuleKey),
    /// Replace the rules there are with these.
    Import(Vec<shellune_core::CustomHighlightRule>),
}

/// The open keyword highlight dialog (R3).
pub(super) struct CustomHighlightsModal {
    /// The terminal whose session rules are listed with the ones for every terminal.
    session: Option<SessionId>,
    view: HighlightView,
    question: Option<HighlightQuestion>,
    menu_open: bool,
    menu_button: Rc<Cell<gpui::Bounds<Pixels>>>,
    name_field: gpui::Entity<TextField>,
    pattern_field: gpui::Entity<TextField>,
    is_regex: bool,
    case_sensitive: bool,
    session_only: bool,
    /// Whether new rules start as rules of this session only.
    new_session_only: bool,
    advanced_open: bool,
    color_slot: shellune_core::HighlightColorSlot,
    /// Whether saving was tried, which is when an empty pattern is worth a word.
    attempted: bool,
    import_field: gpui::Entity<crate::app::text_area::TextArea>,
    error: Option<String>,
    pub(super) focus: FocusHandle,
    focus_pending: Option<FocusHandle>,
    scroll: gpui::ScrollHandle,
    ring: DialogRing,
}

type OpsStrings = copy::terminal_ops_ux::TerminalOpsUxStrings;

fn highlight_color_label(
    slot: shellune_core::HighlightColorSlot,
    ops: &'static OpsStrings,
) -> &'static str {
    use shellune_core::HighlightColorSlot;
    match slot {
        HighlightColorSlot::Red => ops.highlights_color_red,
        HighlightColorSlot::Yellow => ops.highlights_color_yellow,
        HighlightColorSlot::Green => ops.highlights_color_green,
        HighlightColorSlot::Blue => ops.highlights_color_blue,
        HighlightColorSlot::Magenta => ops.highlights_color_magenta,
        HighlightColorSlot::Cyan => ops.highlights_color_cyan,
    }
}

/// Why a rule or a file of rules was refused, in the language of the interface.
fn highlight_rule_problem(
    problem: &shellune_core::HighlightRuleProblem,
    ops: &'static OpsStrings,
) -> String {
    use shellune_core::HighlightRuleProblem as Problem;
    let max = |text: &str, max: usize| copy::fill(text, &[("max", &max.to_string())]);
    match problem {
        Problem::EmptyName | Problem::InvalidName => ops.highlights_problem_name.to_owned(),
        Problem::NameTooLong { max: limit } => max(ops.highlights_problem_name_long, *limit),
        Problem::EmptyPattern => ops.highlights_problem_empty.to_owned(),
        Problem::InvalidPattern => ops.highlights_problem_control.to_owned(),
        Problem::PatternTooLong { max: limit } => max(ops.highlights_problem_long, *limit),
        Problem::TooManyRules { max: limit } => max(ops.highlights_problem_many, *limit),
        Problem::DuplicateId { .. } => ops.highlights_problem_duplicate.to_owned(),
        Problem::InvalidJson { .. } => ops.highlights_problem_json.to_owned(),
        Problem::UnsupportedVersion { .. } => ops.highlights_problem_version.to_owned(),
        Problem::ForbiddenField { field } => {
            copy::fill(ops.highlights_problem_field, &[("field", field)])
        }
    }
}

/// Why a rule does not compile, in the language of the interface. The regex library
/// explains itself in English only, so the common mistakes are named here.
fn highlight_compile_problem(
    problem: &shellune_terminal::CustomHighlightCompileError,
    ops: &'static OpsStrings,
) -> String {
    use shellune_terminal::CustomHighlightCompileError as Problem;
    match problem {
        Problem::Rule(problem) => highlight_rule_problem(problem, ops),
        Problem::PatternTooLarge { .. } => ops.highlights_problem_complex.to_owned(),
        Problem::InvalidRegex { reason, .. } => {
            let known = [
                ("unclosed character class", ops.highlights_regex_class),
                ("unclosed group", ops.highlights_regex_group),
                ("unopened group", ops.highlights_regex_group),
                ("repetition", ops.highlights_regex_repeat),
                ("escape", ops.highlights_regex_escape),
                ("look-around", ops.highlights_regex_unsupported),
                ("backreference", ops.highlights_regex_unsupported),
            ];
            known
                .iter()
                .find(|(part, _)| reason.contains(part))
                .map_or(ops.highlights_regex_invalid, |(_, text)| *text)
                .to_owned()
        }
    }
}

/// The parts of `text` the search phrase names. A word that is not in this text - it
/// matched the host, not the command - marks nothing here.
fn history_hits(text: &str, phrase: &str) -> Vec<std::ops::Range<usize>> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = phrase
        .split_whitespace()
        .filter(|word| lower.contains(&word.to_lowercase()))
        .collect();
    palette::highlights(text, &words.join(" "))
}

impl ShelluneView {
    /// Whether device-local cross-session command history recording and overlay are enabled.
    pub(super) fn command_history_enabled(&self) -> bool {
        self.command_history_enabled.unwrap_or(true)
    }

    /// Whether inline ghost command history suggestions in terminals are enabled.
    pub(super) fn inline_history_suggestions_enabled(&self) -> bool {
        self.inline_history_suggestions_enabled.unwrap_or(true)
    }

    /// Whether async local/SFTP path completion popups and ghost suffixes are enabled.
    pub(super) fn path_completion_enabled(&self) -> bool {
        self.path_completion_enabled.unwrap_or(true)
    }

    /// Turns cross-session command history recording and overlay on or off and persists locally.
    pub(crate) fn set_command_history_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.command_history_enabled() == on && self.command_history_enabled.is_some() {
            return;
        }
        self.command_history_enabled = Some(on);
        if !on {
            self.close_command_history_modal(cx);
        }
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| {
                pane.set_command_history_enabled(on, cx);
            });
        }
        self.persist_preferences();
        cx.notify();
    }

    /// Turns inline ghost command history suggestions on or off and persists locally.
    pub(super) fn set_inline_history_suggestions_enabled(
        &mut self,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        if self.inline_history_suggestions_enabled() == on
            && self.inline_history_suggestions_enabled.is_some()
        {
            return;
        }
        self.inline_history_suggestions_enabled = Some(on);
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| {
                pane.set_inline_history_suggestions_enabled(on, cx);
            });
        }
        self.persist_preferences();
        cx.notify();
    }

    /// Turns async local/SFTP path completion hints on or off and persists locally.
    pub(super) fn set_path_completion_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.path_completion_enabled() == on && self.path_completion_enabled.is_some() {
            return;
        }
        self.path_completion_enabled = Some(on);
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| {
                pane.set_path_completion_enabled(on, cx);
            });
        }
        self.persist_preferences();
        cx.notify();
    }

    /// Effective `(min_len, max_len)` character bounds for inline history suggestions (R5).
    pub(super) fn effective_history_suggest_bounds(&self) -> (usize, usize) {
        let min_len = self
            .history_suggest_min_len
            .unwrap_or(shellune_storage::DEFAULT_HISTORY_SUGGEST_MIN_LEN)
            .clamp(
                shellune_storage::MIN_HISTORY_SUGGEST_MIN_LEN,
                shellune_storage::MAX_HISTORY_SUGGEST_MIN_LEN,
            ) as usize;
        let max_len = self
            .history_suggest_max_len
            .unwrap_or(shellune_storage::DEFAULT_HISTORY_SUGGEST_MAX_LEN)
            .clamp(
                shellune_storage::MIN_HISTORY_SUGGEST_MAX_LEN,
                shellune_storage::MAX_HISTORY_SUGGEST_MAX_LEN,
            ) as usize;
        (min_len.min(max_len), max_len)
    }

    /// Parses, validates, persists, and broadcasts the inline history suggestion
    /// length bounds edited on the Terminal settings page (R5).
    pub(super) fn commit_history_bounds_fields(&mut self, cx: &mut Context<Self>) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let min_raw = self
            .history_bounds_min_field
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let max_raw = self
            .history_bounds_max_field
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let (Ok(min_val), Ok(max_val)) = (min_raw.parse::<u16>(), max_raw.parse::<u16>()) else {
            self.history_bounds_error = Some(ops.settings_history_bounds_invalid.to_owned());
            cx.notify();
            return;
        };
        if !(shellune_storage::MIN_HISTORY_SUGGEST_MIN_LEN
            ..=shellune_storage::MAX_HISTORY_SUGGEST_MIN_LEN)
            .contains(&min_val)
            || !(shellune_storage::MIN_HISTORY_SUGGEST_MAX_LEN
                ..=shellune_storage::MAX_HISTORY_SUGGEST_MAX_LEN)
                .contains(&max_val)
            || min_val > max_val
        {
            self.history_bounds_error = Some(ops.settings_history_bounds_invalid.to_owned());
            cx.notify();
            return;
        }
        self.history_bounds_error = None;
        self.history_suggest_min_len = Some(min_val);
        self.history_suggest_max_len = Some(max_val);
        for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
            pane.update(cx, |pane, cx| {
                pane.set_history_completion_bounds(min_val as usize, max_val as usize, cx);
            });
        }
        self.persist_preferences();
        self.toast(Tone::Positive, ops.settings_history_bounds_saved, None, cx);
        cx.notify();
    }

    /// Resolves `(host_id, host_label)` for a session, used when recording or filtering
    /// device-local cross-session command history (R5).
    fn history_identity_for_session(
        &self,
        id: SessionId,
    ) -> (Option<shellune_core::HostId>, String) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        match self.workspace.session(id).map(|s| s.kind()) {
            Some(SessionKind::Remote { host }) => {
                let label = self
                    .book
                    .host(*host)
                    .map(|h| h.name().to_owned())
                    .or_else(|| {
                        self.unsaved
                            .iter()
                            .find(|(sid, _)| *sid == id)
                            .map(|(_, h)| h.target())
                    })
                    .unwrap_or_else(|| host.to_string());
                let saved_id = self.book.host(*host).map(|_| *host);
                (saved_id, label)
            }
            Some(SessionKind::Local { .. }) => (None, ops.history_local_shell.to_owned()),
            _ => {
                let label = self
                    .workspace
                    .session(id)
                    .map(|s| s.title().to_owned())
                    .unwrap_or_else(|| ops.history_local_shell.to_owned());
                (None, label)
            }
        }
    }

    /// Records one completed command from a terminal pane into local `command-history.json` (R5).
    ///
    /// `run` names an automated command that has only been submitted, by its terminal
    /// and its number there:
    /// [`Self::finish_pane_command_history`] fills in how it ended.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_pane_command_history(
        &mut self,
        session_id: SessionId,
        command: String,
        automated: bool,
        cwd: Option<String>,
        exit_code: Option<i32>,
        run: Option<(gpui::EntityId, u64)>,
        cx: &mut Context<Self>,
    ) {
        if !self.command_history_enabled() {
            return;
        }
        let (host_id, host_label) = self.history_identity_for_session(session_id);
        let source = if !automated {
            shellune_storage::CommandHistorySource::Manual
        } else if self.ai_panel.is_streaming() {
            shellune_storage::CommandHistorySource::Ai
        } else {
            shellune_storage::CommandHistorySource::Mcp
        };
        let now = crate::app::remote::now_unix();
        let entry = shellune_storage::CommandHistoryEntry::new(
            command,
            host_id,
            Some(host_label),
            source,
            now,
        )
        .with_cwd(cwd)
        .with_exit_code(exit_code);
        self.refresh_command_history();
        if self.command_history.record(entry.clone()) {
            // The entry now stands for this run; an earlier one of the same command can
            // no longer say how it ended.
            self.command_history_runs
                .retain(|waiting| !waiting.entry.same_key(&entry));
            if let Some((pane, run)) = run {
                const MAX_WAITING_RUNS: usize = 256;
                if self.command_history_runs.len() >= MAX_WAITING_RUNS {
                    self.command_history_runs.remove(0);
                }
                self.command_history_runs
                    .push(HistoryRun { pane, run, entry });
            }
            self.save_command_history_soon(cx);
            if self.command_history_modal.is_some() {
                cx.notify();
            }
        }
    }

    /// Fills in the exit code of an automated command recorded earlier (R2). Nothing is
    /// counted again, and an entry deleted meanwhile stays deleted.
    pub(super) fn finish_pane_command_history(
        &mut self,
        pane: gpui::EntityId,
        run: u64,
        exit_code: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self
            .command_history_runs
            .iter()
            .position(|waiting| waiting.pane == pane && waiting.run == run)
        else {
            return;
        };
        let entry = self.command_history_runs.remove(at).entry;
        if !self.command_history_enabled() {
            return;
        }
        self.refresh_command_history();
        if self.command_history.set_exit_code(&entry, exit_code) {
            self.save_command_history_soon(cx);
            if self.command_history_modal.is_some() {
                cx.notify();
            }
        }
    }

    /// Forgets the unfinished automated commands of a terminal whose connection is over:
    /// how they ended stays unknown (R2).
    pub(super) fn forget_pane_command_runs(&mut self, pane: gpui::EntityId) {
        self.command_history_runs
            .retain(|waiting| waiting.pane != pane);
    }

    /// Takes in what another window of the app wrote since, so a change made here
    /// neither loses its commands nor brings back what it deleted.
    ///
    /// A file that can no longer be read is left alone from here on, as at the start.
    /// One that nobody replaced since is not read again.
    fn refresh_command_history(&mut self) {
        if self.command_history_read_problem.is_some()
            || self.command_history_unsaved
            || self.command_history_save_pending
        {
            return;
        }
        match self.command_history_store.load_if_changed() {
            Ok(Some(book)) => self.command_history = book,
            Ok(None) => {}
            Err(error) => self.command_history_read_problem = Some(error.to_string()),
        }
    }

    /// Writes the history once the events being handled now are done, so commands that
    /// ended together are written together.
    fn save_command_history_soon(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.command_history_save_pending, true) {
            return;
        }
        let view = cx.entity();
        cx.defer(move |cx| {
            view.update(cx, |view, _cx| {
                if view.command_history_save_pending {
                    view.save_command_history_if_safe();
                }
            });
        });
    }

    /// Persists `command_history` to `command-history.json` only when no read problem
    /// is active, so a corrupt or newer-version file on disk is never overwritten (R9).
    /// Returns whether the change is safe: written, or known to stay in memory only.
    pub(super) fn save_command_history_if_safe(&mut self) -> bool {
        self.command_history_save_pending = false;
        if self.command_history_read_problem.is_some() {
            return true;
        }
        let saved = self.command_history_store.save_seen(&self.command_history);
        self.command_history_unsaved = saved.is_err();
        saved.is_ok()
    }

    /// Retries reading `command-history.json` after a load failure. When the file
    /// becomes readable again, replaces the in-memory stand-in and lifts write
    /// protection so subsequent commands persist normally (R9).
    pub(super) fn retry_command_history_read(&mut self, cx: &mut Context<Self>) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        match self.command_history_store.load_if_changed() {
            Ok(book) => {
                if let Some(book) = book {
                    self.command_history = book;
                }
                self.command_history_read_problem = None;
                self.command_history_unsaved = false;
                if let Some(modal) = self.command_history_modal.as_mut() {
                    modal.selected = 0;
                }
                self.toast(Tone::Positive, ops.history_retry_ok, None, cx);
            }
            Err(error) => {
                self.command_history_read_problem = Some(error.to_string());
                self.toast(Tone::Warning, ops.history_retry_failed, None, cx);
            }
        }
        cx.notify();
    }

    /// Opens the command history dialog (R2).
    /// Ensures command history search/filter state is initialized for either the
    /// non-blocking bottom drawer or the standalone modal (R3, R4).
    pub(super) fn ensure_command_history_state(&mut self, cx: &mut Context<Self>) {
        if self.command_history_modal.is_some() {
            return;
        }
        self.refresh_command_history();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let search = cx.new(|cx| {
            let mut field = TextField::new(ops.history_search_placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field.set_bubbles_vertical_arrows(true);
            field
        });
        let mut phrase = String::new();
        cx.observe(&search, move |view, field, cx| {
            let text = field.read(cx).text();
            if phrase != text {
                phrase = text.to_owned();
                if let Some(modal) = view.command_history_modal.as_mut() {
                    modal.selected = 0;
                    modal.scroll.scroll_to_item(0);
                }
            }
            cx.notify();
        })
        .detach();
        let focus = search.read(cx).focus_handle().clone();
        self.command_history_modal = Some(CommandHistoryModal {
            search,
            current_host_only: false,
            failed_only: false,
            selected: 0,
            confirm_clear: false,
            focus_pending: Some(focus),
            scroll: gpui::ScrollHandle::new(),
            ring: DialogRing::default(),
        });
    }

    pub(super) fn open_command_history_modal(&mut self, cx: &mut Context<Self>) {
        if !self.command_history_enabled() {
            return;
        }
        self.palette = None;
        self.tab_list_open = false;
        self.open_bottom_drawer_tab(crate::app::workbench::BottomDrawerTab::History, cx);
    }

    /// Attaches a command history entry (or command block) to the AI assistant without
    /// auto-sending (R4: Command History -> Ask AI).
    pub(super) fn history_ask_ai(
        &mut self,
        command: &str,
        exit_code: Option<i32>,
        cwd: Option<String>,
        host_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled || command.trim().is_empty() {
            return;
        }
        let mut output_lines = Vec::new();
        if let Some(host) = host_label.filter(|h| !h.trim().is_empty()) {
            output_lines.push(format!("Host: {host}"));
        }
        if let Some(code) = exit_code {
            output_lines.push(format!("Exit code: {code}"));
        }
        let block = shellune_ai::CommandBlockContext {
            command: command.to_owned(),
            output: output_lines.join("\n"),
            exit_code,
            cwd,
            unredacted: false,
        };
        if !self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.command_history_modal = None;
        }
        self.ai_attach_command_block(block, cx);
        self.open_ai_panel(cx);
    }

    /// Opens the Snippet editor prefilled with a command from Command History (R4).
    pub(super) fn history_save_as_snippet(&mut self, command: &str, cx: &mut Context<Self>) {
        if !self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.command_history_modal = None;
        }
        self.open_snippet_editor_prefilled(command, cx);
    }

    /// Opens the Runbook Notes editor prefilled with a command from Command History (R4).
    pub(super) fn history_save_to_note(
        &mut self,
        command: &str,
        host_label: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.notes_enabled {
            return;
        }
        if !self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.command_history_modal = None;
        }
        let trimmed = command.trim();
        let title: String = trimmed
            .lines()
            .next()
            .unwrap_or("Command")
            .chars()
            .take(48)
            .collect();
        let mut body = String::new();
        if let Some(host) = host_label.filter(|h| !h.trim().is_empty()) {
            body.push_str(&format!("Host: `{host}`\n\n"));
        }
        body.push_str(&format!("```sh\n{trimmed}\n```\n"));
        self.open_new_note_prefilled(title.trim(), &body, cx);
    }

    /// Closes the command history dialog and returns focus to the active terminal (R5).
    pub(super) fn close_command_history_modal(&mut self, cx: &mut Context<Self>) {
        if self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.close_bottom_drawer(cx);
            return;
        }
        if self.command_history_modal.take().is_some() {
            if self.shows_terminal(self.workspace.destination()) {
                self.pane_focus_pending = self.active;
            }
            cx.notify();
        }
    }

    /// Handles Escape while Command History is open inside the non-blocking bottom drawer.
    pub(super) fn escape_history_drawer(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            return false;
        }
        if self
            .command_history_modal
            .as_ref()
            .is_some_and(|modal| modal.confirm_clear)
        {
            self.ask_clear_command_history(false, cx);
            return true;
        }
        let history_focused = self.bottom_drawer_focus.contains_focused(window, cx)
            || self
                .command_history_modal
                .as_ref()
                .is_some_and(|modal| modal.search.read(cx).focus_handle().is_focused(window));
        if history_focused {
            self.close_bottom_drawer(cx);
            return true;
        }
        false
    }

    /// Escape in the command history dialog: the question first, then the dialog.
    pub(super) fn step_back_command_history(&mut self, cx: &mut Context<Self>) {
        if self
            .command_history_modal
            .as_ref()
            .is_some_and(|modal| modal.confirm_clear)
        {
            self.ask_clear_command_history(false, cx);
        } else if self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.close_bottom_drawer(cx);
        } else {
            self.close_command_history_modal(cx);
        }
    }

    /// Asks whether to clear the history, or drops the question.
    fn ask_clear_command_history(&mut self, ask: bool, cx: &mut Context<Self>) {
        if let Some(modal) = self.command_history_modal.as_mut() {
            modal.confirm_clear = ask;
            modal.focus_pending = Some(if ask {
                modal.ring.handle("history.clear.cancel", cx)
            } else {
                modal.search.read(cx).focus_handle().clone()
            });
        }
        cx.notify();
    }

    fn clear_command_history(&mut self, cx: &mut Context<Self>) {
        self.refresh_command_history();
        self.command_history.clear();
        self.command_history_runs.clear();
        let saved = self.save_command_history_if_safe();
        self.ask_clear_command_history(false, cx);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        if saved {
            self.toast(Tone::Neutral, ops.history_cleared, None, cx);
        } else {
            self.toast(Tone::Warning, ops.history_save_failed, None, cx);
        }
    }

    /// Removes one entry of the history, on disk too (R2).
    fn delete_command_history_entry(
        &mut self,
        entry: &shellune_storage::CommandHistoryEntry,
        cx: &mut Context<Self>,
    ) {
        self.refresh_command_history();
        if self.command_history.remove(entry).is_some() && !self.save_command_history_if_safe() {
            let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
            self.toast(Tone::Warning, ops.history_save_failed, None, cx);
        }
        let len = self.command_history_matches(cx).len();
        if let Some(modal) = self.command_history_modal.as_mut() {
            modal.selected = modal.selected.min(len.saturating_sub(1));
        }
        cx.notify();
    }

    /// Whether `label` is how a local terminal is recorded, in either language.
    fn is_local_history_label(label: &str) -> bool {
        [copy::Locale::English, copy::Locale::Chinese]
            .into_iter()
            .any(|locale| {
                copy::terminal_ops_ux::terminal_ops_ux_for(locale).history_local_shell == label
            })
    }

    fn command_history_matches(&self, cx: &App) -> Vec<shellune_storage::CommandHistoryEntry> {
        let Some(modal) = self.command_history_modal.as_ref() else {
            return Vec::new();
        };
        let phrase = modal.search.read(cx).text();
        let host = self
            .active
            .filter(|_| modal.current_host_only)
            .map(|id| self.history_identity_for_session(id));
        // Local terminals and servers that were never saved all lack a host id; their
        // label tells them apart.
        let same_place = |entry: &shellune_storage::CommandHistoryEntry| match &host {
            Some((None, label)) => match entry.host_label.as_deref() {
                Some(saved) if Self::is_local_history_label(label) => {
                    Self::is_local_history_label(saved)
                }
                Some(saved) => saved == label,
                None => Self::is_local_history_label(label),
            },
            _ => true,
        };
        self.command_history
            .query(phrase, host.as_ref().map(|(id, _)| *id), modal.failed_only)
            .into_iter()
            .filter(|entry| same_place(entry))
            .take(100)
            .cloned()
            .collect()
    }

    /// The live terminal on screen a history entry can be put into.
    fn history_target(&self, cx: &App) -> Option<gpui::Entity<crate::app::terminal::TerminalPane>> {
        self.shows_terminal(self.workspace.destination())
            .then(|| self.active_pane().cloned())
            .flatten()
            .filter(|pane| pane.read(cx).is_live())
    }

    /// Inserts (or explicitly executes) one selected history command into the active terminal (R5).
    ///
    /// Default Enter passes `execute = false`, filling the input line without executing.
    /// Without a live terminal nothing happens: the dialog says why and keeps the search.
    fn apply_command_history_entry(
        &mut self,
        command: &str,
        execute: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.history_target(cx) else {
            cx.notify();
            return;
        };
        if self.bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::History) {
            self.bottom_drawer.close();
            self.persist_preferences();
        }
        self.command_history_modal = None;
        self.pane_focus_pending = self.active;
        let _ = pane.update(cx, |pane, cx| pane.stage_snippet(command, execute, cx));
        cx.notify();
    }

    fn command_history_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.command_history_modal.as_ref() else {
            return;
        };
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let in_control = modal.ring.focused_control(window).is_some();
        match key {
            "escape" => {
                self.step_back_command_history(cx);
                cx.stop_propagation();
            }
            "tab" if !mods.control && !mods.alt && !mods.platform => {
                modal.ring.step("", mods.shift, window);
                cx.stop_propagation();
                cx.notify();
            }
            "up" | "down" if !mods.modified() && !modal.confirm_clear => {
                let len = self.command_history_matches(cx).len();
                if let Some(modal) = self.command_history_modal.as_mut()
                    && len > 0
                {
                    let selected = modal.selected.min(len - 1);
                    modal.selected =
                        palette::step(selected, if key == "down" { 1 } else { -1 }, len);
                    modal.scroll.scroll_to_item(modal.selected);
                }
                cx.stop_propagation();
                cx.notify();
            }
            // The focused control is pressed as the key comes up.
            "enter" | "space" if in_control => cx.stop_propagation(),
            "enter" => {
                let matches = self.command_history_matches(cx);
                let selected = modal.selected.min(matches.len().saturating_sub(1));
                if let Some(entry) = matches.get(selected) {
                    // Enter fills without executing; Shift+Enter / Cmd/Ctrl+Enter executes explicitly.
                    let execute = mods.shift || mods.platform || mods.control;
                    self.apply_command_history_entry(&entry.command, execute, cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    /// One command of the history: its result, its text, where and when on one line; the
    /// chosen one adds a line with the rest.
    #[allow(clippy::too_many_arguments)]
    fn command_history_row(
        &self,
        index: usize,
        entry: shellune_storage::CommandHistoryEntry,
        selected: bool,
        can_use: bool,
        phrase: &str,
        ring: &DialogRing,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let mut mark = div()
            .id(SharedString::from(format!("history.mark.{index}")))
            .flex()
            .flex_none()
            .size(metrics.small_icon_size());
        if let Some(code) = entry.exit_code {
            let (icon, tone, name, words) = if code == 0 {
                (Icon::Check, Tone::Positive, "ok", ops.history_ok.to_owned())
            } else {
                let words = copy::fill(ops.history_failed, &[("code", &code.to_string())]);
                (Icon::Close, Tone::Danger, "failed", words)
            };
            mark = mark
                .debug_selector(move || format!("history.mark.{name}.{index}"))
                .tooltip(components::tooltip(words))
                .child(icons::icon(icon, metrics.small_icon_size(), tone.text()));
        }
        let host = entry
            .host_label
            .clone()
            .filter(|label| !Self::is_local_history_label(label))
            .unwrap_or_else(|| ops.history_local_shell.to_owned());
        const PREVIEW_CHARS: usize = 160;
        let preview = body_preview(&entry.command, PREVIEW_CHARS);
        let hits = history_hits(&preview, phrase);
        let host_hits = history_hits(&host, phrase);
        let muted = theme::swatch(colors::TEXT_MUTED);
        const HOST_MAX_WIDTH: f32 = 130.0;
        let command = entry.command.clone();
        let run_command = entry.command.clone();
        let ai_command = entry.command.clone();
        let ai_exit = entry.exit_code;
        let ai_cwd = entry.cwd.clone();
        let ai_host = entry.host_label.clone();
        let snippet_command = entry.command.clone();
        let note_command = entry.command.clone();
        let note_host = entry.host_label.clone();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let key = entry.clone();

        // Both actions keep their room on every row, so nothing moves as they appear on
        // the chosen row and under the pointer.
        let shown_on_hover = |button: Stateful<Div>| {
            button.when(!selected, |button| {
                button
                    .opacity(0.0)
                    .group_hover(components::ROW_GROUP, |style| style.opacity(1.0))
            })
        };
        let run = components::icon_only_button_with_state(
            Icon::Play,
            if can_use {
                components::ControlState::Resting
            } else {
                components::ControlState::Disabled
            },
            metrics,
        )
        .id(SharedString::from(format!("history.run.{index}")))
        .debug_selector(move || format!("history.run.{index}"))
        .tooltip(components::tooltip(ops.history_run))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            cx.stop_propagation();
            this.apply_command_history_entry(&run_command, true, cx);
        }));
        let delete = components::icon_only_button(Icon::Trash, metrics)
            .id(SharedString::from(format!("history.delete.{index}")))
            .debug_selector(move || format!("history.delete.{index}"))
            .tooltip(components::tooltip(ops.history_delete))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    this.delete_command_history_entry(&key, cx);
                    this.history_pointer_done(event, cx);
                }),
            );
        // The keyboard reaches the actions of the chosen row. Their names there do not
        // change with the row, so it stays on the action as the choice moves.
        let (run, delete) = if selected {
            (
                if can_use {
                    ring.control("history.run", ring_room(run), cx)
                } else {
                    ring_room(run)
                },
                ring.control("history.delete", ring_room(delete), cx),
            )
        } else {
            (ring_room(run), ring_room(delete))
        };
        let line = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(mark)
            .child(
                div()
                    .debug_selector(move || format!("history.command.{index}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_PRIMARY))
                    .child(components::highlighted_text(preview, hits)),
            )
            .child(
                div()
                    .debug_selector(move || format!("history.host.{index}"))
                    .flex_shrink()
                    .min_w_0()
                    .max_w(metrics.scale(HOST_MAX_WIDTH))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(muted)
                    .child(components::highlighted_text(host, host_hits)),
            )
            .child(
                div()
                    .debug_selector(move || format!("history.time.{index}"))
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(muted)
                    .child(SharedString::from(copy::relative_time(
                        entry.executed_unix,
                        crate::app::remote::now_unix(),
                        locale,
                    ))),
            )
            .child(
                div()
                    .debug_selector(move || format!("history.actions.{index}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .when(self.ai_enabled, |row| {
                        row.child(shown_on_hover(
                            components::icon_only_button(Icon::Sparkle, metrics)
                                .id(SharedString::from(format!("history.ask_ai.{index}")))
                                .debug_selector(move || format!("history.ask_ai.{index}"))
                                .tooltip(components::tooltip(wb.history_ask_ai))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.history_ask_ai(
                                        &ai_command,
                                        ai_exit,
                                        ai_cwd.clone(),
                                        ai_host.clone(),
                                        cx,
                                    );
                                })),
                        ))
                    })
                    .child(shown_on_hover(
                        components::icon_only_button(Icon::Star, metrics)
                            .id(SharedString::from(format!("history.save_snippet.{index}")))
                            .debug_selector(move || format!("history.save_snippet.{index}"))
                            .tooltip(components::tooltip(wb.history_save_snippet))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.history_save_as_snippet(&snippet_command, cx);
                            })),
                    ))
                    .when(self.notes_enabled, |row| {
                        row.child(shown_on_hover(
                            components::icon_only_button(Icon::File, metrics)
                                .id(SharedString::from(format!("history.save_note.{index}")))
                                .debug_selector(move || format!("history.save_note.{index}"))
                                .tooltip(components::tooltip(wb.history_save_note))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    this.history_save_to_note(
                                        &note_command,
                                        note_host.as_deref(),
                                        cx,
                                    );
                                })),
                        ))
                    })
                    .child(shown_on_hover(run))
                    .child(shown_on_hover(delete)),
            );
        let details = selected.then(|| {
            let source = match entry.source {
                shellune_storage::CommandHistorySource::Manual => ops.history_source_manual,
                shellune_storage::CommandHistorySource::Ai => ops.history_source_ai,
                shellune_storage::CommandHistorySource::Mcp => ops.history_source_mcp,
            };
            let mut parts = Vec::new();
            parts.extend(entry.cwd.clone());
            parts.push(copy::fill(
                ops.history_count,
                &[("count", &entry.count.to_string())],
            ));
            parts.push(source.to_owned());
            if entry.failed() {
                let code = entry.exit_code.unwrap_or_default().to_string();
                parts.push(copy::fill(ops.history_failed, &[("code", &code)]));
            }
            div()
                .debug_selector(|| "history.details".to_owned())
                .w_full()
                .min_w_0()
                .truncate()
                .pl(metrics.small_icon_size() + metrics.space(spacing::TIGHT))
                .pb(metrics.space(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(colors::TEXT_SECONDARY))
                .child(components::line_text(parts.join(" · ")))
        });
        components::compact_row_frame(
            if selected {
                components::ControlState::Selected
            } else {
                components::ControlState::Resting
            },
            false,
            metrics,
        )
        .flex_col()
        .items_start()
        .gap(px(0.0))
        .id(SharedString::from(format!("history.row.{index}")))
        .debug_selector(move || format!("history.row.{index}"))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.apply_command_history_entry(&command, false, cx);
        }))
        .child(line)
        .children(details)
    }

    /// A control pressed with the pointer hands the keyboard back to the search, where
    /// Enter and the arrows work the list.
    fn history_pointer_done(&mut self, event: &gpui::ClickEvent, cx: &mut Context<Self>) {
        if event.mouse_position().is_some()
            && let Some(modal) = self.command_history_modal.as_mut()
        {
            modal.focus_pending = Some(modal.search.read(cx).focus_handle().clone());
        }
        cx.notify();
    }

    /// Renders the non-blocking command history view inside the collapsible bottom drawer (R3, R4).
    pub(super) fn command_history_drawer_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(modal) = self.command_history_modal.as_mut() else {
            return div();
        };
        if let Some(handle) = modal.focus_pending.take() {
            window.focus(&handle);
        }
        let search_field = modal.search.clone();
        let phrase = search_field.read(cx).text().to_owned();
        let (current_host_only, failed_only) = (modal.current_host_only, modal.failed_only);
        let (selected, confirm_clear) = (modal.selected, modal.confirm_clear);
        let (scroll, ring) = (modal.scroll.clone(), modal.ring.clone());
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let matches = self.command_history_matches(cx);
        let selected = selected.min(matches.len().saturating_sub(1));
        let can_use = self.history_target(cx).is_some();

        ring.begin();
        ring.field(
            "history.search",
            search_field.read(cx).focus_handle().clone(),
        );
        let has_host = self.active.is_some();
        const HISTORY_DRAWER_SEARCH_MIN: f32 = 180.0;
        let mut controls = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(HISTORY_DRAWER_SEARCH_MIN))
                    .debug_selector(|| "history.search".to_owned())
                    .child(search_field),
            )
            .when(has_host, |row| {
                row.child(
                    ring.control(
                        "history.current_host",
                        ring_room(components::checkbox(
                            "history.current_host",
                            ops.history_current_host,
                            current_host_only,
                            metrics,
                        )),
                        cx,
                    )
                    .on_click(cx.listener(|this, event, _window, cx| {
                        if let Some(modal) = this.command_history_modal.as_mut() {
                            modal.current_host_only = !modal.current_host_only;
                            modal.selected = 0;
                        }
                        this.history_pointer_done(event, cx);
                    })),
                )
            })
            .child(
                ring.control(
                    "history.failed_only",
                    ring_room(components::checkbox(
                        "history.failed_only",
                        ops.history_failed_only,
                        failed_only,
                        metrics,
                    )),
                    cx,
                )
                .on_click(cx.listener(|this, event, _window, cx| {
                    if let Some(modal) = this.command_history_modal.as_mut() {
                        modal.failed_only = !modal.failed_only;
                        modal.selected = 0;
                    }
                    this.history_pointer_done(event, cx);
                })),
            );

        let mut list = div()
            .id("history.list")
            .debug_selector(|| "history.list".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .track_scroll(&scroll)
            .overflow_y_scroll();
        if matches.is_empty() {
            list = list.child(
                div()
                    .p(metrics.space(spacing::BASE))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .debug_selector(|| "history.empty".to_owned())
                    .child(if self.command_history.is_empty() {
                        ops.history_empty
                    } else {
                        ops.history_no_match
                    }),
            );
        }
        for (index, entry) in matches.into_iter().enumerate() {
            list = list.child(self.command_history_row(
                index,
                entry,
                index == selected,
                can_use,
                &phrase,
                &ring,
                cx,
            ));
        }

        let read_problem_banner = self.command_history_read_problem.as_deref().map(|reason| {
            let text = copy::fill(ops.history_read_problem, &[("reason", reason.trim())]);
            components::banner(Tone::Warning, metrics)
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "history.read_problem".to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_PRIMARY))
                        .child(SharedString::from(text)),
                )
                .child(
                    ring.control(
                        "history.read_problem.retry",
                        components::compact_button(
                            ops.history_retry_read,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("history.read_problem.retry"),
                        cx,
                    )
                    .debug_selector(|| "history.read_problem.retry".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.retry_command_history_read(cx);
                    })),
                )
        });

        controls = controls
            .when(!self.command_history.is_empty() && !confirm_clear, |row| {
                row.child(
                    ring.control(
                        "history.clear",
                        components::compact_button(ops.history_clear_ask, Variant::Ghost, metrics)
                            .id("history.clear"),
                        cx,
                    )
                    .debug_selector(|| "history.clear".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ask_clear_command_history(true, cx);
                    })),
                )
            })
            .child(
                ring.control(
                    "history.close",
                    components::compact_button(
                        copy::ux_for(self.workspace.locale()).tool_close,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("history.close"),
                    cx,
                )
                .debug_selector(|| "history.close".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.close_bottom_drawer(cx);
                })),
            );

        let confirm_bar = confirm_clear.then(|| {
            ring.begin();
            self.dialog_question(
                "history.clear.confirm_bar",
                ops.history_clear_prompt.to_owned(),
                ("history.clear.confirm", ops.history_clear),
                "history.clear.cancel",
                &ring,
                cx,
                |this, cx| this.clear_command_history(cx),
                |this, cx| this.ask_clear_command_history(false, cx),
            )
        });
        let no_terminal = (!can_use).then(|| {
            components::callout_frame(Tone::Info, "history.no_terminal", metrics).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .child(components::line_text(ops.history_no_terminal)),
            )
        });

        div()
            .debug_selector(|| "command.history".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.command_history_key(event, window, cx);
            }))
            .child(
                div()
                    .debug_selector(|| "command.history.body".to_owned())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p(metrics.space(spacing::SNUG))
                    .gap(metrics.space(spacing::TIGHT))
                    .children(read_problem_banner)
                    .children(no_terminal)
                    .children(confirm_bar)
                    .child(controls)
                    .child(list),
            )
    }

    /// Renders the command history dialog (R2). Skipped when the non-blocking bottom
    /// drawer is actively hosting Command History inside a terminal workspace (R3).
    pub(super) fn command_history_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.command_history_modal_blocking() {
            return None;
        }
        let modal = self.command_history_modal.as_mut()?;
        if let Some(handle) = modal.focus_pending.take() {
            window.focus(&handle);
        }
        let search_field = modal.search.clone();
        let phrase = search_field.read(cx).text().to_owned();
        let (current_host_only, failed_only) = (modal.current_host_only, modal.failed_only);
        let (selected, confirm_clear) = (modal.selected, modal.confirm_clear);
        let (scroll, ring) = (modal.scroll.clone(), modal.ring.clone());
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let matches = self.command_history_matches(cx);
        let selected = selected.min(matches.len().saturating_sub(1));
        let can_use = self.history_target(cx).is_some();

        let (header, subtitle) = self.modal_header(
            Some(Icon::Clock),
            ops.history_title.to_owned(),
            Some(ops.history_subtitle.to_owned()),
            "history.close_x",
            cx,
            |view, cx| view.close_command_history_modal(cx),
        );
        ring.begin();
        ring.field(
            "history.search",
            search_field.read(cx).focus_handle().clone(),
        );
        let has_host = self.active.is_some();
        let toggles = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::BASE))
            .when(has_host, |row| {
                row.child(
                    ring.control(
                        "history.current_host",
                        ring_room(components::checkbox(
                            "history.current_host",
                            ops.history_current_host,
                            current_host_only,
                            metrics,
                        )),
                        cx,
                    )
                    .on_click(cx.listener(|this, event, _window, cx| {
                        if let Some(modal) = this.command_history_modal.as_mut() {
                            modal.current_host_only = !modal.current_host_only;
                            modal.selected = 0;
                        }
                        this.history_pointer_done(event, cx);
                    })),
                )
            })
            .child(
                ring.control(
                    "history.failed_only",
                    ring_room(components::checkbox(
                        "history.failed_only",
                        ops.history_failed_only,
                        failed_only,
                        metrics,
                    )),
                    cx,
                )
                .on_click(cx.listener(|this, event, _window, cx| {
                    if let Some(modal) = this.command_history_modal.as_mut() {
                        modal.failed_only = !modal.failed_only;
                        modal.selected = 0;
                    }
                    this.history_pointer_done(event, cx);
                })),
            );

        let mut list = div()
            .id("history.list")
            .debug_selector(|| "history.list".to_owned())
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .max_h(dialog_list_height(window, metrics))
            .track_scroll(&scroll)
            .overflow_y_scroll();
        if matches.is_empty() {
            list = list.child(
                div()
                    .p(metrics.space(spacing::BASE))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .debug_selector(|| "history.empty".to_owned())
                    .child(if self.command_history.is_empty() {
                        ops.history_empty
                    } else {
                        ops.history_no_match
                    }),
            );
        }
        for (index, entry) in matches.into_iter().enumerate() {
            list = list.child(self.command_history_row(
                index,
                entry,
                index == selected,
                can_use,
                &phrase,
                &ring,
                cx,
            ));
        }

        let read_problem_banner = self.command_history_read_problem.as_deref().map(|reason| {
            let text = copy::fill(ops.history_read_problem, &[("reason", reason.trim())]);
            components::banner(Tone::Warning, metrics)
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::TIGHT))
                .debug_selector(|| "history.read_problem".to_owned())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(colors::TEXT_PRIMARY))
                        .child(SharedString::from(text)),
                )
                .child(
                    ring.control(
                        "history.read_problem.retry",
                        components::compact_button(
                            ops.history_retry_read,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("history.read_problem.retry"),
                        cx,
                    )
                    .debug_selector(|| "history.read_problem.retry".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.retry_command_history_read(cx);
                    })),
                )
        });
        let no_terminal = (!can_use).then(|| {
            components::callout_frame(Tone::Info, "history.no_terminal", metrics).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .child(components::line_text(ops.history_no_terminal)),
            )
        });

        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::SNUG))
            .children(read_problem_banner)
            .children(no_terminal)
            .child(
                div()
                    .debug_selector(|| "history.search".to_owned())
                    .child(search_field),
            )
            .child(toggles)
            .child(list);

        let footer = if confirm_clear {
            ring.begin();
            self.dialog_question(
                "history.clear.confirm_bar",
                ops.history_clear_prompt.to_owned(),
                ("history.clear.confirm", ops.history_clear),
                "history.clear.cancel",
                &ring,
                cx,
                |this, cx| this.clear_command_history(cx),
                |this, cx| this.ask_clear_command_history(false, cx),
            )
        } else {
            let mut actions = div();
            if !self.command_history.is_empty() {
                actions = actions.child(
                    ring.control(
                        "history.clear",
                        components::compact_button(ops.history_clear_ask, Variant::Ghost, metrics)
                            .id("history.clear"),
                        cx,
                    )
                    .debug_selector(|| "history.clear".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.ask_clear_command_history(true, cx);
                    })),
                );
            }
            components::modal_footer_noted(
                div().child(ops.history_hints),
                actions.child(
                    ring.control(
                        "history.close",
                        components::compact_button(
                            copy::ux().tool_close,
                            Variant::Secondary,
                            metrics,
                        )
                        .id("history.close"),
                        cx,
                    )
                    .debug_selector(|| "history.close".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_command_history_modal(cx);
                    })),
                ),
                metrics,
            )
        };

        Some(
            self.modal(
                window,
                "command.history",
                680.0,
                ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
            )
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.command_history_key(event, window, cx);
            })),
        )
    }

    /// A question about something that cannot be undone, in the place of a dialog's
    /// footer: it is on screen whatever the body is scrolled to.
    #[allow(clippy::too_many_arguments)]
    fn dialog_question(
        &self,
        selector: &'static str,
        text: String,
        confirm: (&'static str, &'static str),
        cancel: &'static str,
        ring: &DialogRing,
        cx: &mut Context<Self>,
        on_confirm: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_cancel: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Div {
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let (confirm, label) = confirm;
        let cancel_button = ring
            .control(
                cancel,
                components::compact_button(ops.highlights_cancel, Variant::Secondary, metrics)
                    .id(cancel),
                cx,
            )
            .debug_selector(move || cancel.to_owned())
            .on_click(cx.listener(move |this, _event, _window, cx| on_cancel(this, cx)));
        let confirm_button = ring
            .control(
                confirm,
                components::compact_button(label, Variant::Danger, metrics).id(confirm),
                cx,
            )
            .debug_selector(move || confirm.to_owned())
            .on_click(cx.listener(move |this, _event, _window, cx| on_confirm(this, cx)));
        components::modal_footer(metrics).child(
            components::callout_frame(Tone::Danger, selector, metrics)
                .flex_wrap()
                .child(
                    div()
                        .flex_1()
                        .min_w(metrics.scale(components::FOOTER_NOTE_MIN_WIDTH))
                        .whitespace_normal()
                        .child(components::line_text(text)),
                )
                .child(cancel_button)
                .child(confirm_button),
        )
    }

    /// Opens the keyword highlight dialog on its list of rules (R3). `scope` is where
    /// new rules go unless the user says otherwise.
    pub(super) fn open_custom_highlights_modal(
        &mut self,
        scope: shellune_core::HighlightScope,
        cx: &mut Context<Self>,
    ) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let name_field = cx.new(|cx| TextField::new("", cx));
        let pattern_field = cx.new(|cx| TextField::new(ops.highlights_pattern_placeholder, cx));
        const HIGHLIGHTS_IMPORT_AREA_HEIGHT: f32 = 120.0;
        let import_field = cx.new(|cx| {
            let mut area =
                crate::app::text_area::TextArea::new("", px(HIGHLIGHTS_IMPORT_AREA_HEIGHT), cx);
            area.set_placeholder(ops.highlights_import_placeholder, cx);
            area.set_monospace(true, cx);
            area
        });
        for field in [&name_field, &pattern_field] {
            cx.observe(field, |_view, _field, cx| cx.notify()).detach();
            // Enter in either field saves. The field is still being updated while it
            // reports the key, so the form reads it once that is over.
            let view = cx.entity().downgrade();
            field.update(cx, |field, _cx| {
                field.on_submit(move |_text, _window, app| {
                    let view = view.clone();
                    app.defer(move |app| {
                        let _ = view.update(app, |view, cx| view.save_highlight_rule(cx));
                    });
                    false
                });
            });
        }
        cx.observe(&import_field, |_view, _field, cx| cx.notify())
            .detach();
        let session = self.active.filter(|id| self.pane_for(*id).is_some());
        let focus = cx.focus_handle();
        self.palette = None;
        self.custom_highlights_modal = Some(CustomHighlightsModal {
            session,
            view: HighlightView::List,
            question: None,
            menu_open: false,
            menu_button: Rc::default(),
            name_field,
            pattern_field,
            is_regex: false,
            case_sensitive: false,
            session_only: false,
            new_session_only: session.is_some() && scope == shellune_core::HighlightScope::Session,
            advanced_open: false,
            color_slot: shellune_core::HighlightColorSlot::Yellow,
            attempted: false,
            import_field,
            error: None,
            focus: focus.clone(),
            focus_pending: Some(focus),
            scroll: gpui::ScrollHandle::new(),
            ring: DialogRing::default(),
        });
        cx.notify();
    }

    /// Opens the editor of a new rule for text selected in the active terminal (R3).
    pub(super) fn open_highlight_editor_for_selection(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.open_custom_highlights_modal(shellune_core::HighlightScope::Global, cx);
        self.edit_highlight_rule(None, cx);
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.view = HighlightView::Edit {
                key: None,
                from_selection: true,
            };
            modal
                .pattern_field
                .update(cx, |field, cx| field.set_text(text, cx));
        }
    }

    /// Closes the keyword highlight dialog.
    pub(super) fn close_custom_highlights_modal(&mut self, cx: &mut Context<Self>) {
        if self.custom_highlights_modal.take().is_some() {
            if self.shows_terminal(self.workspace.destination()) {
                self.pane_focus_pending = self.active;
            }
            cx.notify();
        }
    }

    /// Escape in the keyword highlight dialog: its menu, its question, the editor or
    /// the import, and only then the dialog itself (R3).
    pub(super) fn step_back_custom_highlights(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.custom_highlights_modal.as_mut() else {
            return;
        };
        if modal.menu_open {
            modal.menu_open = false;
            modal.focus_pending = Some(modal.ring.handle("highlights.menu", cx));
        } else if modal.question.is_some() {
            self.drop_highlight_question(cx);
        } else if modal.view != HighlightView::List {
            self.show_highlight_list(cx);
        } else {
            self.close_custom_highlights_modal(cx);
        }
        cx.notify();
    }

    fn drop_highlight_question(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.question = None;
            modal.focus_pending = Some(match modal.view {
                HighlightView::Import => modal.import_field.read(cx).focus_handle().clone(),
                _ => modal.focus.clone(),
            });
        }
        cx.notify();
    }

    fn show_highlight_list(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.view = HighlightView::List;
            modal.question = None;
            modal.menu_open = false;
            modal.error = None;
            modal.focus_pending = Some(modal.focus.clone());
        }
        cx.notify();
    }

    /// Shows the editor, filled with `rule` or empty for a new one.
    fn edit_highlight_rule(
        &mut self,
        rule: Option<shellune_core::CustomHighlightRule>,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.custom_highlights_modal.as_mut() else {
            return;
        };
        modal.view = HighlightView::Edit {
            key: rule.as_ref().map(highlight_rule_key),
            from_selection: false,
        };
        modal.question = None;
        modal.menu_open = false;
        modal.error = None;
        modal.attempted = false;
        modal.advanced_open = false;
        modal.is_regex = rule.as_ref().is_some_and(|rule| rule.is_regex);
        modal.case_sensitive = rule.as_ref().is_some_and(|rule| rule.case_sensitive);
        modal.session_only = rule.as_ref().map_or(modal.new_session_only, |rule| {
            rule.scope == shellune_core::HighlightScope::Session
        });
        modal.color_slot = rule
            .as_ref()
            .map_or_else(Default::default, |r| r.color_slot);
        let pattern = rule.as_ref().map(|r| r.pattern.clone()).unwrap_or_default();
        // A name the pattern gave stays empty here, so it follows the pattern.
        let name = rule
            .map(|rule| rule.name)
            .filter(|name| *name != shellune_core::CustomHighlightRule::default_name(&pattern))
            .unwrap_or_default();
        modal
            .name_field
            .update(cx, |field, cx| field.set_text(name, cx));
        modal
            .pattern_field
            .update(cx, |field, cx| field.set_text(pattern, cx));
        modal.focus_pending = Some(modal.pattern_field.read(cx).focus_handle().clone());
        cx.notify();
    }

    /// The rules the dialog lists: the ones for every terminal, then this session's.
    fn listed_highlight_rules(&self, cx: &App) -> Vec<shellune_core::CustomHighlightRule> {
        let mut rules = self.custom_highlight_rules.clone();
        rules.extend(self.session_highlight_rules(cx));
        rules
    }

    /// The terminal whose session rules the dialog works on, while it is open.
    fn highlight_session_pane(&self) -> Option<&gpui::Entity<crate::app::terminal::TerminalPane>> {
        let session = self.custom_highlights_modal.as_ref()?.session?;
        self.pane_for(session)
    }

    fn session_highlight_rules(&self, cx: &App) -> Vec<shellune_core::CustomHighlightRule> {
        self.highlight_session_pane()
            .map(|pane| pane.read(cx).session_custom_highlight_rules().to_vec())
            .unwrap_or_default()
    }

    /// Puts `rules` in force: each where its scope says, all of them or, with an error,
    /// none.
    fn commit_highlight_rules(
        &mut self,
        rules: Vec<shellune_core::CustomHighlightRule>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let (global, session): (Vec<_>, Vec<_>) = rules
            .into_iter()
            .partition(|rule| rule.scope == shellune_core::HighlightScope::Global);
        let compile = |rules: &[shellune_core::CustomHighlightRule]| {
            shellune_terminal::CompiledCustomRules::compile(rules)
                .map(std::sync::Arc::new)
                .map_err(|problem| highlight_compile_problem(&problem, ops))
        };
        let compiled_global = compile(&global)?;
        let compiled_session = compile(&session)?;
        match self.highlight_session_pane().cloned() {
            Some(pane) => pane.update(cx, |pane, cx| {
                pane.set_session_custom_highlights(session, compiled_session, cx);
            }),
            None if session.is_empty() => {}
            None => return Err(ops.highlights_no_session.to_owned()),
        }
        if global != self.custom_highlight_rules {
            self.custom_highlight_rules = global;
            self.compiled_global_highlights = std::sync::Arc::clone(&compiled_global);
            for pane in self.panes.iter().filter_map(|open| open.content.terminal()) {
                let shared = std::sync::Arc::clone(&compiled_global);
                pane.update(cx, |pane, cx| {
                    pane.set_global_custom_highlights(shared, cx);
                });
            }
            self.persist_preferences();
        }
        Ok(())
    }

    /// The rule the editor describes now, or why it is not one yet.
    fn highlight_draft(
        &self,
        cx: &App,
    ) -> Option<
        Result<shellune_core::CustomHighlightRule, shellune_terminal::CustomHighlightCompileError>,
    > {
        let modal = self.custom_highlights_modal.as_ref()?;
        let pattern = modal.pattern_field.read(cx).text();
        let mut name = modal.name_field.read(cx).text().trim().to_owned();
        if name.is_empty() {
            name = shellune_core::CustomHighlightRule::default_name(pattern);
        }
        let scope = if modal.session_only {
            shellune_core::HighlightScope::Session
        } else {
            shellune_core::HighlightScope::Global
        };
        let rule = shellune_core::check_rule_pattern(pattern)
            .and_then(|()| {
                shellune_core::CustomHighlightRule::new(
                    name,
                    pattern,
                    modal.is_regex,
                    modal.color_slot,
                    scope,
                )
            })
            .map_err(shellune_terminal::CustomHighlightCompileError::from)
            .and_then(|mut rule| {
                rule.case_sensitive = modal.case_sensitive;
                shellune_terminal::validate_custom_highlight_rule(&rule).map(|()| rule)
            });
        Some(rule)
    }

    /// Saves the rule in the editor (R3). A rule that is not valid is not saved: the
    /// field says why and the rules in force stay.
    fn save_highlight_rule(&mut self, cx: &mut Context<Self>) {
        let Some(HighlightView::Edit {
            key,
            from_selection,
        }) = self
            .custom_highlights_modal
            .as_ref()
            .map(|modal| modal.view)
        else {
            return;
        };
        let Some(draft) = self.highlight_draft(cx) else {
            return;
        };
        let Ok(mut rule) = draft else {
            if let Some(modal) = self.custom_highlights_modal.as_mut() {
                modal.attempted = true;
            }
            cx.notify();
            return;
        };
        let mut rules = self.listed_highlight_rules(cx);
        let at = key.and_then(|key| {
            rules
                .iter()
                .position(|saved| highlight_rule_key(saved) == key)
        });
        match at {
            Some(at) => {
                // Moved into a list where its identifier is taken, it gets one of its own.
                let id = rules[at].id;
                if !rules.iter().enumerate().any(|(other, saved)| {
                    other != at && highlight_rule_key(saved) == (rule.scope, id)
                }) {
                    rule.id = id;
                }
                rule.enabled = rules[at].enabled;
                rules[at] = rule;
            }
            None => rules.push(rule),
        }
        match self.commit_highlight_rules(rules, cx) {
            Ok(()) => {
                let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
                self.toast(Tone::Positive, ops.highlights_saved_toast, None, cx);
                if from_selection {
                    self.close_custom_highlights_modal(cx);
                } else {
                    self.show_highlight_list(cx);
                }
            }
            Err(problem) => self.highlight_error(problem, cx),
        }
    }

    fn highlight_error(&mut self, problem: String, cx: &mut Context<Self>) {
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.error = Some(problem);
        }
        cx.notify();
    }

    fn toggle_highlight_rule(&mut self, key: HighlightRuleKey, cx: &mut Context<Self>) {
        let mut rules = self.listed_highlight_rules(cx);
        if let Some(rule) = rules
            .iter_mut()
            .find(|rule| highlight_rule_key(rule) == key)
        {
            rule.enabled = !rule.enabled;
        }
        if let Err(problem) = self.commit_highlight_rules(rules, cx) {
            self.highlight_error(problem, cx);
        }
        cx.notify();
    }

    fn ask_highlight_question(&mut self, question: HighlightQuestion, cx: &mut Context<Self>) {
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.question = Some(question);
            modal.error = None;
            modal.focus_pending = Some(modal.ring.handle("highlights.question.cancel", cx));
        }
        cx.notify();
    }

    /// Does what the open question asked about.
    fn confirm_highlight_question(&mut self, cx: &mut Context<Self>) {
        let question = self
            .custom_highlights_modal
            .as_mut()
            .and_then(|modal| modal.question.take());
        match question {
            Some(HighlightQuestion::Delete(key)) => {
                let mut rules = self.listed_highlight_rules(cx);
                rules.retain(|rule| highlight_rule_key(rule) != key);
                match self.commit_highlight_rules(rules, cx) {
                    Ok(()) => self.show_highlight_list(cx),
                    Err(problem) => self.highlight_error(problem, cx),
                }
            }
            Some(HighlightQuestion::Import(rules)) => self.apply_highlight_import(rules, cx),
            None => {}
        }
    }

    fn export_highlight_rules(&mut self, cx: &mut Context<Self>) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let rules = self.listed_highlight_rules(cx);
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.menu_open = false;
            modal.focus_pending = Some(modal.ring.handle("highlights.menu", cx));
        }
        match shellune_core::export_custom_highlight_rules_json(&rules) {
            Ok(json) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
                self.toast(Tone::Positive, ops.highlights_exported_toast, None, cx);
            }
            Err(problem) => self.highlight_error(highlight_rule_problem(&problem, ops), cx),
        }
        cx.notify();
    }

    fn show_highlight_import(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.custom_highlights_modal.as_mut() {
            modal.view = HighlightView::Import;
            modal.menu_open = false;
            modal.error = None;
            modal
                .import_field
                .update(cx, |area, cx| area.replace_all("", cx));
            modal.focus_pending = Some(modal.import_field.read(cx).focus_handle().clone());
        }
        cx.notify();
    }

    /// Reads the pasted rules and, when there are rules they would replace, asks first.
    fn review_highlight_import(&mut self, cx: &mut Context<Self>) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let Some(raw) = self
            .custom_highlights_modal
            .as_ref()
            .map(|modal| modal.import_field.read(cx).text().to_owned())
        else {
            return;
        };
        let rules = match shellune_core::import_custom_highlight_rules_json(&raw) {
            Ok(rules) => rules,
            Err(problem) => {
                self.highlight_error(highlight_rule_problem(&problem, ops), cx);
                return;
            }
        };
        // What could not be put in force is said before the question, not after it.
        // The two lists are put in force separately, so each is checked on its own.
        for scope in shellune_core::HighlightScope::ALL {
            if let Err(problem) =
                shellune_terminal::CompiledCustomRules::compile_for_scope(&rules, scope)
            {
                self.highlight_error(highlight_compile_problem(&problem, ops), cx);
                return;
            }
        }
        if self.listed_highlight_rules(cx).is_empty() {
            self.apply_highlight_import(rules, cx);
        } else {
            self.ask_highlight_question(HighlightQuestion::Import(rules), cx);
        }
    }

    fn apply_highlight_import(
        &mut self,
        rules: Vec<shellune_core::CustomHighlightRule>,
        cx: &mut Context<Self>,
    ) {
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let count = rules.len().to_string();
        match self.commit_highlight_rules(rules, cx) {
            Ok(()) => {
                self.show_highlight_list(cx);
                let done = copy::fill(ops.highlights_imported_toast, &[("count", &count)]);
                self.toast(Tone::Positive, done, None, cx);
            }
            Err(problem) => self.highlight_error(problem, cx),
        }
    }

    fn custom_highlights_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.custom_highlights_modal.as_ref() else {
            return;
        };
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let control = modal.ring.focused_control(window);
        let in_list = control.is_some() || modal.focus.is_focused(window);
        let covered = modal.menu_open || modal.question.is_some();
        let stepped = match key {
            "escape" => {
                self.step_back_custom_highlights(cx);
                cx.stop_propagation();
                return;
            }
            "tab" if !mods.control && !mods.alt && !mods.platform => {
                modal.ring.step("", mods.shift, window)
            }
            "up" | "down" if in_list && !mods.modified() => {
                let rows = if covered || modal.view != HighlightView::List {
                    ""
                } else {
                    "highlights.row."
                };
                modal.ring.step(rows, key == "up", window)
            }
            "left" | "right" if in_list && !mods.modified() => {
                let colors = control
                    .as_ref()
                    .is_some_and(|name| name.starts_with("highlights.color."));
                modal.ring.step(
                    if colors { "highlights.color." } else { "" },
                    key == "left",
                    window,
                )
            }
            // The focused control is pressed as the key comes up.
            "enter" | "space" if control.is_some() => {
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        // The list follows the keyboard to a rule below its fold.
        if modal.view == HighlightView::List
            && let Some(row) = stepped
                .as_ref()
                .and_then(|name| name.rsplit('.').next())
                .and_then(|row| row.parse::<usize>().ok())
        {
            modal.scroll.scroll_to_item(row);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// `text` as the terminal draws a match of a rule with this colour: on the
    /// terminal's own background, so it is judged where it will be read.
    fn highlight_sample(
        &self,
        text: impl Into<SharedString>,
        slot: shellune_core::HighlightColorSlot,
    ) -> Div {
        let metrics = self.metrics();
        let (ink, canvas) = crate::app::terminal::highlight_sample_colors(slot);
        div()
            .min_w_0()
            .max_w_full()
            .truncate()
            .px(metrics.space(spacing::NARROW))
            .py(metrics.space(spacing::HALF))
            .rounded(metrics.radius_small())
            .bg(canvas)
            .border_1()
            .border_color(theme::swatch(colors::BORDER))
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.label_size())
            .text_color(ink)
            .child(components::line_text(text))
    }

    /// One rule of the list: whether it is on, its match in its colour, and what is
    /// special about it.
    fn highlight_rule_row(
        &self,
        index: usize,
        rule: shellune_core::CustomHighlightRule,
        ring: &DialogRing,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let key = highlight_rule_key(&rule);
        let color = highlight_color_label(rule.color_slot, ops);
        let named = rule.name != shellune_core::CustomHighlightRule::default_name(&rule.pattern);
        let session_only = rule.scope == shellune_core::HighlightScope::Session;
        let editable = rule.clone();
        let row = ring.control(
            format!("highlights.row.{index}"),
            ring_room(
                components::compact_row_frame(components::ControlState::Resting, false, metrics)
                    .id(SharedString::from(format!("highlights.row.{index}"))),
            ),
            cx,
        );
        let toggle = ring
            .control(
                format!("highlights.toggle.{index}"),
                ring_room(
                    div()
                        .id(SharedString::from(format!("highlights.toggle.{index}")))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded_full(),
                ),
                cx,
            )
            .debug_selector(move || format!("highlights.toggle.{index}"))
            .cursor_pointer()
            .tooltip(components::tooltip(if rule.enabled {
                ops.highlights_turn_off
            } else {
                ops.highlights_turn_on
            }))
            .child(components::switch(rule.enabled, metrics))
            .on_click(cx.listener(move |view, _event, _window, cx| {
                cx.stop_propagation();
                view.toggle_highlight_rule(key, cx);
            }));
        let delete = ring
            .control(
                format!("highlights.delete.{index}"),
                ring_room(
                    components::icon_only_button(Icon::Trash, metrics)
                        .id(SharedString::from(format!("highlights.delete.{index}"))),
                ),
                cx,
            )
            .debug_selector(move || format!("highlights.delete.{index}"))
            .tooltip(components::tooltip(ops.highlights_delete))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.ask_highlight_question(HighlightQuestion::Delete(key), cx);
            }));
        row.debug_selector(move || format!("highlights.row.{index}"))
            .cursor_pointer()
            .tooltip(components::tooltip(ops.highlights_edit))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.edit_highlight_rule(Some(editable.clone()), cx);
            }))
            .child(toggle)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .when(!rule.enabled, |cell| cell.opacity(0.55))
                    .child(
                        self.highlight_sample(rule.pattern, rule.color_slot)
                            .flex_shrink()
                            .debug_selector(move || format!("highlights.sample.{index}")),
                    )
                    .when(named, |cell| {
                        cell.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(colors::TEXT_SECONDARY))
                                .child(components::line_text(rule.name)),
                        )
                    }),
            )
            .when(rule.is_regex, |row| {
                row.child(
                    components::whole_tag(ops.highlights_regex, metrics)
                        .debug_selector(move || format!("highlights.regex_mark.{index}")),
                )
            })
            .when(session_only, |row| {
                row.child(components::whole_tag(ops.highlights_session_only, metrics))
            })
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(colors::TEXT_MUTED))
                    .child(color),
            )
            .child(delete)
    }

    /// The editor of one rule: what to match, its colour, and the rest folded away.
    fn highlight_editor(
        &self,
        modal: &CustomHighlightsModal,
        problem: Option<&shellune_terminal::CustomHighlightCompileError>,
        cx: &mut Context<Self>,
    ) -> Div {
        use shellune_core::HighlightRuleProblem as Rule;
        use shellune_terminal::CustomHighlightCompileError as Problem;
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let ring = &modal.ring;
        let pattern = modal.pattern_field.read(cx).text().to_owned();
        let about_name = matches!(
            problem,
            Some(Problem::Rule(
                Rule::EmptyName | Rule::InvalidName | Rule::NameTooLong { .. }
            ))
        );
        // An empty pattern is where everyone starts; it is a problem once saving it was
        // tried.
        let worth_saying = |problem: &&Problem| {
            modal.attempted || !matches!(problem, Problem::Rule(Rule::EmptyPattern))
        };
        let error_line = |selector: &'static str, text: String| {
            div()
                .debug_selector(move || selector.to_owned())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(Tone::Danger.text())
                .child(components::line_text(text))
        };
        let problem_text = problem
            .filter(worth_saying)
            .map(|problem| highlight_compile_problem(problem, ops));
        let (name_error, pattern_error) = if about_name {
            (problem_text, None)
        } else {
            (None, problem_text)
        };

        ring.field(
            "highlights.field.pattern",
            modal.pattern_field.read(cx).focus_handle().clone(),
        );
        let pattern_block = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(components::form_label(
                ops.highlights_pattern_label,
                metrics,
            ))
            .child(
                div()
                    .debug_selector(|| "highlights.field.pattern".to_owned())
                    .child(modal.pattern_field.clone()),
            )
            .children(pattern_error.map(|text| error_line("highlights.error", text)))
            .when(!pattern.is_empty(), |block| {
                block.child(
                    div().flex().min_w_0().child(
                        self.highlight_sample(pattern.clone(), modal.color_slot)
                            .debug_selector(|| "highlights.preview".to_owned()),
                    ),
                )
            });

        let mut swatches = div()
            .flex()
            .flex_wrap()
            .gap(metrics.space(spacing::HAIRLINE));
        for slot in shellune_core::HighlightColorSlot::ALL {
            let selector = format!("highlights.color.{}", slot.as_str());
            let chosen = modal.color_slot == slot;
            let (color, canvas) = crate::app::terminal::highlight_sample_colors(slot);
            swatches = swatches.child(
                ring.control(
                    selector.clone(),
                    div()
                        .id(SharedString::from(selector.clone()))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::NARROW))
                        .h(metrics.compact_control_height())
                        .px(metrics.space(spacing::TIGHT))
                        .rounded(metrics.radius_medium())
                        .border_1()
                        .border_color(if chosen {
                            theme::swatch(colors::ACCENT)
                        } else {
                            theme::swatch(colors::BORDER)
                        }),
                    cx,
                )
                .debug_selector(move || selector.clone())
                .cursor_pointer()
                .hover(|style| style.bg(theme::swatch(colors::SURFACE_HOVER)))
                .text_size(metrics.label_size())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if let Some(modal) = this.custom_highlights_modal.as_mut() {
                        modal.color_slot = slot;
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(metrics.scale(TAB_SWATCH_SIZE))
                        .rounded_full()
                        .bg(color)
                        .when(chosen, |drop| {
                            drop.child(icons::icon(
                                Icon::Check,
                                metrics.scale(TAB_SWATCH_MARK_SIZE),
                                canvas,
                            ))
                        }),
                )
                .child(highlight_color_label(slot, ops)),
            );
        }

        let advanced_open = modal.advanced_open || about_name;
        let mut in_use = Vec::new();
        let name = modal.name_field.read(cx).text().trim().to_owned();
        if !name.is_empty() {
            in_use.push(name);
        }
        for (on, label) in [
            (modal.is_regex, ops.highlights_regex),
            (modal.case_sensitive, ops.highlights_case_sensitive),
            (modal.session_only, ops.highlights_session_only),
        ] {
            if on {
                in_use.push(label.to_owned());
            }
        }
        let disclosure = ring
            .control(
                "highlights.advanced",
                components::disclosure(
                    advanced_open,
                    ops.highlights_advanced,
                    if in_use.is_empty() {
                        ops.highlights_advanced_hint.to_owned()
                    } else {
                        in_use.join(" · ")
                    },
                    metrics,
                )
                .id("highlights.advanced"),
                cx,
            )
            .debug_selector(|| "highlights.advanced".to_owned())
            .on_click(cx.listener(|this, _event, _window, cx| {
                if let Some(modal) = this.custom_highlights_modal.as_mut() {
                    modal.advanced_open = !modal.advanced_open;
                }
                cx.notify();
            }));
        let advanced = advanced_open.then(|| {
            ring.field(
                "highlights.field.name",
                modal.name_field.read(cx).focus_handle().clone(),
            );
            type Flag = fn(&mut CustomHighlightsModal) -> &mut bool;
            let mut options: Vec<(&'static str, &'static str, bool, Flag)> = vec![
                (
                    "highlights.regex",
                    ops.highlights_regex,
                    modal.is_regex,
                    |modal| &mut modal.is_regex,
                ),
                (
                    "highlights.case_sensitive",
                    ops.highlights_case_sensitive,
                    modal.case_sensitive,
                    |modal| &mut modal.case_sensitive,
                ),
            ];
            if self.highlight_session_pane().is_some() {
                options.push((
                    "highlights.session_only",
                    ops.highlights_session_only,
                    modal.session_only,
                    |modal| &mut modal.session_only,
                ));
            }
            let mut flags = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.space(spacing::BASE));
            for (id, label, on, flag) in options {
                flags = flags.child(
                    ring.control(
                        id,
                        ring_room(components::checkbox(id, label, on, metrics)),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if let Some(modal) = this.custom_highlights_modal.as_mut() {
                            let flag = flag(modal);
                            *flag = !*flag;
                        }
                        cx.notify();
                    })),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::TIGHT))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(components::form_label(ops.highlights_name_label, metrics))
                        .child(
                            div()
                                .debug_selector(|| "highlights.field.name".to_owned())
                                .child(modal.name_field.clone()),
                        )
                        .children(name_error.map(|text| error_line("highlights.name_error", text))),
                )
                .child(flags)
        });
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::SNUG))
            .child(pattern_block)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(components::form_label(ops.highlights_color_label, metrics))
                    .child(swatches),
            )
            .child(disclosure)
            .children(advanced)
    }

    /// The dialog's own menu, for what is needed rarely: import and export.
    fn highlight_menu(
        &self,
        modal: &CustomHighlightsModal,
        window: &Window,
        can_export: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let viewport = window.viewport_size();
        modal.ring.begin();
        let import = modal
            .ring
            .control(
                "highlights.import.open",
                ring_room(components::menu_entry(
                    ops.highlights_import_json,
                    "highlights.import.open",
                    Some(Icon::Import),
                    true,
                    false,
                    metrics,
                )),
                cx,
            )
            .on_click(cx.listener(|this, _event, _window, cx| this.show_highlight_import(cx)));
        let export = ring_room(components::menu_entry(
            ops.highlights_export_json,
            "highlights.export",
            Some(Icon::Copy),
            can_export,
            false,
            metrics,
        ));
        let export = if can_export {
            modal
                .ring
                .control("highlights.export", export, cx)
                .on_click(cx.listener(|this, _event, _window, cx| this.export_highlight_rules(cx)))
        } else {
            export
        };
        let button = modal.menu_button.get();
        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .w(viewport.width)
            .h(viewport.height)
            .child(
                div()
                    .id("highlights.menu.backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_any_mouse_down(cx.listener(|this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.step_back_custom_highlights(cx);
                    })),
            )
            .child(
                gpui::anchored()
                    .anchor(gpui::Corner::TopRight)
                    .position(gpui::point(button.right(), button.bottom()))
                    .snap_to_window_with_margin(metrics.space(spacing::TIGHT))
                    .child(
                        div().occlude().child(
                            components::menu_card("highlights.menu.card", metrics)
                                .child(import)
                                .child(export),
                        ),
                    ),
            )
    }

    /// Renders the keyword highlight dialog (R3).
    pub(super) fn custom_highlights_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(handle) = self.custom_highlights_modal.as_mut()?.focus_pending.take() {
            window.focus(&handle);
        }
        let modal = self.custom_highlights_modal.as_ref()?;
        let metrics = self.metrics();
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(self.workspace.locale());
        let ring = modal.ring.clone();
        ring.begin();
        let rules = self.listed_highlight_rules(cx);
        let count = rules.len();
        let in_list = modal.view == HighlightView::List;

        let menu_button = in_list.then(|| {
            let place = modal.menu_button.clone();
            ring.control(
                "highlights.menu",
                ring_room(components::icon_only_button(Icon::More, metrics).id("highlights.menu")),
                cx,
            )
            .debug_selector(|| "highlights.menu".to_owned())
            .tooltip(components::tooltip(ops.highlights_menu))
            .on_click(cx.listener(|this, _event, _window, cx| {
                if let Some(modal) = this.custom_highlights_modal.as_mut() {
                    modal.menu_open = true;
                    modal.question = None;
                    modal.focus_pending = Some(modal.ring.handle("highlights.import.open", cx));
                }
                cx.notify();
            }))
            .child(
                gpui::canvas(
                    move |bounds, _window, _cx| place.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
        });
        let (title, desc) = match modal.view {
            HighlightView::List => (ops.highlights_title, Some(ops.highlights_desc)),
            HighlightView::Edit { key: None, .. } => (ops.highlights_add, None),
            HighlightView::Edit { .. } => (ops.highlights_edit, None),
            HighlightView::Import => (ops.highlights_import_title, None),
        };
        let (header, subtitle) = self.modal_header_with_trailing(
            Some(Icon::Pencil),
            title.to_owned(),
            desc.map(str::to_owned),
            menu_button,
            "highlights.close_x",
            cx,
            |view, cx| view.close_custom_highlights_modal(cx),
        );

        let draft = matches!(modal.view, HighlightView::Edit { .. })
            .then(|| self.highlight_draft(cx))
            .flatten();
        let draft_problem = draft.as_ref().and_then(|draft| draft.as_ref().err());
        let names: HashMap<_, _> = rules
            .iter()
            .map(|rule| (highlight_rule_key(rule), rule.name.clone()))
            .collect();
        let content = match modal.view {
            HighlightView::List if rules.is_empty() => div()
                .py(metrics.space(spacing::BASE))
                .text_size(metrics.label_size())
                .text_color(theme::swatch(colors::TEXT_MUTED))
                .debug_selector(|| "highlights.empty".to_owned())
                .child(ops.highlights_empty)
                .into_any_element(),
            HighlightView::List => {
                let mut list = div()
                    .id("highlights.list")
                    .debug_selector(|| "highlights.list".to_owned())
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .max_h(dialog_list_height(window, metrics))
                    .track_scroll(&modal.scroll)
                    .overflow_y_scroll();
                for (index, rule) in rules.into_iter().enumerate() {
                    list = list.child(self.highlight_rule_row(index, rule, &ring, cx));
                }
                list.into_any_element()
            }
            HighlightView::Edit { .. } => self
                .highlight_editor(modal, draft_problem, cx)
                .into_any_element(),
            HighlightView::Import => {
                ring.field(
                    "highlights.import.field",
                    modal.import_field.read(cx).focus_handle().clone(),
                );
                div()
                    .debug_selector(|| "highlights.import.form".to_owned())
                    .child(modal.import_field.clone())
                    .into_any_element()
            }
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::LOOSE))
            .pb(metrics.space(spacing::SNUG))
            .track_focus(&modal.focus)
            .child(content)
            .children(modal.error.clone().map(|error| {
                components::callout_frame(Tone::Danger, "highlights.problem", metrics).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(components::line_text(error)),
                )
            }));

        let button = |id: &'static str, label: &'static str, variant: Variant, cx: &App| {
            ring.control(
                id,
                components::compact_button(label, variant, metrics).id(id),
                cx,
            )
            .debug_selector(move || id.to_owned())
        };
        let footer = if let Some(question) = modal.question.as_ref() {
            ring.begin();
            let (text, label) = match question {
                HighlightQuestion::Delete(key) => (
                    copy::fill(
                        ops.highlights_delete_prompt,
                        &[("name", names.get(key).map_or("", String::as_str))],
                    ),
                    ops.highlights_delete,
                ),
                HighlightQuestion::Import(rules) => (
                    copy::fill(
                        ops.highlights_import_prompt,
                        &[
                            ("old", &count.to_string()),
                            ("new", &rules.len().to_string()),
                        ],
                    ),
                    ops.highlights_import_replace,
                ),
            };
            self.dialog_question(
                "highlights.question",
                text,
                ("highlights.question.confirm", label),
                "highlights.question.cancel",
                &ring,
                cx,
                |this, cx| this.confirm_highlight_question(cx),
                |this, cx| this.drop_highlight_question(cx),
            )
        } else if in_list {
            components::modal_footer(metrics)
                .child(
                    button(
                        "highlights.close",
                        copy::ux().tool_close,
                        Variant::Secondary,
                        cx,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.close_custom_highlights_modal(cx);
                    })),
                )
                .child(
                    button("highlights.add", ops.highlights_add, Variant::Primary, cx).on_click(
                        cx.listener(|this, _event, _window, cx| {
                            this.edit_highlight_rule(None, cx);
                        }),
                    ),
                )
        } else {
            let import = modal.view == HighlightView::Import;
            let back = button(
                "highlights.cancel",
                ops.highlights_cancel,
                Variant::Secondary,
                cx,
            )
            .on_click(cx.listener(|this, _event, _window, cx| this.show_highlight_list(cx)));
            let go = if import {
                button(
                    "highlights.import.apply",
                    ops.highlights_import_apply,
                    Variant::Primary,
                    cx,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.review_highlight_import(cx);
                }))
            } else if draft_problem.is_some() {
                components::compact_button_with_state(
                    ops.highlights_save,
                    Variant::Primary,
                    components::ControlState::Disabled,
                    metrics,
                )
                .id("highlights.save")
                .debug_selector(|| "highlights.save".to_owned())
                // It saves nothing, but an empty pattern then says what is missing.
                .on_click(cx.listener(|this, _event, _window, cx| this.save_highlight_rule(cx)))
            } else {
                button("highlights.save", ops.highlights_save, Variant::Primary, cx)
                    .on_click(cx.listener(|this, _event, _window, cx| this.save_highlight_rule(cx)))
            };
            components::modal_footer(metrics).child(back).child(go)
        };
        let menu = modal
            .menu_open
            .then(|| self.highlight_menu(modal, window, count > 0, cx));
        Some(
            self.modal(
                window,
                "custom.highlights",
                580.0,
                ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
            )
            .children(menu)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.custom_highlights_key(event, window, cx);
            })),
        )
    }

    // -----------------------------------------------------------------------
    // Test helpers for T8 features
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub fn open_command_history_for_test(&mut self, cx: &mut Context<Self>) {
        self.open_command_history_modal(cx);
    }

    #[cfg(test)]
    pub fn command_history_entries_for_test(&self) -> Vec<shellune_storage::CommandHistoryEntry> {
        self.command_history.entries().to_vec()
    }

    #[cfg(test)]
    pub fn record_command_history_for_test(
        &mut self,
        entry: shellune_storage::CommandHistoryEntry,
        cx: &mut Context<Self>,
    ) {
        if self.command_history.record(entry) {
            self.save_command_history_if_safe();
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn command_history_read_problem_for_test(&self) -> Option<String> {
        self.command_history_read_problem.clone()
    }

    #[cfg(test)]
    pub fn open_custom_highlights_for_test(
        &mut self,
        scope: shellune_core::HighlightScope,
        cx: &mut Context<Self>,
    ) {
        self.open_custom_highlights_modal(scope, cx);
    }

    #[cfg(test)]
    pub fn custom_highlight_rules_for_test(&self) -> Vec<shellune_core::CustomHighlightRule> {
        self.custom_highlight_rules.clone()
    }

    #[cfg(test)]
    pub fn toggle_snippet_quick_bar_for_test(&mut self, cx: &mut Context<Self>) {
        self.toggle_snippet_quick_bar(cx);
    }

    #[cfg(test)]
    pub fn snippet_quick_bar_open_for_test(&self) -> bool {
        self.snippet_quick_bar_open
    }

    #[cfg(test)]
    pub fn command_history_visible_count_for_test(&self, cx: &App) -> usize {
        self.command_history_matches(cx).len()
    }

    /// What the keyword highlight dialog has on top, for a test.
    #[cfg(test)]
    pub fn highlight_view_for_test(&self) -> Option<&'static str> {
        let modal = self.custom_highlights_modal.as_ref()?;
        Some(match modal.view {
            _ if modal.menu_open => "menu",
            _ if modal.question.is_some() => "question",
            HighlightView::List => "list",
            HighlightView::Edit { .. } => "edit",
            HighlightView::Import => "import",
        })
    }

    #[cfg(test)]
    pub fn history_bounds_error_for_test(&self) -> Option<String> {
        self.history_bounds_error.clone()
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    /// Opens the command history on its first failed command, for a capture (R2).
    pub fn capture_open_command_history(&mut self, cx: &mut Context<Self>) {
        self.open_command_history_modal(cx);
        let failed = self
            .command_history_matches(cx)
            .iter()
            .position(shellune_storage::CommandHistoryEntry::failed);
        if let Some(modal) = self.command_history_modal.as_mut() {
            modal.selected = failed.unwrap_or_default();
        }
    }

    /// Opens the keyword highlights on their list, or with `edit` on the first rule, for
    /// a capture (R3).
    pub fn capture_open_highlights(&mut self, edit: bool, cx: &mut Context<Self>) {
        self.open_custom_highlights_modal(shellune_core::HighlightScope::Global, cx);
        if edit {
            let rule = self.custom_highlight_rules.first().cloned();
            self.edit_highlight_rule(rule, cx);
        }
    }

    /// How many rows the open dialog of the two lists, for a capture.
    #[must_use]
    pub fn capture_dialog_rows(&self, cx: &App) -> Option<usize> {
        if self.command_history_modal.is_some() {
            return Some(self.command_history_matches(cx).len());
        }
        self.custom_highlights_modal
            .is_some()
            .then(|| self.listed_highlight_rules(cx).len())
    }
}
