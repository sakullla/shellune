//! Path-bar inline directory bookmarks popover (R6).
//!
//! Owns no credentials or connection. Navigation uses only the file channel
//! whose panel opened this popover, and never blocks the terminal or other
//! workbench panels behind a modal scrim.

use super::*;
use copy::file_search::{SearchStrings, for_locale};
use shellune_storage::templates::bookmarks::{Bookmark, Error, Location};

/// Maximum scrollable list height inside the inline bookmarks popover before scaling.
const BOOKMARKS_POPOVER_LIST_MAX_H: f32 = 160.0;

pub(super) struct Dialog {
    pub(super) session: SessionId,
    pub(super) source: FileSource,
    pub(super) focus: FocusHandle,
    location: Option<Location>,
    entries: Vec<Bookmark>,
    current: Option<String>,
    cursor: usize,
    action: Option<Action>,
    editing: Option<Edit>,
    pub(super) field: Entity<TextField>,
    problem: Option<String>,
    scroll: gpui::ScrollHandle,
    anchor: gpui::ScrollAnchor,
}

enum Edit {
    New(String),
    Rename(Bookmark),
}

impl Edit {
    fn path(&self) -> &str {
        match self {
            Self::New(path) => path,
            Self::Rename(bookmark) => &bookmark.path,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Add,
    Rename,
    Remove,
    Open,
    Cancel,
    Save,
}

impl Dialog {
    pub(super) fn focus(&self, cx: &gpui::App) -> FocusHandle {
        if self.editing.is_some() {
            self.field.read(cx).focus_handle().clone()
        } else {
            self.focus.clone()
        }
    }

    pub(super) fn owns_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focus.contains_focused(window, cx)
            || self.field.read(cx).focus_handle().is_focused(window)
    }

    fn actions(&self) -> Vec<Action> {
        if self.editing.is_some() {
            return vec![Action::Cancel, Action::Save];
        }
        let mut actions = Vec::new();
        if self.current.is_some() {
            actions.push(Action::Add);
        }
        if !self.entries.is_empty() {
            actions.extend([Action::Rename, Action::Remove, Action::Open]);
        }
        actions
    }

    fn current_is_bookmarked(&self) -> bool {
        let Some(current) = self.current.as_deref() else {
            return false;
        };
        self.entries.iter().any(|entry| entry.path == current)
    }

    fn save(
        &mut self,
        root: &std::path::Path,
        files: &mut FileViews,
        original: Option<&Bookmark>,
        next: Option<Bookmark>,
    ) -> Result<(), Error> {
        self.entries = match &self.location {
            Some(location) => Bookmark::update(root, location, original, next)?,
            None => {
                let entries = files
                    .temporary_bookmarks(self.session)
                    .ok_or(Error::Changed)?;
                *entries = Bookmark::edited(entries, original, next)?;
                entries.clone()
            }
        };
        self.cursor = next_index(&self.entries, original, self.cursor);
        self.editing = None;
        Ok(())
    }
}

fn next_index(entries: &[Bookmark], original: Option<&Bookmark>, cursor: usize) -> usize {
    original.map_or(0, |old| {
        entries
            .iter()
            .position(|entry| entry.path == old.path)
            .unwrap_or_else(|| cursor.min(entries.len().saturating_sub(1)))
    })
}

fn default_bookmark_name(path: &str) -> String {
    path.rsplit('/')
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or("/")
        .to_owned()
}

fn problem(error: Error, words: &SearchStrings) -> String {
    match error {
        Error::Invalid => words.invalid.into(),
        Error::Duplicate => words.duplicate.into(),
        Error::Changed => words.changed.into(),
        Error::Storage(reason) => format!("{} {reason}", words.storage_error),
    }
}

impl ShelluneView {
    fn bookmark_location_valid(
        &self,
        id: SessionId,
        source: FileSource,
        key: Option<&Location>,
    ) -> bool {
        if self.active != Some(id) || !self.files.is_open(id) {
            return false;
        }
        match (source, key) {
            (FileSource::Local, Some(Location::Local)) => true,
            (FileSource::Remote, Some(Location::Ssh { id: host_id, .. })) => {
                self.files.bookmark_host(id) == key
                    && self.book.host(*host_id).map(Location::ssh).as_ref() == key
            }
            (FileSource::Remote, None) => self.files.bookmark_host(id).is_none(),
            _ => false,
        }
    }

    pub(super) fn show_file_bookmarks(
        &mut self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) {
        if self
            .file_bookmarks
            .as_ref()
            .is_some_and(|dialog| dialog.session == id && dialog.source == source)
        {
            self.close_file_bookmarks(cx);
            return;
        }
        let words = for_locale(self.workspace.locale());
        let location = match source {
            FileSource::Local => Some(Location::Local),
            FileSource::Remote => self.files.bookmark_host(id).cloned(),
        };
        if !self.bookmark_location_valid(id, source, location.as_ref()) {
            self.toast(Tone::Warning, words.host_changed, None, cx);
            return;
        }
        let entries = match &location {
            Some(key) => match Bookmark::load(self.store.root(), key) {
                Ok(entries) => entries,
                Err(error) => {
                    self.toast(Tone::Warning, problem(error, words), None, cx);
                    return;
                }
            },
            None => self
                .files
                .temporary_bookmarks(id)
                .cloned()
                .unwrap_or_default(),
        };
        let current = self
            .files
            .browser_in(id, source)
            .and_then(|browser| browser.current_directory())
            .map(str::to_owned);
        let scroll = gpui::ScrollHandle::new();
        let focus = cx.focus_handle();
        self.file_bookmarks = Some(Dialog {
            session: id,
            source,
            focus: focus.clone(),
            location,
            entries,
            current,
            cursor: 0,
            action: None,
            editing: None,
            field: cx.new(|cx| TextField::new(words.bookmark_name, cx)),
            problem: None,
            anchor: gpui::ScrollAnchor::for_handle(scroll.clone()),
            scroll,
        });
        self.field_focus_pending = Some(focus);
        self.files_panel_focus_pending = None;
        cx.notify();
    }

    pub(super) fn close_file_bookmarks(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.file_bookmarks.take() {
            if !self.has_blocking_modal(cx) {
                self.field_focus_pending = None;
                self.restore_focus_pending = true;
                if self.active == Some(dialog.session) && self.files.is_open(dialog.session) {
                    self.restore_files_focus(dialog.source, cx);
                }
            }
            cx.notify();
        }
    }

    /// 1-click star or unstar the current directory inside the path-bar bookmarks popover (R6).
    fn bookmark_toggle_current(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.file_bookmarks.as_ref() else {
            return;
        };
        let words = for_locale(self.workspace.locale());
        let id = dialog.session;
        let source = dialog.source;
        if !self.bookmark_location_valid(id, source, dialog.location.as_ref()) {
            self.close_file_bookmarks(cx);
            self.toast(Tone::Warning, words.host_changed, None, cx);
            return;
        }
        let Some(dialog) = self.file_bookmarks.as_mut() else {
            return;
        };
        let Some(current) = dialog.current.clone() else {
            return;
        };
        dialog.action = None;
        dialog.problem = None;
        let existing = dialog
            .entries
            .iter()
            .find(|entry| entry.path == current)
            .cloned();
        let result = if let Some(existing) = existing {
            dialog.save(self.store.root(), &mut self.files, Some(&existing), None)
        } else {
            let replacement = Bookmark {
                name: default_bookmark_name(&current),
                path: current,
            };
            dialog.save(self.store.root(), &mut self.files, None, Some(replacement))
        };
        if let Err(error) = result {
            dialog.problem = Some(problem(error, words));
        }
        self.field_focus_pending = Some(dialog.focus(cx));
        cx.notify();
    }

    fn bookmark_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(dialog) = self.file_bookmarks.as_ref() else {
            return;
        };
        let words = for_locale(self.workspace.locale());
        let id = dialog.session;
        let source = dialog.source;
        if action != Action::Cancel
            && !self.bookmark_location_valid(id, source, dialog.location.as_ref())
        {
            self.close_file_bookmarks(cx);
            self.toast(Tone::Warning, words.host_changed, None, cx);
            return;
        }
        let Some(dialog) = self.file_bookmarks.as_mut() else {
            return;
        };
        let entry = dialog.entries.get(dialog.cursor).cloned();
        dialog.action = None;
        dialog.problem = None;
        let result = match action {
            Action::Add | Action::Rename => {
                let (name, edit) = if action == Action::Add {
                    let Some(path) = dialog.current.clone() else {
                        return;
                    };
                    (default_bookmark_name(&path), Edit::New(path))
                } else {
                    let Some(entry) = entry else { return };
                    (entry.name.clone(), Edit::Rename(entry))
                };
                dialog.editing = Some(edit);
                dialog
                    .field
                    .update(cx, |field, cx| field.set_text(name, cx));
                Ok(())
            }
            Action::Cancel => {
                dialog.editing = None;
                Ok(())
            }
            Action::Remove => {
                let Some(entry) = entry else { return };
                dialog.save(self.store.root(), &mut self.files, Some(&entry), None)
            }
            Action::Save => {
                let Some(edit) = &dialog.editing else { return };
                let original = match edit {
                    Edit::Rename(entry) => Some(entry.clone()),
                    Edit::New(_) => None,
                };
                let replacement = Bookmark {
                    path: edit.path().into(),
                    name: dialog.field.read(cx).text().trim().to_owned(),
                };
                dialog.save(
                    self.store.root(),
                    &mut self.files,
                    original.as_ref(),
                    Some(replacement),
                )
            }
            Action::Open => {
                let Some(entry) = entry else { return };
                let check = dialog.location.as_ref().map_or(Ok(()), |location| {
                    Bookmark::load(self.store.root(), location).and_then(|entries| {
                        entries.contains(&entry).then_some(()).ok_or(Error::Changed)
                    })
                });
                if check.is_ok() {
                    if self.files.open_bookmark(id, source, entry.path) {
                        self.close_files_question_for(id, source);
                        self.close_file_bookmarks(cx);
                        self.watch_files(cx);
                        return;
                    }
                    dialog.problem = Some(words.unavailable.into());
                }
                check
            }
        };
        if let Err(error) = result {
            dialog.problem = Some(problem(error, words));
        }
        self.field_focus_pending = Some(dialog.focus(cx));
        dialog.scroll.set_offset(Default::default());
        cx.notify();
    }

    pub(super) fn file_bookmark_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.file_bookmarks.as_mut() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        match key {
            "escape" if dialog.editing.is_some() => self.bookmark_action(Action::Cancel, cx),
            "escape" => self.close_file_bookmarks(cx),
            "tab" => {
                let actions = dialog.actions();
                let index = dialog
                    .action
                    .and_then(|action| actions.iter().position(|a| *a == action))
                    .map_or(0, |i| i + 1);
                let step = if event.keystroke.modifiers.shift {
                    actions.len()
                } else {
                    1
                };
                let next = (index + step) % (actions.len() + 1);
                dialog.action = next.checked_sub(1).map(|i| actions[i]);
                cx.notify();
            }
            "enter" if !event.is_held => {
                let action = dialog.action.unwrap_or_else(|| {
                    if dialog.editing.is_some() {
                        Action::Save
                    } else if dialog.entries.is_empty() {
                        Action::Add
                    } else {
                        Action::Open
                    }
                });
                self.bookmark_action(action, cx);
            }
            "up" | "down" if dialog.editing.is_none() && !dialog.entries.is_empty() => {
                dialog.cursor = if key == "down" {
                    (dialog.cursor + 1).min(dialog.entries.len() - 1)
                } else {
                    dialog.cursor.saturating_sub(1)
                };
                dialog.action = None;
                let anchor = dialog.anchor.clone();
                window.on_next_frame(move |window, cx| anchor.scroll_to(window, cx));
                cx.notify();
            }
            "pageup" | "pagedown" => {
                scroll_by_key(&dialog.scroll, key);
                cx.notify();
            }
            _ => {
                return false;
            }
        }
        true
    }

    /// Renders the non-blocking path-bar inline bookmarks popover beneath the matching
    /// column's breadcrumb bar (R6). Replaces the previous 580px blocking modal.
    pub(super) fn file_bookmarks_popover(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let dialog = self.file_bookmarks.as_ref()?;
        if dialog.session != id || dialog.source != source {
            return None;
        }
        let words = for_locale(self.workspace.locale());
        let metrics = self.metrics();
        let scope = match &dialog.location {
            Some(Location::Local) => words.local_scope,
            Some(_) => words.remote_scope,
            None => words.temporary,
        };
        let current_starred = dialog.current_is_bookmarked();
        let caption = |text: String| {
            div()
                .min_w_0()
                .w_full()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(text)
        };

        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(icons::icon(
                if current_starred {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                metrics.small_icon_size(),
                theme::swatch(if current_starred {
                    palette::ACCENT
                } else {
                    palette::TEXT_SECONDARY
                }),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(words.bookmarks),
            );
        if dialog.editing.is_none() && dialog.current.is_some() {
            header = header.child(
                components::icon_label_button_sized(
                    if current_starred {
                        Icon::StarFilled
                    } else {
                        Icon::Star
                    },
                    if current_starred {
                        words.unstar_current
                    } else {
                        words.star_current
                    },
                    if current_starred {
                        Variant::Secondary
                    } else {
                        Variant::Ghost
                    },
                    components::ButtonSize::Compact,
                    metrics,
                )
                .h(metrics.hit_target())
                .id("bookmarks.star_current")
                .debug_selector(|| "bookmarks.star_current".to_owned())
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.bookmark_toggle_current(cx);
                })),
            );
        }
        header = header.child(
            components::icon_only_button(Icon::Close, metrics)
                .size(metrics.hit_target())
                .id("bookmarks.close")
                .debug_selector(|| "bookmarks.close".to_owned())
                .tooltip(components::tooltip(words.cancel))
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.close_file_bookmarks(cx);
                })),
        );

        let mut popover = div()
            .track_focus(&dialog.focus)
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::TIGHT))
            .bg(theme::swatch(palette::SURFACE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_STRONG))
            .debug_selector(|| "bookmarks.popover".to_owned())
            .child(header)
            .child(caption(scope.into()));

        if let Some(message) = &dialog.problem {
            popover = popover.child(
                caption(message.clone())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(|| "bookmarks.problem".into()),
            );
        }

        if let Some(edit) = &dialog.editing {
            popover = popover
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "bookmarks.name".into())
                        .child(dialog.field.clone()),
                )
                .child(
                    caption(display_path(dialog.source, edit.path()))
                        .font_family(terminal::monospace_family()),
                );
        } else {
            if dialog.entries.is_empty() {
                popover = popover.child(caption(words.empty_bookmarks.into()));
            } else {
                let mut rows = div()
                    .id("bookmarks.list")
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .max_h(metrics.scale(BOOKMARKS_POPOVER_LIST_MAX_H))
                    .overflow_y_scroll()
                    .track_scroll(&dialog.scroll)
                    .gap(metrics.space(spacing::HAIRLINE));
                for (i, entry) in dialog.entries.iter().enumerate() {
                    let selected = dialog.cursor == i;
                    let state = if selected {
                        ControlState::Selected
                    } else {
                        ControlState::Resting
                    };
                    let row_id = format!("bookmarks.row.{i}");
                    let rename_id = format!("bookmarks.row.{i}.rename");
                    let remove_id = format!("bookmarks.row.{i}.remove");
                    rows = rows.child(
                        components::list_row_frame(state, metrics)
                            .id(SharedString::from(row_id.clone()))
                            .debug_selector(move || row_id.clone())
                            .when(selected, |row| {
                                row.anchor_scroll(Some(dialog.anchor.clone()))
                            })
                            .cursor_pointer()
                            .child(icons::icon(
                                Icon::Folder,
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_SECONDARY),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(metrics.medium_weight())
                                            .text_size(metrics.label_size())
                                            .child(entry.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(terminal::monospace_family())
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                            .child(display_path(dialog.source, &entry.path)),
                                    ),
                            )
                            .child(components::RevealedActions::new(
                                format!("bookmarks.row.{i}.actions"),
                                components::ROW_GROUP,
                                components::Attention {
                                    cursor: selected,
                                    ..components::Attention::default()
                                },
                                div()
                                    .flex()
                                    .flex_none()
                                    .child(
                                        components::icon_only_button(Icon::Pencil, metrics)
                                            .size(metrics.hit_target())
                                            .id(SharedString::from(rename_id.clone()))
                                            .debug_selector(move || rename_id.clone())
                                            .tooltip(components::tooltip(words.rename))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(dialog) = &mut view.file_bookmarks {
                                                    dialog.cursor = i;
                                                }
                                                view.bookmark_action(Action::Rename, cx);
                                            })),
                                    )
                                    .child(
                                        components::icon_only_button(Icon::Trash, metrics)
                                            .size(metrics.hit_target())
                                            .id(SharedString::from(remove_id.clone()))
                                            .debug_selector(move || remove_id.clone())
                                            .tooltip(components::tooltip(words.remove))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(dialog) = &mut view.file_bookmarks {
                                                    dialog.cursor = i;
                                                }
                                                view.bookmark_action(Action::Remove, cx);
                                            })),
                                    ),
                            ))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(dialog) = &mut view.file_bookmarks {
                                    dialog.cursor = i;
                                    dialog.action = None;
                                }
                                view.bookmark_action(Action::Open, cx);
                            })),
                    );
                }
                popover = popover.child(rows);
            }
        }

        let mut footer = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .justify_end()
            .gap(metrics.space(spacing::TIGHT))
            .pt(metrics.space(spacing::HAIRLINE))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER));
        for action in dialog.actions() {
            let (id, label) = match action {
                Action::Add => ("bookmarks.add", words.add_directory),
                Action::Rename => ("bookmarks.rename", words.rename),
                Action::Remove => ("bookmarks.remove", words.remove),
                Action::Open => ("bookmarks.open", words.open),
                Action::Save => ("bookmarks.save", words.save),
                Action::Cancel => ("bookmarks.cancel", words.cancel),
            };
            let primary = matches!(action, Action::Save | Action::Open)
                || (action == Action::Add && dialog.entries.is_empty());
            let variant = if primary {
                Variant::Primary
            } else {
                Variant::Secondary
            };
            footer = footer.child(
                components::compact_button(label, variant, metrics)
                    .min_h(metrics.hit_target())
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .when(dialog.action == Some(action), |button| {
                        button
                            .border_1()
                            .border_color(theme::swatch(palette::FOCUS_RING))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| view.bookmark_action(action, cx))),
            );
        }
        Some(popover.child(footer))
    }
}
