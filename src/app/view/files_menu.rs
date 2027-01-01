//! The right-click menu of the file view.
//!
//! On an item it offers what can be done with that item - open a folder, copy a
//! file to the other side or download it elsewhere, rename, copy its path,
//! delete - and on the empty part of a list what can be done in that folder. Every
//! entry runs the same action as the buttons and keys that already exist, so the
//! menu adds a way to reach them, not a second behaviour.

use gpui::prelude::*;
use gpui::{Context, Div, FocusHandle, KeyDownEvent, Pixels, Point, Window, div};

use super::{ShelluneView, overlay_layer};
use crate::app::components;
use crate::app::copy;
use crate::app::files::{self, FileSource, SortKey};
use crate::app::icons::Icon;
use crate::app::theme::{self, Tone, palette, spacing};
use shellune_core::{FileKind, SessionId};

/// What the menu was opened on.
#[derive(Clone, Debug)]
pub(super) struct FilesMenu {
    pub(super) session: SessionId,
    pub(super) source: FileSource,
    /// The item, or `None` for the empty part of the list.
    pub(super) entry: Option<MenuEntry>,
    pub(super) position: Point<Pixels>,
    /// Whether the toolbar's "⋯" opened it: it then names its column and also offers
    /// where the files are drawn.
    pub(super) toolbar: bool,
    /// How far the lines are scrolled where the window is too low for all of them.
    pub(super) scroll: gpui::ScrollHandle,
    /// The command the mark is on, by its selector: a line that comes or goes while the
    /// menu is open cannot slide another command under it. `None` is the first line.
    pub(super) selected: Option<&'static str>,
    /// Focus handle so arrow keys, Enter and Escape drive the open menu.
    pub(super) focus: FocusHandle,
}

#[derive(Clone, Debug)]
pub(super) struct MenuEntry {
    pub(super) name: String,
    pub(super) kind: FileKind,
    pub(super) folder: bool,
}

/// What a line of the menu does.
type Action = Box<dyn Fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>)>;

/// One line of the menu: what it says, its icon, whether it warns, its selector
/// and what it does. `None` draws a separator.
type Line = Option<(&'static str, Icon, bool, &'static str, Action)>;

/// A path of this computer as its own programs write it: the file view keeps
/// Windows drives as `/C:/…`, which is not what Explorer or a shell accepts.
pub(super) fn native_local_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':';
    if drive {
        path[1..].replace('/', "\\")
    } else {
        path.to_owned()
    }
}

impl ShelluneView {
    /// Opens the menu for an item, which also becomes the selected one.
    pub(super) fn open_files_menu(
        &mut self,
        session: SessionId,
        source: FileSource,
        entry: Option<MenuEntry>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_tab_hover();
        self.files.cancel_bookmark(session, source);
        if let Some(entry) = &entry {
            self.files.select(session, source, Some(entry.name.clone()));
        }
        self.files_menu = Some(FilesMenu {
            scroll: gpui::ScrollHandle::new(),
            session,
            source,
            entry,
            position,
            toolbar: false,
            selected: None,
            focus: cx.focus_handle(),
        });
        self.files_menu_focus_pending = true;
        cx.notify();
    }

    /// Opens the toolbar's "⋯" for one column.
    pub(super) fn open_files_toolbar_menu(
        &mut self,
        session: SessionId,
        source: FileSource,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.open_files_menu(session, source, None, position, cx);
        if let Some(menu) = &mut self.files_menu {
            menu.toolbar = true;
        }
    }

    /// Closes the menu; the column it was opened on has the keyboard from the next frame.
    pub(super) fn close_files_menu(&mut self, cx: &mut Context<Self>) {
        self.files_menu_focus_pending = false;
        if let Some(menu) = self.files_menu.take() {
            if self.active == Some(menu.session) && self.files.is_open(menu.session) {
                self.files_panel_focus_pending = Some(menu.source);
            }
            cx.notify();
        }
    }

    /// Closes the menu for a layer about to open over it. The column has the keyboard at
    /// once, so the layer remembers the column rather than a menu that is gone.
    pub(super) fn leave_files_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_files_menu(cx);
        if let Some(source) = self.files_panel_focus_pending.take() {
            window.focus(self.files_panel_focus(source));
        }
    }

    /// The full path of an item, or of the folder shown, as the user would paste it.
    fn files_path_text(
        &self,
        session: SessionId,
        source: FileSource,
        name: Option<&str>,
    ) -> Option<String> {
        let directory = self
            .files
            .browser_in(session, source)?
            .current_directory()?
            .to_owned();
        let path = match name {
            Some(name) => shellune_core::join_path(&directory, name),
            None => directory,
        };
        Some(match source {
            FileSource::Local => native_local_path(&path),
            FileSource::Remote => path,
        })
    }

    fn copy_files_path(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.files_path_text(session, source, name) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
            self.toast(Tone::Positive, copy::ux().toast_path_copied, Some(path), cx);
        }
    }

    /// Attaches an SFTP remote or local text file to the AI chat composer with binary/size
    /// protection and default secret redaction (R4, R5). Never auto-sends.
    pub(crate) fn files_attach_entry_to_ai(
        &mut self,
        session: SessionId,
        source: FileSource,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let Some(path) = self.files_path_text(session, source, Some(name)) else {
            return;
        };
        let size = self
            .files
            .browser_in(session, source)
            .and_then(|b| b.entry(name))
            .and_then(shellune_core::DirEntry::size);
        if size.is_some_and(|size| size > super::ai::AI_FILE_ATTACH_MAX_BYTES) {
            let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
            self.toast(Tone::Warning, wb.ai_file_too_large, Some(path), cx);
            return;
        }
        match source {
            FileSource::Local => {
                let label = self
                    .workspace
                    .session(session)
                    .map(|s| s.title().to_owned());
                self.ai_read_local_file(path.into(), label, cx);
            }
            // A file chosen in the remote browser is the server's version.
            // Never attach an unsaved external-editor draft in its place.
            FileSource::Remote => self.start_remote_ai_file_attach(session, path, cx),
        }
    }

    pub(super) fn attach_file_bytes_to_ai(
        &mut self,
        path: String,
        source: shellune_ai::FileContextSource,
        session_label: Option<String>,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) {
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        match shellune_ai::FileContext::from_bytes(path.clone(), source, session_label, bytes) {
            Ok(file_ctx) => {
                let truncated = file_ctx.truncated;
                let conv_id = self.ai_conversation_id();
                self.ai_sync_composer_draft(&conv_id, cx);
                let chip = shellune_ai::ContextChip::File(file_ctx);
                let updated = self.ai_panel.remove_outdated_file(&chip);
                let pushed = self.ai_panel.push_context_chip_dedup(chip);
                if !pushed {
                    self.toast(
                        Tone::Info,
                        copy::ai_for(self.workspace.locale()).chip_already_attached,
                        None,
                        cx,
                    );
                } else if truncated {
                    self.toast(Tone::Info, wb.ai_file_truncated_notice, Some(path), cx);
                } else if updated {
                    let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
                    self.toast(Tone::Info, ux.attachment_updated, Some(path), cx);
                }
            }
            Err(shellune_ai::FileContextError::BinaryFile { path }) => {
                self.toast(Tone::Warning, wb.ai_file_binary_rejected, Some(path), cx);
            }
            Err(shellune_ai::FileContextError::InvalidPath) => {}
        }
    }

    fn files_menu_lines(&self, menu: &FilesMenu) -> Vec<Line> {
        let strings = self.strings();
        let ux = copy::ux();
        let id = menu.session;
        let source = menu.source;

        let mut lines: Vec<Line> = Vec::new();
        match &menu.entry {
            Some(entry) => {
                let name = entry.name.clone();
                let kind = entry.kind;
                if entry.folder {
                    let open = name.clone();
                    lines.push(Some((
                        ux.files_open,
                        Icon::FolderOpen,
                        false,
                        "files.menu.open",
                        Box::new(move |view, _window, cx| view.files_enter(id, source, &open, cx)),
                    )));
                    let across = name.clone();
                    match source {
                        FileSource::Remote => {
                            let download = name.clone();
                            lines.push(Some((
                                strings.files_to_local,
                                Icon::ChevronLeft,
                                false,
                                "files.menu.to_local",
                                Box::new(move |view, _window, cx| {
                                    let _ = view.files_transfer_folder_named(
                                        id,
                                        FileSource::Remote,
                                        &across,
                                        cx,
                                    );
                                }),
                            )));
                            lines.push(Some((
                                strings.transfers_download,
                                Icon::Download,
                                false,
                                "files.menu.download",
                                Box::new(move |view, _window, cx| {
                                    view.files_ask_download_folder(id, &download, cx)
                                }),
                            )));
                            let cd_name = name.clone();
                            let cd_label =
                                if self.workspace.locale() == crate::app::copy::Locale::Chinese {
                                    "在终端中 cd 至此目录"
                                } else {
                                    "cd here in Terminal"
                                };
                            lines.push(Some((
                                cd_label,
                                Icon::Terminal,
                                false,
                                "files.menu.cd_terminal",
                                Box::new(move |view, _window, cx| {
                                    view.files_cd_to_entry(id, &cd_name, cx);
                                }),
                            )));
                            let send_name = name.clone();
                            let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
                            lines.push(Some((
                                sftp_ux.menu_send_path_terminal,
                                Icon::Terminal,
                                false,
                                "files.menu.send_path_terminal",
                                Box::new(move |view, _window, cx| {
                                    view.files_send_entry_path_to_terminal(id, &send_name, cx);
                                }),
                            )));
                        }
                        FileSource::Local => {
                            let reveal_name = name.clone();
                            lines.push(Some((
                                strings.files_to_remote,
                                Icon::Upload,
                                false,
                                "files.menu.to_remote",
                                Box::new(move |view, _window, cx| {
                                    let _ = view.files_transfer_folder_named(
                                        id,
                                        FileSource::Local,
                                        &across,
                                        cx,
                                    );
                                }),
                            )));
                            lines.push(Some((
                                strings.transfers_reveal,
                                Icon::FolderOpen,
                                false,
                                "files.menu.reveal",
                                Box::new(move |view, _window, cx| {
                                    view.files_reveal_local(id, Some(&reveal_name), cx);
                                }),
                            )));
                        }
                    }
                } else {
                    let across = name.clone();
                    match source {
                        FileSource::Remote => {
                            let zh = self.workspace.locale() == crate::app::copy::Locale::Chinese;
                            let view_name = name.clone();
                            lines.push(Some((
                                if zh { "查看预览" } else { "View / Preview" },
                                Icon::Eye,
                                false,
                                "files.menu.view",
                                Box::new(move |view, _window, cx| {
                                    view.files_open_remote_preview(id, &view_name, cx);
                                }),
                            )));
                            let edit_name = name.clone();
                            lines.push(Some((
                                if zh {
                                    "外部编辑器打开"
                                } else {
                                    "Edit Externally"
                                },
                                Icon::Pencil,
                                false,
                                "files.menu.edit_external",
                                Box::new(move |view, _window, cx| {
                                    view.files_open_remote_external_edit(id, &edit_name, cx);
                                }),
                            )));
                            let download = name.clone();
                            lines.push(Some((
                                strings.files_to_local,
                                Icon::ChevronLeft,
                                false,
                                "files.menu.to_local",
                                Box::new(move |view, _window, cx| {
                                    let _ = view.files_transfer_named(
                                        id,
                                        FileSource::Remote,
                                        &across,
                                        cx,
                                    );
                                }),
                            )));
                            lines.push(Some((
                                strings.transfers_download,
                                Icon::Download,
                                false,
                                "files.menu.download",
                                Box::new(move |view, _window, cx| {
                                    view.files_ask_download(id, Some(&download), cx)
                                }),
                            )));
                            let send_name = name.clone();
                            let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
                            lines.push(Some((
                                sftp_ux.menu_send_path_terminal,
                                Icon::Terminal,
                                false,
                                "files.menu.send_path_terminal",
                                Box::new(move |view, _window, cx| {
                                    view.files_send_entry_path_to_terminal(id, &send_name, cx);
                                }),
                            )));
                            if self.ai_enabled {
                                let attach_name = name.clone();
                                let wb =
                                    copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                                lines.push(Some((
                                    wb.sftp_attach_to_ai,
                                    Icon::Sparkle,
                                    false,
                                    "files.menu.attach_ai",
                                    Box::new(move |view, _window, cx| {
                                        view.files_attach_entry_to_ai(
                                            id,
                                            FileSource::Remote,
                                            &attach_name,
                                            cx,
                                        );
                                    }),
                                )));
                            }
                        }
                        FileSource::Local => {
                            let zh = self.workspace.locale() == crate::app::copy::Locale::Chinese;
                            let view_name = name.clone();
                            lines.push(Some((
                                if zh { "查看预览" } else { "View / Preview" },
                                Icon::Eye,
                                false,
                                "files.menu.view",
                                Box::new(move |view, _window, cx| {
                                    view.files_open_local_preview(id, &view_name, cx);
                                }),
                            )));
                            let edit_name = name.clone();
                            lines.push(Some((
                                if zh {
                                    "外部编辑器打开"
                                } else {
                                    "Edit Externally"
                                },
                                Icon::Pencil,
                                false,
                                "files.menu.edit_external",
                                Box::new(move |view, _window, cx| {
                                    view.files_open_local_external_edit(id, &edit_name, cx);
                                }),
                            )));
                            let reveal_name = name.clone();
                            lines.push(Some((
                                strings.files_to_remote,
                                Icon::Upload,
                                false,
                                "files.menu.to_remote",
                                Box::new(move |view, _window, cx| {
                                    let _ = view.files_transfer_named(
                                        id,
                                        FileSource::Local,
                                        &across,
                                        cx,
                                    );
                                }),
                            )));
                            lines.push(Some((
                                strings.transfers_reveal,
                                Icon::FolderOpen,
                                false,
                                "files.menu.reveal",
                                Box::new(move |view, _window, cx| {
                                    view.files_reveal_local(id, Some(&reveal_name), cx);
                                }),
                            )));
                            if self.ai_enabled {
                                let attach_name = name.clone();
                                let wb =
                                    copy::workbench_ux::workbench_ux_for(self.workspace.locale());
                                lines.push(Some((
                                    wb.sftp_attach_to_ai,
                                    Icon::Sparkle,
                                    false,
                                    "files.menu.attach_ai",
                                    Box::new(move |view, _window, cx| {
                                        view.files_attach_entry_to_ai(
                                            id,
                                            FileSource::Local,
                                            &attach_name,
                                            cx,
                                        );
                                    }),
                                )));
                            }
                        }
                    }
                }
                lines.push(None);
                let rename = name.clone();
                lines.push(Some((
                    strings.files_rename,
                    Icon::Pencil,
                    false,
                    "files.menu.rename",
                    Box::new(move |view, _window, cx| {
                        view.files_ask_rename(id, source, &rename, cx)
                    }),
                )));
                let chmod = name.clone();
                let in_batch = self.files_row_in_batch(id, source, &name);
                lines.push(Some((
                    if in_batch {
                        strings.files_chmod_marked
                    } else {
                        strings.files_chmod
                    },
                    Icon::Lock,
                    false,
                    "files.menu.chmod",
                    Box::new(move |view, _window, cx| {
                        if in_batch {
                            view.files_ask_chmod_marked(id, source, cx);
                        } else {
                            view.files_ask_chmod(id, source, &chmod, cx);
                        }
                    }),
                )));
                let copied = name.clone();
                lines.push(Some((
                    ux.files_copy_path,
                    Icon::Copy,
                    false,
                    "files.menu.copy_path",
                    Box::new(move |view, _window, cx| {
                        view.copy_files_path(id, source, Some(&copied), cx)
                    }),
                )));
                lines.push(None);
                // A row the user marked is part of a batch, and deleting it must cover
                // what the marks say rather than one row of them (R14). The Delete key
                // asks the same question of the same row, so both entry points cover
                // the same entries.
                if self.files_row_in_batch(id, source, &name) {
                    lines.push(Some((
                        strings.files_delete_marked,
                        Icon::Trash,
                        true,
                        "files.menu.delete",
                        Box::new(move |view, _window, cx| {
                            view.files_ask_delete_marked(id, source, cx)
                        }),
                    )));
                } else {
                    lines.push(Some((
                        strings.files_delete,
                        Icon::Trash,
                        true,
                        "files.menu.delete",
                        Box::new(move |view, _window, cx| {
                            view.files_ask_delete(id, source, &name, kind, cx)
                        }),
                    )));
                }
            }
            None => {
                self.files_folder_lines(menu.session, menu.source, menu.toolbar, &mut lines);
            }
        }
        lines
    }

    /// What can be done in the folder on screen. The empty part of a list and the
    /// toolbar's "⋯" share it; "⋯" adds how the panel is laid out.
    /// The fixed selector of one recent-directory line; its label is the path itself,
    /// read when the menu draws so the menu stays a plain list of static actions.
    fn recent_menu_index(selector: &str) -> Option<usize> {
        selector.strip_prefix("files.menu.recent.")?.parse().ok()
    }

    fn files_folder_lines(
        &self,
        id: SessionId,
        source: FileSource,
        toolbar: bool,
        lines: &mut Vec<Line>,
    ) {
        let strings = self.strings();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let zh = locale == crate::app::copy::Locale::Chinese;
        let words = copy::sftp_ux::sftp_ux_for(locale);
        let search = copy::file_search::for_locale(locale);
        let remote = source == FileSource::Remote;
        let unavailable = remote && self.files_failed_for_want_of_sftp(id);
        let listed = self
            .files
            .browser_in(id, source)
            .is_some_and(|browser| browser.state().listing().is_some());
        let push = |lines: &mut Vec<Line>, label, icon, selector, action: Action| {
            lines.push(Some((label, icon, false, selector, action)));
        };
        if listed {
            push(
                lines,
                words.new_file,
                Icon::File,
                "files.menu.new_file",
                Box::new(move |view, _window, cx| view.files_new_file(id, source, cx)),
            );
            push(
                lines,
                strings.files_new,
                Icon::FolderPlus,
                "files.menu.new",
                Box::new(move |view, _window, cx| view.files_new(id, source, cx)),
            );
        }
        // The toolbar already draws upload, refresh, and a failed column's download.
        if remote && !toolbar {
            push(
                lines,
                strings.transfers_upload,
                Icon::Upload,
                "files.menu.upload",
                Box::new(move |view, _window, cx| view.files_ask_upload(id, cx)),
            );
        }
        if !lines.is_empty() {
            lines.push(None);
        }
        if !unavailable {
            push(
                lines,
                ux.files_go_to_path,
                Icon::ArrowRight,
                "files.menu.goto",
                Box::new(move |view, _window, cx| view.files_ask_goto(id, source, cx)),
            );
            push(
                lines,
                search.bookmarks_hint,
                Icon::Star,
                "files.menu.bookmarks",
                Box::new(move |view, _window, cx| view.show_file_bookmarks(id, source, cx)),
            );
        }
        if listed {
            if remote {
                push(
                    lines,
                    search.title,
                    Icon::Search,
                    "files.menu.search",
                    Box::new(move |view, window, cx| view.prepare_file_search(id, window, cx)),
                );
            }
            let hidden_shown = self.files.show_hidden(id, source);
            push(
                lines,
                if hidden_shown {
                    ux.files_hide_hidden
                } else {
                    ux.files_show_hidden
                },
                if hidden_shown {
                    Icon::EyeOff
                } else {
                    Icon::Eye
                },
                "files.menu.hidden",
                Box::new(move |view, _window, cx| {
                    view.files.toggle_show_hidden(id, source);
                    view.persist_preferences();
                    cx.notify();
                }),
            );
            if !self.files.rows(id, source).is_empty() {
                push(
                    lines,
                    strings.files_mark_all,
                    Icon::Check,
                    "files.menu.mark_all",
                    Box::new(move |view, _window, cx| {
                        view.files.mark_all(id, source, true);
                        cx.notify();
                    }),
                );
            }
        }
        if !toolbar {
            push(
                lines,
                strings.files_refresh,
                Icon::Refresh,
                "files.menu.refresh",
                Box::new(move |view, _window, cx| view.files_refresh(id, source, cx)),
            );
        }
        if listed {
            lines.push(None);
            push(
                lines,
                ux.files_copy_path,
                Icon::Copy,
                "files.menu.copy_path",
                Box::new(move |view, _window, cx| view.copy_files_path(id, source, None, cx)),
            );
            if remote {
                push(
                    lines,
                    if zh {
                        "在终端中 cd 至当前目录"
                    } else {
                        "cd here in Terminal"
                    },
                    Icon::Terminal,
                    "files.menu.cd_terminal",
                    Box::new(move |view, _window, cx| view.files_cd_in_terminal(id, None, cx)),
                );
                push(
                    lines,
                    words.menu_send_path_terminal,
                    Icon::Terminal,
                    "files.menu.send_path_terminal",
                    Box::new(move |view, _window, cx| {
                        view.files_send_path_to_terminal(id, None, cx);
                    }),
                );
            } else {
                push(
                    lines,
                    strings.transfers_reveal,
                    Icon::FolderOpen,
                    "files.menu.reveal",
                    Box::new(move |view, _window, cx| view.files_reveal_local(id, None, cx)),
                );
            }
        }
        if toolbar && listed && self.files_bar.head_folded.get() {
            // The head of the columns, which sorts them, has no room.
            lines.push(None);
            for (label, key, selector) in [
                (words.sort_name, SortKey::Name, "files.menu.sort.name"),
                (
                    words.sort_permissions,
                    SortKey::Permissions,
                    "files.menu.sort.permissions",
                ),
                (words.sort_owner, SortKey::Owner, "files.menu.sort.owner"),
                (words.sort_group, SortKey::Group, "files.menu.sort.group"),
                (words.sort_size, SortKey::Size, "files.menu.sort.size"),
                (
                    words.sort_modified,
                    SortKey::Modified,
                    "files.menu.sort.modified",
                ),
            ] {
                push(
                    lines,
                    label,
                    Icon::Rows,
                    selector,
                    Box::new(move |view, _window, cx| view.files_sort(id, source, key, cx)),
                );
            }
        }
        if listed {
            // The optional metadata columns: each choice is remembered on this computer.
            lines.push(None);
            for (column, shown, show_label, hide_label, selector) in [
                (
                    files::columns::FileListColumn::Permissions,
                    self.files_permissions_shown(source),
                    words.show_permissions_column,
                    words.hide_permissions_column,
                    "files.menu.columns.permissions",
                ),
                (
                    files::columns::FileListColumn::Owner,
                    self.files_owner_shown(source),
                    words.show_owner_column,
                    words.hide_owner_column,
                    "files.menu.columns.owner",
                ),
                (
                    files::columns::FileListColumn::Group,
                    self.files_group_shown(source),
                    words.show_group_column,
                    words.hide_group_column,
                    "files.menu.columns.group",
                ),
            ] {
                push(
                    lines,
                    if shown { hide_label } else { show_label },
                    Icon::Eye,
                    selector,
                    Box::new(move |view, _window, cx| view.files_toggle_column(source, column, cx)),
                );
            }
        }
        if toolbar {
            self.files_layout_lines(id, lines);
        }
        // Directory history and recent folders (R4). They stay at the end so the
        // existing commands above keep their places in a short menu.
        if self.files.can_back_in(id, source) || self.files.can_forward_in(id, source) {
            lines.push(None);
        }
        if self.files.can_back_in(id, source) {
            push(
                lines,
                words.back,
                Icon::ChevronLeft,
                "files.menu.back",
                Box::new(move |view, _window, cx| view.files_back(id, source, cx)),
            );
        }
        if self.files.can_forward_in(id, source) {
            push(
                lines,
                words.forward,
                Icon::ChevronRight,
                "files.menu.forward",
                Box::new(move |view, _window, cx| view.files_forward(id, source, cx)),
            );
        }
        const RECENT_SELECTORS: [&str; 8] = [
            "files.menu.recent.0",
            "files.menu.recent.1",
            "files.menu.recent.2",
            "files.menu.recent.3",
            "files.menu.recent.4",
            "files.menu.recent.5",
            "files.menu.recent.6",
            "files.menu.recent.7",
        ];
        for (index, path) in self.files.recent_in(id, source).into_iter().enumerate() {
            let Some(selector) = RECENT_SELECTORS.get(index).copied() else {
                break;
            };
            let target = path.clone();
            push(
                lines,
                words.recent,
                Icon::Clock,
                selector,
                Box::new(move |view, _window, cx| {
                    view.files_open_recent(id, source, &target, cx);
                }),
            );
        }
    }

    /// One or two columns and where the panel stands. The toolbar never draws these, so
    /// they are here at every width; Close is here when the toolbar had no room for it.
    fn files_layout_lines(&self, id: SessionId, lines: &mut Vec<Line>) {
        let strings = self.strings();
        let words = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
        let fit = self.files_bar.fit.get();
        let columns: (&'static str, Icon, &'static str, Action) = if self.files_side_by_side() {
            (
                words.single_hint,
                Icon::Folder,
                "files.menu.single",
                Box::new(|view, _window, cx| view.toggle_files_dual_pane(cx)),
            )
        } else {
            (
                words.dual_hint,
                Icon::SplitRight,
                "files.menu.dual",
                Box::new(|view, _window, cx| view.toggle_files_dual_pane(cx)),
            )
        };
        let (dock_label, dock_icon) = if self.files_hosted_in_bottom_drawer() {
            (words.dock_to_right, Icon::SplitRight)
        } else {
            (words.dock_to_bottom, Icon::SplitDown)
        };
        let mut layout: Vec<(&'static str, Icon, &'static str, Action)> = vec![
            columns,
            (
                dock_label,
                dock_icon,
                "files.menu.dock",
                Box::new(|view, _window, cx| view.toggle_files_dock_placement(cx)),
            ),
        ];
        if self.right_dock_can_change_layout() {
            layout.push((
                words.dock_layout,
                Icon::Layers,
                "files.menu.dock_layout",
                Box::new(|view, _window, cx| {
                    let available = (view.viewport_width - view.workbench_left_inline_width())
                        .max(gpui::px(0.0));
                    let metrics = view.metrics();
                    view.right_dock
                        .cycle_layout(available, view.viewport_height, metrics);
                    // With one tool on screen at a time, the one asked from stays.
                    view.right_dock
                        .focus(crate::app::workbench::DockTool::Files);
                    cx.notify();
                }),
            ));
        }
        if self.files_dock_capable() {
            let (label, icon) = if self.files_focused() {
                (strings.files_mode_dock, Icon::Terminal)
            } else {
                (strings.files_mode_focus, Icon::Focus)
            };
            layout.push((
                label,
                icon,
                "files.menu.focus",
                Box::new(|view, _window, cx| view.files_toggle_focus(cx)),
            ));
        }
        if fit.close_folded {
            layout.push((
                words.close_panel,
                Icon::Close,
                "files.menu.close",
                Box::new(move |view, window, cx| view.files_bar_close(id, window, cx)),
            ));
        }
        if !lines.is_empty() {
            lines.push(None);
        }
        lines.extend(
            layout.into_iter().map(|(label, icon, selector, action)| {
                Some((label, icon, false, selector, action))
            }),
        );
    }

    /// Runs a line of the menu. The column takes the keyboard back first, so an action
    /// that opens a field or gives the keys to the terminal has the last word.
    fn run_files_menu_line(
        &mut self,
        source: FileSource,
        action: &Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_files_menu(window, cx);
        window.focus(self.files_panel_focus(source));
        action(self, window, cx);
        cx.notify();
    }

    pub(super) fn files_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.files_menu.clone() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let actions: Vec<(&'static str, Action)> = self
            .files_menu_lines(&menu)
            .into_iter()
            .flatten()
            .map(|(_, _, _, selector, action)| (selector, action))
            .collect();
        let count = actions.len();
        if count == 0 {
            return false;
        }
        // `None` when the marked command is no longer offered.
        let at = menu.selected.map_or(Some(0), |marked| {
            actions.iter().position(|(selector, _)| *selector == marked)
        });
        let next = match key {
            "down" if !modifiers.modified() => at.map_or(0, |at| (at + 1) % count),
            "up" if !modifiers.modified() => at.map_or(count - 1, |at| (at + count - 1) % count),
            "tab" if !modifiers.control && !modifiers.alt && !modifiers.platform => {
                if modifiers.shift {
                    at.map_or(count - 1, |at| (at + count - 1) % count)
                } else {
                    at.map_or(0, |at| (at + 1) % count)
                }
            }
            "home" if !modifiers.modified() => 0,
            "end" if !modifiers.modified() => count - 1,
            "enter" | "space" if !modifiers.modified() => {
                match at {
                    Some(at) => self.run_files_menu_line(menu.source, &actions[at].1, window, cx),
                    None => self.close_files_menu(cx),
                }
                return true;
            }
            "escape" => {
                self.close_files_menu(cx);
                return true;
            }
            _ => return false,
        };
        // The dividers and the name of the column take places in the scrolled list too.
        let row = self
            .files_menu_lines(&menu)
            .iter()
            .position(|line| line.as_ref().is_some_and(|line| line.3 == actions[next].0));
        if let Some(row) = row {
            let named = menu.toolbar && self.files_side_by_side();
            menu.scroll.scroll_to_item(row + usize::from(named));
        }
        if let Some(active) = &mut self.files_menu {
            active.selected = Some(actions[next].0);
        }
        cx.notify();
        true
    }

    /// The line the keyboard is on.
    #[cfg(test)]
    pub(in crate::app) fn files_menu_selected_for_test(&self) -> Option<&'static str> {
        self.files_menu.as_ref()?.selected
    }

    /// The menu, when one is open.
    pub(super) fn files_menu_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let menu = self.files_menu.clone()?;
        let metrics = self.metrics();
        let viewport = window.viewport_size();
        let lines = self.files_menu_lines(&menu);
        let selected = menu
            .selected
            .or_else(|| lines.iter().flatten().next().map(|line| line.3));

        // The shared menu card and entries: the file view's menu is the same object as
        // the tab's and the terminal's (R6).
        let mut list = components::menu_card("files.menu", metrics)
            .id("files.menu")
            .max_h(viewport.height - metrics.scale(spacing::TIGHT) * 2.0)
            .overflow_y_scroll()
            .track_scroll(&menu.scroll)
            .track_focus(&menu.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.files_menu_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }));
        // With both columns on screen the shared "⋯" says which one it acts on.
        if menu.toolbar
            && self.files_side_by_side()
            && let Some(browser) = self.files.browser_in(menu.session, menu.source)
        {
            let name = match menu.source {
                FileSource::Local => copy::ux().files_this_computer.to_owned(),
                FileSource::Remote => browser.host().to_owned(),
            };
            list = list.child(
                div()
                    .debug_selector(|| "files.menu.source".to_owned())
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HAIRLINE))
                    .truncate()
                    .child(components::section_label(name, metrics)),
            );
        }
        let source = menu.source;
        for line in lines {
            let Some((label, icon, danger, selector, action)) = line else {
                list = list.child(components::menu_divider(metrics));
                continue;
            };
            let is_selected = selected == Some(selector);
            let shown: gpui::SharedString =
                match Self::recent_menu_index(selector).and_then(|index| {
                    self.files
                        .recent_in(menu.session, source)
                        .get(index)
                        .map(|path| crate::app::files::display_path(source, path))
                }) {
                    Some(path) => gpui::SharedString::from(path),
                    None => gpui::SharedString::from(label),
                };
            // The arrow the head of the columns has beside the key they are sorted by.
            let arrow = match selector {
                "files.menu.sort.name" => Some(SortKey::Name),
                "files.menu.sort.permissions" => Some(SortKey::Permissions),
                "files.menu.sort.owner" => Some(SortKey::Owner),
                "files.menu.sort.group" => Some(SortKey::Group),
                "files.menu.sort.size" => Some(SortKey::Size),
                "files.menu.sort.modified" => Some(SortKey::Modified),
                _ => None,
            }
            .and_then(|key| self.files_sort_arrow(menu.session, source, key));
            list = list.child(
                components::menu_entry(shown, selector, Some(icon), true, danger, metrics)
                    .flex_none()
                    .when(is_selected, |el| {
                        el.bg(theme::swatch(palette::SURFACE_HOVER))
                    })
                    .when_some(arrow, |el, arrow| {
                        el.child(components::menu_shortcut(arrow, metrics).debug_selector(
                            move || {
                                let way = if arrow == "↑" {
                                    "ascending"
                                } else {
                                    "descending"
                                };
                                format!("{selector}.{way}")
                            },
                        ))
                    })
                    .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                        if *hovered
                            && let Some(active) = &mut view.files_menu
                            && active.selected != Some(selector)
                        {
                            active.selected = Some(selector);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |view, _event, window, cx| {
                        view.run_files_menu_line(source, &action, window, cx);
                    })),
            );
        }

        Some(
            overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("files.menu.backdrop")
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_any_mouse_down(cx.listener(|view, _event, _window, cx| {
                                view.close_files_menu(cx);
                            })),
                    )
                    .child(
                        gpui::anchored()
                            .position(menu.position)
                            .snap_to_window_with_margin(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .occlude()
                                    .child(components::menu_enter(list, "files.menu.enter")),
                            ),
                    ),
            ),
        )
    }

    /// The right-click handler of the empty part of a list.
    pub(super) fn files_blank_menu_listener(
        &self,
        id: SessionId,
        source: FileSource,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        cx.listener(move |view, event: &gpui::MouseDownEvent, _window, cx| {
            view.open_files_menu(id, source, None, event.position, cx);
        })
    }
}
