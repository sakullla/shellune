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
use crate::app::files::FileSource;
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
    /// Index among actionable (non-divider) menu lines currently highlighted by keyboard.
    pub(super) selected: usize,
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
type Action = Box<dyn Fn(&mut ShelluneView, &mut Context<ShelluneView>)>;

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
        self.files.cancel_bookmark(session, source);
        if let Some(entry) = &entry {
            self.files.select(session, source, Some(entry.name.clone()));
        }
        self.files_menu = Some(FilesMenu {
            session,
            source,
            entry,
            position,
            selected: 0,
            focus: cx.focus_handle(),
        });
        self.files_menu_focus_pending = true;
        cx.notify();
    }

    pub(super) fn close_files_menu(&mut self, cx: &mut Context<Self>) {
        self.files_menu_focus_pending = false;
        if self.files_menu.take().is_some() {
            cx.notify();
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
        const AI_ATTACH_MAX_BYTES: u64 = 256 * 1024;
        if !self.ai_enabled {
            return;
        }
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        let Some(display_path) = self.files_path_text(session, source, Some(name)) else {
            return;
        };
        let session_label = self
            .workspace
            .session(session)
            .map(|s| s.title().to_owned());
        match source {
            FileSource::Local => {
                use std::io::Read as _;
                let path = std::path::PathBuf::from(&display_path);
                let meta_size = std::fs::metadata(&path).map(|m| m.len()).ok();
                if let Some(size) = meta_size
                    && size > AI_ATTACH_MAX_BYTES
                {
                    self.toast(Tone::Warning, wb.ai_file_too_large, Some(display_path), cx);
                    return;
                }
                let read_res = std::fs::File::open(&path).and_then(|file| {
                    let mut bytes = Vec::new();
                    file.take(AI_ATTACH_MAX_BYTES + 1).read_to_end(&mut bytes)?;
                    Ok(bytes)
                });
                match read_res {
                    Ok(bytes) => {
                        if bytes.len() as u64 > AI_ATTACH_MAX_BYTES {
                            self.toast(Tone::Warning, wb.ai_file_too_large, Some(display_path), cx);
                            return;
                        }
                        self.attach_file_bytes_to_ai(
                            display_path,
                            shellune_ai::FileContextSource::Local,
                            session_label,
                            &bytes,
                            cx,
                        );
                    }
                    Err(error) => {
                        self.toast(
                            Tone::Danger,
                            self.strings().failed_title,
                            Some(error.to_string()),
                            cx,
                        );
                    }
                }
            }
            FileSource::Remote => {
                // Fast path: reuse an already-downloaded preview temp file if present.
                let cached_temp = self
                    .active_remote_edits
                    .iter()
                    .find(|e| {
                        e.session == session
                            && !e.is_local
                            && e.remote_path == display_path
                            && !e.local_temp_path.as_os_str().is_empty()
                            && e.local_temp_path.exists()
                    })
                    .map(|e| e.local_temp_path.clone());
                if let Some(temp_path) = cached_temp
                    && let Ok(bytes) = std::fs::read(&temp_path)
                {
                    self.attach_file_bytes_to_ai(
                        display_path,
                        shellune_ai::FileContextSource::Sftp,
                        session_label,
                        &bytes,
                        cx,
                    );
                    return;
                }
                if let Some(size) = self
                    .files
                    .browser_in(session, FileSource::Remote)
                    .and_then(|browser| browser.entry(name))
                    .and_then(shellune_core::DirEntry::size)
                    && size > AI_ATTACH_MAX_BYTES
                {
                    self.toast(Tone::Warning, wb.ai_file_too_large, Some(display_path), cx);
                    return;
                }
                self.start_remote_ai_file_attach(session, display_path, AI_ATTACH_MAX_BYTES, cx);
            }
        }
    }

    /// Validates, redacts, and attaches file bytes as a `ContextChip::File` and opens the AI
    /// panel in the right dock without closing SFTP or auto-sending (R4, R5).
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
                let pushed = self
                    .ai_panel
                    .push_context_chip_dedup(shellune_ai::ContextChip::File(file_ctx));
                if !pushed {
                    self.toast(
                        Tone::Info,
                        copy::ai_for(self.workspace.locale()).chip_already_attached,
                        None,
                        cx,
                    );
                } else if truncated {
                    self.toast(Tone::Info, wb.ai_file_truncated_notice, Some(path), cx);
                }
                self.open_ai_panel(cx);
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
                        Box::new(move |view, cx| view.files_enter(id, source, &open, cx)),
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
                                    view.files_open_remote_external_edit(id, &edit_name, cx);
                                }),
                            )));
                            let download = name.clone();
                            lines.push(Some((
                                strings.files_to_local,
                                Icon::ChevronLeft,
                                false,
                                "files.menu.to_local",
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                    Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
                                    view.files_open_local_external_edit(id, &edit_name, cx);
                                }),
                            )));
                            let reveal_name = name.clone();
                            lines.push(Some((
                                strings.files_to_remote,
                                Icon::Upload,
                                false,
                                "files.menu.to_remote",
                                Box::new(move |view, cx| {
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
                                Box::new(move |view, cx| {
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
                                    Box::new(move |view, cx| {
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
                    Box::new(move |view, cx| view.files_ask_rename(id, source, &rename, cx)),
                )));
                if source == FileSource::Remote {
                    let chmod = name.clone();
                    lines.push(Some((
                        strings.files_chmod,
                        Icon::Lock,
                        false,
                        "files.menu.chmod",
                        Box::new(move |view, cx| view.files_ask_chmod(id, source, &chmod, cx)),
                    )));
                }
                let copied = name.clone();
                lines.push(Some((
                    ux.files_copy_path,
                    Icon::Copy,
                    false,
                    "files.menu.copy_path",
                    Box::new(move |view, cx| view.copy_files_path(id, source, Some(&copied), cx)),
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
                        Box::new(move |view, cx| view.files_ask_delete_marked(id, source, cx)),
                    )));
                } else {
                    lines.push(Some((
                        strings.files_delete,
                        Icon::Trash,
                        true,
                        "files.menu.delete",
                        Box::new(move |view, cx| {
                            view.files_ask_delete(id, source, &name, kind, cx)
                        }),
                    )));
                }
            }
            None => {
                let zh = self.workspace.locale() == crate::app::copy::Locale::Chinese;
                lines.push(Some((
                    if zh { "新建文件" } else { "New File" },
                    Icon::File,
                    false,
                    "files.menu.new_file",
                    Box::new(move |view, cx| view.files_new_file(id, source, cx)),
                )));
                lines.push(Some((
                    strings.files_new,
                    Icon::FolderPlus,
                    false,
                    "files.menu.new",
                    Box::new(move |view, cx| view.files_new(id, source, cx)),
                )));
                if source == FileSource::Remote {
                    lines.push(Some((
                        if zh {
                            "在终端中 cd 至当前目录"
                        } else {
                            "cd here in Terminal"
                        },
                        Icon::Terminal,
                        false,
                        "files.menu.cd_terminal",
                        Box::new(move |view, cx| view.files_cd_in_terminal(id, None, cx)),
                    )));
                    let sftp_ux = copy::sftp_ux::sftp_ux_for(self.workspace.locale());
                    lines.push(Some((
                        sftp_ux.menu_send_path_terminal,
                        Icon::Terminal,
                        false,
                        "files.menu.send_path_terminal",
                        Box::new(move |view, cx| view.files_send_path_to_terminal(id, None, cx)),
                    )));
                    lines.push(Some((
                        strings.transfers_upload,
                        Icon::Upload,
                        false,
                        "files.menu.upload",
                        Box::new(move |view, cx| view.files_ask_upload(id, cx)),
                    )));
                } else {
                    lines.push(Some((
                        strings.transfers_reveal,
                        Icon::FolderOpen,
                        false,
                        "files.menu.reveal",
                        Box::new(move |view, cx| view.files_reveal_local(id, None, cx)),
                    )));
                }
                lines.push(Some((
                    strings.files_refresh,
                    Icon::Refresh,
                    false,
                    "files.menu.refresh",
                    Box::new(move |view, cx| view.files_refresh(id, source, cx)),
                )));
                lines.push(None);
                lines.push(Some((
                    ux.files_copy_path,
                    Icon::Copy,
                    false,
                    "files.menu.copy_path",
                    Box::new(move |view, cx| view.copy_files_path(id, source, None, cx)),
                )));
            }
        }
        lines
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
        let lines = self.files_menu_lines(&menu);
        let actions: Vec<Action> = lines
            .into_iter()
            .filter_map(|line| line.map(|(_, _, _, _, action)| action))
            .collect();
        let count = actions.len();
        if count == 0 {
            return false;
        }
        let step = |current: usize, delta: isize| -> usize {
            ((current as isize + delta).rem_euclid(count as isize)) as usize
        };
        match key {
            "down" if !modifiers.modified() => {
                if let Some(active) = &mut self.files_menu {
                    active.selected = step(active.selected.min(count - 1), 1);
                }
                cx.notify();
                true
            }
            "up" if !modifiers.modified() => {
                if let Some(active) = &mut self.files_menu {
                    active.selected = step(active.selected.min(count - 1), -1);
                }
                cx.notify();
                true
            }
            "tab" if !modifiers.control && !modifiers.alt && !modifiers.platform => {
                let delta = if modifiers.shift { -1 } else { 1 };
                if let Some(active) = &mut self.files_menu {
                    active.selected = step(active.selected.min(count - 1), delta);
                }
                cx.notify();
                true
            }
            "home" if !modifiers.modified() => {
                if let Some(active) = &mut self.files_menu {
                    active.selected = 0;
                }
                cx.notify();
                true
            }
            "end" if !modifiers.modified() => {
                if let Some(active) = &mut self.files_menu {
                    active.selected = count - 1;
                }
                cx.notify();
                true
            }
            "enter" | "space" if !modifiers.modified() => {
                let index = menu.selected.min(count - 1);
                let source = menu.source;
                self.files_menu = None;
                self.files_menu_focus_pending = false;
                actions[index](self, cx);
                if self.files_dialog.is_none() {
                    let focus = self.files_panel_focus(source).clone();
                    window.focus(&focus);
                }
                cx.notify();
                true
            }
            "escape" => {
                let source = menu.source;
                self.close_files_menu(cx);
                let focus = self.files_panel_focus(source).clone();
                window.focus(&focus);
                true
            }
            _ => false,
        }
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
        let action_count = lines.iter().filter(|line| line.is_some()).count();
        let selected = if action_count == 0 {
            0
        } else {
            menu.selected.min(action_count - 1)
        };

        // The shared menu card and entries: the file view's menu is the same object as
        // the tab's and the terminal's (R6).
        let mut list = components::menu_card("files.menu", metrics)
            .track_focus(&menu.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.files_menu_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }));
        let mut action_index = 0usize;
        for line in lines {
            let Some((label, icon, danger, selector, action)) = line else {
                list = list.child(components::menu_divider(metrics));
                continue;
            };
            let current = action_index;
            action_index += 1;
            let is_selected = current == selected;
            list = list.child(
                components::menu_entry(label, selector, Some(icon), true, danger, metrics)
                    .when(is_selected, |el| {
                        el.bg(theme::swatch(palette::SURFACE_HOVER))
                    })
                    .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                        if *hovered
                            && let Some(active) = &mut view.files_menu
                            && active.selected != current
                        {
                            active.selected = current;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.files_menu = None;
                        view.files_menu_focus_pending = false;
                        action(view, cx);
                        cx.notify();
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

#[cfg(test)]
mod tests {
    use super::native_local_path;

    #[test]
    fn a_windows_drive_path_is_written_the_windows_way() {
        assert_eq!(
            native_local_path("/C:/Users/me/a b.txt"),
            "C:\\Users\\me\\a b.txt"
        );
        assert_eq!(native_local_path("/home/me"), "/home/me");
        assert_eq!(native_local_path("/"), "/");
    }
}
