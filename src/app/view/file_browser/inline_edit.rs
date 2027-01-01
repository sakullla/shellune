//! SFTP built-in syntax-highlighted light viewer and quick inline editor (R7).
//!
//! Pairs T3's `files::preview` primitives (`prepare_highlighted_preview`, `LineEnding`,
//! `INLINE_EDIT_MAX_BYTES`, `InlineEditDocument`, `InlineEditDiff`) with GPUI's
//! multi-line `TextArea` (search, undo/redo, monospace editing) and reuses
//! `FileOpRequest::UploadFromTemp` for permission-preserving saves and remote
//! `mtime`/size conflict interception.

use super::*;
use crate::app::text_area::{FindOptions, TextArea};
use crate::app::text_field::TextField;

/// Maximum height of the inline editor text area and diff body, in logical pixels before zoom.
const INLINE_EDITOR_HEIGHT: f32 = 240.0;
/// Width of the old/new line-number gutter in the inline diff view, in logical pixels before zoom.
const DIFF_GUTTER_WIDTH: f32 = 34.0;
/// Width of the in-file find input inside the inline editor bar, in logical pixels before zoom.
const INLINE_FIND_WIDTH: f32 = 200.0;
/// Width of the go-to-line input inside the inline editor bar, in logical pixels before zoom.
const INLINE_GOTO_WIDTH: f32 = 96.0;
/// Human-readable 1 MiB limit string shown in oversized inline-edit notices.
const INLINE_LIMIT_LABEL: &str = "1 MiB";

/// Active tab inside the SFTP built-in inline editor (R7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum InlineEditTab {
    Edit,
    Preview,
    Diff,
}

/// Action deferred while waiting for confirmation to discard unsaved inline edits (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app::view) enum InlineUnsavedAction {
    Close,
    SwitchToExternal,
    OpenOtherPreview { name: String, is_local: bool },
}

/// Which inline-editor find option a toggle changes (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineFindOption {
    CaseSensitive,
    WholeWord,
    Regex,
}

/// Per-file state for an active SFTP built-in inline editing session (R7).
#[derive(Clone, Debug)]
pub(in crate::app::view) struct InlineEditState {
    pub(in crate::app::view) doc: files::preview::InlineEditDocument,
    pub(in crate::app::view) editor: Entity<TextArea>,
    pub(in crate::app::view) find_field: Entity<TextField>,
    pub(in crate::app::view) replace_field: Entity<TextField>,
    pub(in crate::app::view) goto_field: Entity<TextField>,
    pub(in crate::app::view) find_open: bool,
    pub(in crate::app::view) find_matches: usize,
    pub(in crate::app::view) find_active: Option<usize>,
    pub(in crate::app::view) find_options: FindOptions,
    pub(in crate::app::view) tab: InlineEditTab,
    pub(in crate::app::view) unsaved_confirm: Option<InlineUnsavedAction>,
    pub(in crate::app::view) conflict_diff: Option<files::preview::InlineEditDiff>,
    pub(in crate::app::view) conflict_diff_loading: bool,
    /// Dedicated staging temp file for an in-flight remote inline save (`UploadFromTemp`),
    /// keeping `edit.local_temp_path` untouched at the confirmed baseline until upload succeeds.
    pub(in crate::app::view) staging_temp_path: Option<std::path::PathBuf>,
}

impl InlineEditState {
    /// Removes any in-flight remote save staging temp file without touching the baseline temp file.
    pub(in crate::app::view) fn cleanup_staging_temp(&mut self) {
        if let Some(path) = self.staging_temp_path.take() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Maps a syntax token kind from `shellune_core::syntax` to the active theme palette token.
pub(in crate::app::view) const fn preview_syntax_token(
    kind: shellune_core::SyntaxKind,
) -> theme::Token {
    match kind {
        shellune_core::SyntaxKind::Plain => palette::TEXT_PRIMARY,
        shellune_core::SyntaxKind::Keyword => palette::SYNTAX_KEYWORD,
        shellune_core::SyntaxKind::String => palette::SYNTAX_STRING,
        shellune_core::SyntaxKind::Comment => palette::SYNTAX_COMMENT,
        shellune_core::SyntaxKind::Number => palette::SYNTAX_NUMBER,
        shellune_core::SyntaxKind::Variable => palette::SYNTAX_VARIABLE,
        shellune_core::SyntaxKind::Flag => palette::SYNTAX_FLAG,
        shellune_core::SyntaxKind::Key => palette::SYNTAX_KEY,
    }
}

/// Renders one syntax-highlighted preview line as a GPUI `StyledText`.
pub(in crate::app::view) fn render_highlighted_line(
    line: &files::preview::HighlightedLine,
) -> gpui::StyledText {
    let text = SharedString::from(line.text.clone());
    if line.spans.is_empty() {
        return gpui::StyledText::new(text);
    }
    let highlights = line.spans.iter().filter_map(|span| {
        if span.kind == shellune_core::SyntaxKind::Plain
            || span.start >= span.end
            || span.end > line.text.len()
        {
            return None;
        }
        Some((
            span.start..span.end,
            gpui::HighlightStyle {
                color: Some(theme::swatch(preview_syntax_token(span.kind)).into()),
                ..Default::default()
            },
        ))
    });
    gpui::StyledText::new(text).with_highlights(highlights)
}

impl ShelluneView {
    /// Whether `id` currently has an inline editor with unsaved changes.
    pub(in crate::app::view) fn files_inline_has_unsaved(
        &self,
        id: SessionId,
        cx: &gpui::App,
    ) -> bool {
        self.active_remote_edit_for(id).is_some_and(|edit| {
            edit.mode == RemoteEditMode::InlineEdit
                && edit
                    .inline_edit
                    .as_ref()
                    .is_some_and(|inline| inline.doc.is_dirty(inline.editor.read(cx).text()))
        })
    }

    /// Prompts to discard unsaved inline edits if `id` currently holds dirty inline changes,
    /// returning `true` when the caller should pause and wait for user confirmation.
    pub(in crate::app::view) fn files_inline_guard_new_preview(
        &mut self,
        id: SessionId,
        name: &str,
        is_local: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let dirty = self.files_inline_has_unsaved(id, cx);
        if !dirty {
            return false;
        }
        if let Some(edit) = self
            .active_remote_edits
            .iter_mut()
            .rev()
            .find(|e| e.session == id && e.mode == RemoteEditMode::InlineEdit)
            && let Some(inline) = edit.inline_edit.as_mut()
        {
            inline.unsaved_confirm = Some(InlineUnsavedAction::OpenOtherPreview {
                name: name.to_owned(),
                is_local,
            });
            cx.notify();
            return true;
        }
        false
    }

    /// Promotes an active read-only preview into the SFTP built-in inline quick editor (R7).
    pub(in crate::app::view) fn files_enter_inline_edit(
        &mut self,
        id: SessionId,
        remote_path: &str,
        cx: &mut Context<Self>,
    ) {
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        let Some((temp_path, size)) = self
            .active_remote_edits
            .iter()
            .find(|e| e.session == id && e.remote_path == remote_path)
            .map(|e| (e.local_temp_path.clone(), e.meta.size))
        else {
            return;
        };
        if let Err(files::preview::InlineEditGuardError::Oversized { .. }) =
            files::preview::check_inline_edit_size(size)
        {
            self.toast(
                Tone::Warning,
                copy::fill(
                    minimal.sftp_inline_too_large,
                    &[("limit", INLINE_LIMIT_LABEL)],
                ),
                Some(remote_path.to_owned()),
                cx,
            );
            return;
        }
        let Ok(raw) = std::fs::read(&temp_path) else {
            return;
        };
        let doc = match files::preview::InlineEditDocument::from_bytes(remote_path, &raw) {
            Ok(doc) => doc,
            Err(files::preview::InlineEditGuardError::Oversized { .. }) => {
                self.toast(
                    Tone::Warning,
                    copy::fill(
                        minimal.sftp_inline_too_large,
                        &[("limit", INLINE_LIMIT_LABEL)],
                    ),
                    Some(remote_path.to_owned()),
                    cx,
                );
                return;
            }
            Err(
                files::preview::InlineEditGuardError::Binary
                | files::preview::InlineEditGuardError::InvalidUtf8,
            ) => {
                self.toast(
                    Tone::Warning,
                    minimal.sftp_inline_binary,
                    Some(remote_path.to_owned()),
                    cx,
                );
                return;
            }
        };

        let metrics = self.metrics();
        let initial_text = doc.original_lf.clone();
        let editor = cx.new(|cx| {
            let mut area = TextArea::new(initial_text, metrics.scale(INLINE_EDITOR_HEIGHT), cx);
            area.set_monospace(true, cx);
            area.set_frameless(true, cx);
            area.set_fills_height(true, cx);
            area.set_line_numbers(true, cx);
            area.set_gutter_selector("files.inline.gutter", cx);
            area.move_to_start();
            area
        });
        let rp_obs = remote_path.to_owned();
        cx.observe(&editor, move |view, area, cx| {
            let text = area.read(cx).text().to_owned();
            let (find_count, find_active) = {
                let area = area.read(cx);
                (area.find_match_count(), area.active_find_index())
            };
            if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                e.session == id && e.remote_path == rp_obs && e.mode == RemoteEditMode::InlineEdit
            }) && let Some(inline) = edit.inline_edit.as_mut()
            {
                edit.dirty = inline.doc.is_dirty(&text);
                edit.unchanged_save_skipped = false;
                if inline.find_open {
                    inline.find_matches = find_count;
                    inline.find_active = find_active;
                }
            }
            cx.notify();
        })
        .detach();

        let placeholder = minimal.sftp_inline_find_placeholder;
        let find_field = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        let view_for_find_submit = cx.entity().downgrade();
        let rp_find_submit = remote_path.to_owned();
        find_field.update(cx, |field, cx| {
            field.on_submit(move |_text, _window, app| {
                let view = view_for_find_submit.clone();
                let rp = rp_find_submit.clone();
                app.defer(move |app| {
                    let _ = view.update(app, |this, cx| {
                        this.files_inline_step_find(id, &rp, true, cx);
                    });
                });
                false
            });
            cx.notify();
        });
        let rp_find = remote_path.to_owned();
        cx.observe(&find_field, move |view, field, cx| {
            let query = field.read(cx).text().to_owned();
            let editor_handle = view
                .active_remote_edits
                .iter()
                .find(|e| {
                    e.session == id
                        && e.remote_path == rp_find
                        && e.mode == RemoteEditMode::InlineEdit
                })
                .and_then(|e| e.inline_edit.as_ref().map(|inline| inline.editor.clone()));
            if let Some(editor_handle) = editor_handle {
                let (count, active) = editor_handle.update(cx, |area, cx| {
                    let q = (!query.is_empty()).then_some(query.as_str());
                    let count = area.set_find_query(q, cx);
                    let active = if count > 0 {
                        area.select_find_match(0, cx).map(|(idx, _)| idx)
                    } else {
                        None
                    };
                    (count, active)
                });
                if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                    e.session == id
                        && e.remote_path == rp_find
                        && e.mode == RemoteEditMode::InlineEdit
                }) && let Some(inline) = edit.inline_edit.as_mut()
                {
                    inline.find_matches = count;
                    inline.find_active = active;
                }
            }
            cx.notify();
        })
        .detach();

        let replace_placeholder = minimal.sftp_inline_replace_placeholder;
        let replace_field = cx.new(|cx| {
            let mut field = TextField::new(replace_placeholder, cx);
            field.set_clearable(true, cx);
            field
        });
        let goto_placeholder = minimal.sftp_inline_goto_placeholder;
        let goto_field = cx.new(|cx| {
            let mut field = TextField::new(goto_placeholder, cx);
            field.set_clearable(true, cx);
            field
        });
        let view_for_goto_submit = cx.entity().downgrade();
        let rp_goto_submit = remote_path.to_owned();
        goto_field.update(cx, |field, cx| {
            field.on_submit(move |text, _window, app| {
                let view = view_for_goto_submit.clone();
                let rp = rp_goto_submit.clone();
                let text = text.to_owned();
                app.defer(move |app| {
                    let _ = view.update(app, |this, cx| {
                        this.files_inline_goto_line(id, &rp, &text, cx);
                    });
                });
                false
            });
            cx.notify();
        });

        let baseline_sha = doc.original_sha256;
        let focus = editor.read(cx).focus_handle().clone();
        if let Some(edit) = self
            .active_remote_edits
            .iter_mut()
            .find(|e| e.session == id && e.remote_path == remote_path)
        {
            edit.mode = RemoteEditMode::InlineEdit;
            edit.baseline_sha256 = baseline_sha;
            edit.local_sha256 = baseline_sha;
            edit.dirty = false;
            edit.conflict = None;
            edit.last_error = None;
            edit.inline_edit = Some(InlineEditState {
                doc,
                editor,
                find_field,
                replace_field,
                goto_field,
                find_open: false,
                find_matches: 0,
                find_active: None,
                find_options: FindOptions::default(),
                tab: InlineEditTab::Edit,
                unsaved_confirm: None,
                conflict_diff: None,
                conflict_diff_loading: false,
                staging_temp_path: None,
            });
        }
        self.field_focus_pending = Some(focus);
        cx.notify();
    }

    /// Saves the inline editor draft back to the local file or remote SFTP server via
    /// `UploadFromTemp` (preserving permissions and remote conflict checks, R7).
    pub(in crate::app::view) fn files_save_inline_edit(
        &mut self,
        id: SessionId,
        remote_path: &str,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        let Some((is_local, temp_path, bytes_result, expected_meta, busy)) = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|edit| {
                let inline = edit.inline_edit.as_ref()?;
                let draft = inline.editor.read(cx).text();
                Some((
                    edit.is_local,
                    edit.local_temp_path.clone(),
                    inline.doc.prepare_save_bytes(draft),
                    edit.meta.clone(),
                    edit.uploading || edit.reloading || edit.pending_reconnect,
                ))
            })
        else {
            return;
        };
        if busy {
            return;
        }
        let bytes = match bytes_result {
            Ok(bytes) => bytes,
            Err(files::preview::InlineEditGuardError::Oversized { .. }) => {
                let msg = copy::fill(
                    minimal.sftp_inline_too_large,
                    &[("limit", INLINE_LIMIT_LABEL)],
                );
                if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                    e.session == id
                        && e.remote_path == remote_path
                        && e.mode == RemoteEditMode::InlineEdit
                }) {
                    edit.last_error = Some(msg);
                }
                cx.notify();
                return;
            }
            Err(_) => return,
        };

        let sha = files::external_edit::sha256_bytes(&bytes);
        if is_local {
            if let Err(err) = std::fs::write(&temp_path, &bytes) {
                if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                    e.session == id
                        && e.remote_path == remote_path
                        && e.mode == RemoteEditMode::InlineEdit
                }) {
                    edit.last_error = Some(err.to_string());
                }
                cx.notify();
                return;
            }
            let refreshed =
                files::preview::InlineEditDocument::from_bytes(remote_path, &bytes).ok();
            let leaf = file_name(remote_path).unwrap_or(remote_path);
            if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            }) {
                edit.baseline_sha256 = sha;
                edit.local_sha256 = sha;
                edit.meta.size = bytes.len() as u64;
                edit.dirty = false;
                edit.conflict = None;
                edit.last_error = None;
                if let (Some(inline), Some(doc)) = (edit.inline_edit.as_mut(), refreshed) {
                    inline.doc = doc;
                    inline.conflict_diff = None;
                    inline.unsaved_confirm = None;
                }
            }
            self.files.refresh_after_write(id, FileSource::Local);
            self.toast(
                Tone::Positive,
                copy::fill(minimal.sftp_inline_saved, &[("name", leaf)]),
                None,
                cx,
            );
            cx.notify();
            return;
        }

        // Stage remote inline saves to a dedicated temp file so `edit.local_temp_path`
        // keeps the confirmed remote baseline intact if upload hits Conflict or fails (R7).
        let leaf = file_name(remote_path).unwrap_or("file");
        let staging_path = Self::remote_edit_temp_path(&format!("inline-save-{leaf}"));
        if let Err(err) = std::fs::write(&staging_path, &bytes) {
            if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                e.session == id
                    && !e.is_local
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            }) {
                edit.last_error = Some(err.to_string());
            }
            cx.notify();
            return;
        }

        if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
            e.session == id
                && !e.is_local
                && e.remote_path == remote_path
                && e.mode == RemoteEditMode::InlineEdit
        }) {
            edit.uploading = true;
            edit.uploading_sha256 = Some(sha);
            edit.last_upload_auto = false;
            edit.conflict = None;
            edit.last_error = None;
            if let Some(inline) = edit.inline_edit.as_mut() {
                inline.cleanup_staging_temp();
                inline.staging_temp_path = Some(staging_path.clone());
                inline.conflict_diff = None;
                inline.unsaved_confirm = None;
            }
        }
        if let Some(req_id) = self.files.upload_from_temp(
            id,
            staging_path,
            remote_path.to_owned(),
            expected_meta,
            force,
        ) {
            self.pending_remote_uploads
                .insert((id, req_id), remote_path.to_owned());
            self.watch_files(cx);
        } else if let Some(edit) = self
            .active_remote_edits
            .iter_mut()
            .find(|e| e.session == id && !e.is_local && e.remote_path == remote_path)
        {
            if let Some(inline) = edit.inline_edit.as_mut() {
                inline.cleanup_staging_temp();
            }
            edit.uploading = false;
            edit.uploading_sha256 = None;
            edit.pending_reconnect = true;
        }
        cx.notify();
    }

    /// Downloads the latest remote snapshot into a separate temp file to diff against the
    /// user's inline draft when a save conflict occurs (R7).
    pub(in crate::app::view) fn files_inline_start_conflict_diff(
        &mut self,
        id: SessionId,
        remote_path: &str,
        cx: &mut Context<Self>,
    ) {
        let leaf = file_name(remote_path).unwrap_or("file");
        let temp_path = Self::remote_edit_temp_path(&format!("conflict-{leaf}"));
        if let Some(edit) = self
            .active_remote_edits
            .iter_mut()
            .find(|e| e.session == id && !e.is_local && e.remote_path == remote_path)
            && let Some(inline) = edit.inline_edit.as_mut()
        {
            inline.conflict_diff_loading = true;
        }
        if let Some(req_id) = self.files.download_to_temp(
            id,
            remote_path.to_owned(),
            temp_path.clone(),
            Some(files::preview::INLINE_EDIT_MAX_BYTES as u64),
        ) {
            self.pending_remote_edits.insert(
                (id, req_id),
                PendingRemoteEdit {
                    session: id,
                    local_temp_path: temp_path,
                    kind: PendingRemoteEditKind::InlineConflictDiff {
                        remote_path: remote_path.to_owned(),
                    },
                },
            );
            self.watch_files(cx);
        } else if let Some(edit) = self
            .active_remote_edits
            .iter_mut()
            .find(|e| e.session == id && !e.is_local && e.remote_path == remote_path)
            && let Some(inline) = edit.inline_edit.as_mut()
        {
            inline.conflict_diff_loading = false;
        }
        cx.notify();
    }

    /// Requests leaving inline edit (Close, SwitchToPreview, or SwitchToExternal); shows an
    /// unsaved-changes confirmation when dirty, or executes immediately when clean (R7).
    pub(in crate::app::view) fn files_inline_request_action(
        &mut self,
        id: SessionId,
        remote_path: &str,
        action: InlineUnsavedAction,
        cx: &mut Context<Self>,
    ) {
        let dirty = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| e.inline_edit.as_ref())
            .is_some_and(|inline| inline.doc.is_dirty(inline.editor.read(cx).text()));
        if dirty {
            if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            }) && let Some(inline) = edit.inline_edit.as_mut()
            {
                inline.unsaved_confirm = Some(action);
            }
            cx.notify();
            return;
        }
        self.files_inline_execute_action(id, remote_path, action, cx);
    }

    /// Confirms discarding unsaved inline edits and executes the deferred action (R7).
    pub(in crate::app::view) fn files_inline_confirm_discard(
        &mut self,
        id: SessionId,
        remote_path: &str,
        cx: &mut Context<Self>,
    ) {
        let action = self
            .active_remote_edits
            .iter_mut()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| e.inline_edit.as_mut())
            .and_then(|inline| inline.unsaved_confirm.take());
        if let Some(action) = action {
            self.files_inline_execute_action(id, remote_path, action, cx);
        }
    }

    fn files_inline_execute_action(
        &mut self,
        id: SessionId,
        remote_path: &str,
        action: InlineUnsavedAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            InlineUnsavedAction::Close => {
                self.files_discard_remote_edit(id, remote_path, cx);
            }
            InlineUnsavedAction::SwitchToExternal => {
                if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
                    e.session == id
                        && e.remote_path == remote_path
                        && e.mode == RemoteEditMode::InlineEdit
                }) {
                    if let Some(mut inline) = edit.inline_edit.take() {
                        inline.cleanup_staging_temp();
                    }
                    edit.mode = RemoteEditMode::Preview;
                    edit.dirty = false;
                    edit.conflict = None;
                    edit.last_error = None;
                }
                self.files_open_preview_externally(id, remote_path, cx);
            }
            InlineUnsavedAction::OpenOtherPreview { name, is_local } => {
                self.files_discard_remote_edit(id, remote_path, cx);
                if is_local {
                    self.files_open_local_preview(id, &name, cx);
                } else {
                    self.start_remote_preview(id, &name, cx);
                }
            }
        }
    }

    /// Converts T3's `PreparedRichTextPreview` into the UI `PreviewBody`.
    pub(in crate::app::view) fn preview_body_from_rich(
        prepared: files::preview::PreparedRichTextPreview,
        size_bytes: u64,
        limit_bytes: u64,
    ) -> PreviewBody {
        match prepared {
            files::preview::PreparedRichTextPreview::Markdown {
                source,
                line_ending,
                truncated,
            } => PreviewBody::Markdown {
                source,
                line_ending,
                truncated,
            },
            files::preview::PreparedRichTextPreview::HighlightedLines(highlighted) => {
                PreviewBody::NumberedLines {
                    format: highlighted.format,
                    language: highlighted.language,
                    line_ending: highlighted.line_ending,
                    lines: highlighted.lines,
                    truncated: highlighted.truncated,
                }
            }
            files::preview::PreparedRichTextPreview::Csv { table, line_ending } => {
                PreviewBody::Csv { table, line_ending }
            }
            files::preview::PreparedRichTextPreview::Binary => PreviewBody::Fallback {
                kind: files::preview::PreviewFallbackKind::Binary,
                detail: None,
                size_bytes: Some(size_bytes),
                limit_bytes: Some(limit_bytes),
            },
        }
    }

    /// Renders the SFTP built-in inline editor header, find bar, banners, and body (R7).
    pub(in crate::app::view) fn render_inline_edit_bar(
        &self,
        id: SessionId,
        edit: &RemoteEditSession,
        asking: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let minimal = copy::minimal_ux::minimal_ux_for(locale);
        let sftp_ux = copy::sftp_ux::sftp_ux_for(locale);
        let remote_path = edit.remote_path.clone();
        let leaf = file_name(&remote_path).unwrap_or(&remote_path).to_owned();
        let Some(inline) = edit.inline_edit.as_ref() else {
            return div().id("files.edit.bar");
        };
        let draft = inline.editor.read(cx).text().to_owned();
        let dirty = inline.doc.is_dirty(&draft);
        let is_warning = edit.conflict.is_some()
            || edit.last_error.is_some()
            || edit.pending_reconnect
            || edit.reconnected_needs_confirm
            || inline.unsaved_confirm.is_some();
        let tone = if is_warning {
            Tone::Warning
        } else {
            Tone::Accent
        };

        let mut bar = div()
            .id("files.edit.bar")
            .debug_selector(|| "files.edit.bar".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.space(spacing::HAIRLINE))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::TIGHT))
            .bg(theme::swatch(tone.tint()))
            .border_b_1()
            .border_color(theme::faded(tone.text(), 0.3))
            .text_size(metrics.caption_size())
            .on_key_down(cx.listener({
                let rp = remote_path.clone();
                move |view, event: &KeyDownEvent, window, cx| {
                    let mods = event.keystroke.modifiers;
                    let cmd = if Platform::current() == Platform::MacOs {
                        mods.platform && !mods.control && !mods.alt
                    } else {
                        mods.control && !mods.platform && !mods.alt
                    };
                    if cmd && event.keystroke.key == "s" {
                        cx.stop_propagation();
                        view.files_save_inline_edit(id, &rp, false, cx);
                    } else if cmd && event.keystroke.key == "f" {
                        cx.stop_propagation();
                        if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                            e.session == id
                                && e.remote_path == rp
                                && e.mode == RemoteEditMode::InlineEdit
                        }) && let Some(inline) = edit.inline_edit.as_mut()
                        {
                            inline.tab = InlineEditTab::Edit;
                            inline.find_open = true;
                            let focus = inline.find_field.read(cx).focus_handle().clone();
                            window.focus(&focus);
                            cx.notify();
                        }
                    }
                }
            }));

        // Header row: filename, language + LF/CRLF meta, Edit/Preview/Diff tabs, tools, Save, External, Close
        let mut meta_parts = Vec::with_capacity(2);
        if let Some(lang) = inline.doc.language {
            meta_parts.push(lang);
        }
        meta_parts.push(inline.doc.line_ending.label());
        let meta_label = meta_parts.join(" · ");

        let mut tabs =
            components::segmented(metrics).debug_selector(|| "files.inline.tabs".to_owned());
        for (tab, label, sel) in [
            (
                InlineEditTab::Edit,
                minimal.sftp_inline_edit,
                "files.inline.tab.edit",
            ),
            (
                InlineEditTab::Preview,
                minimal.sftp_inline_preview,
                "files.inline.tab.preview",
            ),
            (
                InlineEditTab::Diff,
                minimal.sftp_inline_diff,
                "files.inline.tab.diff",
            ),
        ] {
            let rp_tab = remote_path.clone();
            tabs = tabs.child(
                components::segment(label, inline.tab == tab, metrics)
                    .id(sel)
                    .debug_selector(move || sel.to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                            e.session == id
                                && e.remote_path == rp_tab
                                && e.mode == RemoteEditMode::InlineEdit
                        }) && let Some(inline) = edit.inline_edit.as_mut()
                        {
                            inline.tab = tab;
                            if tab != InlineEditTab::Diff {
                                inline.conflict_diff = None;
                            }
                            cx.notify();
                        }
                    })),
            );
        }

        let save_disabled = !dirty || edit.uploading || edit.reloading || edit.pending_reconnect;
        let save_label = if edit.uploading {
            minimal.sftp_inline_saving
        } else {
            minimal.sftp_inline_save
        };
        let rp_save = remote_path.clone();
        let rp_ext = remote_path.clone();
        let rp_close = remote_path.clone();

        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .when(dirty, |row| {
                        row.child(components::status_dot(Tone::Accent, metrics))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(metrics.medium_weight())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(remote_path.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "files.inline.meta".to_owned())
                            .child(SharedString::from(meta_label)),
                    ),
            )
            .child(tabs);

        if inline.tab == InlineEditTab::Edit {
            let rp_find = remote_path.clone();
            let rp_undo = remote_path.clone();
            let rp_redo = remote_path.clone();
            header = header
                .child(
                    components::toggle_icon_button(Icon::Search, inline.find_open, metrics)
                        .id("files.inline.find.toggle")
                        .debug_selector(|| "files.inline.find.toggle".to_owned())
                        .tooltip(components::tooltip(minimal.sftp_inline_find_placeholder))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                                e.session == id
                                    && e.remote_path == rp_find
                                    && e.mode == RemoteEditMode::InlineEdit
                            }) && let Some(inline) = edit.inline_edit.as_mut()
                            {
                                inline.find_open = !inline.find_open;
                                if inline.find_open {
                                    let focus = inline.find_field.read(cx).focus_handle().clone();
                                    window.focus(&focus);
                                } else {
                                    let editor = inline.editor.clone();
                                    inline.find_matches = 0;
                                    inline.find_active = None;
                                    editor.update(cx, |a, cx| a.clear_find(cx));
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(
                    components::compact_button(minimal.sftp_inline_undo, Variant::Ghost, metrics)
                        .id("files.inline.undo")
                        .debug_selector(|| "files.inline.undo".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let editor = view
                                .active_remote_edits
                                .iter()
                                .find(|e| {
                                    e.session == id
                                        && e.remote_path == rp_undo
                                        && e.mode == RemoteEditMode::InlineEdit
                                })
                                .and_then(|e| e.inline_edit.as_ref().map(|i| i.editor.clone()));
                            if let Some(editor) = editor {
                                editor.update(cx, |a, cx| {
                                    a.undo(cx);
                                });
                            }
                        })),
                )
                .child(
                    components::compact_button(minimal.sftp_inline_redo, Variant::Ghost, metrics)
                        .id("files.inline.redo")
                        .debug_selector(|| "files.inline.redo".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let editor = view
                                .active_remote_edits
                                .iter()
                                .find(|e| {
                                    e.session == id
                                        && e.remote_path == rp_redo
                                        && e.mode == RemoteEditMode::InlineEdit
                                })
                                .and_then(|e| e.inline_edit.as_ref().map(|i| i.editor.clone()));
                            if let Some(editor) = editor {
                                editor.update(cx, |a, cx| {
                                    a.redo(cx);
                                });
                            }
                        })),
                );
        }

        header = header
            .child(
                components::compact_button(
                    save_label,
                    if save_disabled {
                        Variant::Ghost
                    } else {
                        Variant::Primary
                    },
                    metrics,
                )
                .id("files.inline.save")
                .debug_selector(|| "files.inline.save".to_owned())
                .when(save_disabled, |btn| btn.opacity(0.5))
                .when(!save_disabled, |btn| {
                    btn.on_click(cx.listener(move |view, _, _, cx| {
                        view.files_save_inline_edit(id, &rp_save, false, cx);
                    }))
                }),
            )
            .child(
                components::compact_button(
                    minimal.sftp_inline_open_external,
                    Variant::Ghost,
                    metrics,
                )
                .id("files.edit.switch_external")
                .debug_selector(|| "files.edit.switch_external".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.files_inline_request_action(
                        id,
                        &rp_ext,
                        InlineUnsavedAction::SwitchToExternal,
                        cx,
                    );
                })),
            )
            .child(
                components::compact_button(sftp_ux.preview_close, Variant::Ghost, metrics)
                    .id("files.edit.discard")
                    .debug_selector(|| "files.edit.discard".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_request_action(
                            id,
                            &rp_close,
                            InlineUnsavedAction::Close,
                            cx,
                        );
                    })),
            );
        bar = bar.child(header);

        // Unsaved changes confirmation strip
        if inline.unsaved_confirm.is_some() {
            let rp_disc = remote_path.clone();
            let rp_canc = remote_path.clone();
            bar = bar.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "files.inline.unsaved_confirm".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(metrics.medium_weight())
                            .text_color(Tone::Warning.text())
                            .child(SharedString::from(copy::fill(
                                minimal.sftp_inline_unsaved_body,
                                &[("name", &leaf)],
                            ))),
                    )
                    .child(
                        components::compact_button(
                            minimal.sftp_inline_discard,
                            Variant::Danger,
                            metrics,
                        )
                        .id("files.inline.unsaved_discard")
                        .debug_selector(|| "files.inline.unsaved_discard".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.files_inline_confirm_discard(id, &rp_disc, cx);
                        })),
                    )
                    .child(
                        components::compact_button(sftp_ux.preview_cancel, Variant::Ghost, metrics)
                            .id("files.inline.unsaved_cancel")
                            .debug_selector(|| "files.inline.unsaved_cancel".to_owned())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                                    e.session == id
                                        && e.remote_path == rp_canc
                                        && e.mode == RemoteEditMode::InlineEdit
                                }) && let Some(inline) = edit.inline_edit.as_mut()
                                {
                                    inline.unsaved_confirm = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }

        // Conflict banner (blocks silent overwrite; offers Review diff / Reload / Overwrite)
        if edit.conflict.is_some() {
            let rp_diff = remote_path.clone();
            let rp_reload = remote_path.clone();
            let rp_force = remote_path.clone();
            bar = bar.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "files.edit.conflict".to_owned())
                    .child(
                        div()
                            .whitespace_normal()
                            .text_color(Tone::Danger.text())
                            .child(SharedString::from(format!(
                                "{} — {}",
                                minimal.sftp_inline_conflict_title,
                                minimal.sftp_inline_conflict_body
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                components::compact_button(
                                    minimal.sftp_inline_diff,
                                    Variant::Soft,
                                    metrics,
                                )
                                .id("files.inline.conflict_diff")
                                .debug_selector(|| "files.inline.conflict_diff".to_owned())
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.files_inline_start_conflict_diff(id, &rp_diff, cx);
                                    },
                                )),
                            )
                            .child(
                                components::compact_button(
                                    minimal.sftp_inline_reload,
                                    Variant::Soft,
                                    metrics,
                                )
                                .id("files.edit.reload_remote")
                                .debug_selector(|| "files.edit.reload_remote".to_owned())
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.files_reload_remote_edit(id, &rp_reload, cx);
                                    },
                                )),
                            )
                            .child(
                                components::compact_button(
                                    minimal.sftp_inline_force_save,
                                    Variant::Danger,
                                    metrics,
                                )
                                .id("files.edit.force_upload")
                                .debug_selector(|| "files.edit.force_upload".to_owned())
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.files_save_inline_edit(id, &rp_force, true, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }

        if let Some(err) = &edit.last_error {
            bar = bar.child(
                div()
                    .whitespace_normal()
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "files.edit.error".to_owned())
                    .child(SharedString::from(err.clone())),
            );
        }

        if asking {
            return bar;
        }

        // In-file find/replace/go-to-line bar (Edit tab)
        if inline.tab == InlineEditTab::Edit && inline.find_open {
            let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
            let match_status = if inline.find_matches == 0 {
                "0/0".to_owned()
            } else {
                format!(
                    "{}/{}",
                    inline.find_active.map_or(1, |i| i + 1),
                    inline.find_matches
                )
            };
            let find_options = inline.find_options;
            let rp_prev = remote_path.clone();
            let rp_next = remote_path.clone();
            let rp_close_find = remote_path.clone();
            let rp_case = remote_path.clone();
            let rp_whole = remote_path.clone();
            let rp_regex = remote_path.clone();
            let rp_goto = remote_path.clone();
            let rp_replace = remote_path.clone();
            let rp_replace_all = remote_path.clone();
            let find_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .debug_selector(|| "files.inline.find.row".to_owned())
                .child(
                    div()
                        .w(metrics.scale(INLINE_FIND_WIDTH))
                        .child(inline.find_field.clone()),
                )
                .child(
                    div()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "files.inline.find.count".to_owned())
                        .child(SharedString::from(match_status)),
                )
                .child(
                    components::icon_only_button(Icon::ChevronUp, metrics)
                        .id("files.inline.find.prev")
                        .debug_selector(|| "files.inline.find.prev".to_owned())
                        .tooltip(components::tooltip(minimal.sftp_inline_find_prev))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.files_inline_step_find(id, &rp_prev, false, cx);
                        })),
                )
                .child(
                    components::icon_only_button(Icon::ChevronDown, metrics)
                        .id("files.inline.find.next")
                        .debug_selector(|| "files.inline.find.next".to_owned())
                        .tooltip(components::tooltip(minimal.sftp_inline_find_next))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.files_inline_step_find(id, &rp_next, true, cx);
                        })),
                )
                .child(
                    components::marked_choice(
                        components::compact_button("Aa", Variant::Ghost, metrics),
                        find_options.case_sensitive,
                        metrics,
                    )
                    .id("files.inline.find.case")
                    .debug_selector(|| "files.inline.find.case".to_owned())
                    .tooltip(components::tooltip(minimal.sftp_inline_find_case))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_toggle_find_option(
                            id,
                            &rp_case,
                            InlineFindOption::CaseSensitive,
                            cx,
                        );
                    })),
                )
                .child(
                    components::marked_choice(
                        components::compact_button("W", Variant::Ghost, metrics),
                        find_options.whole_word,
                        metrics,
                    )
                    .id("files.inline.find.word")
                    .debug_selector(|| "files.inline.find.word".to_owned())
                    .tooltip(components::tooltip(minimal.sftp_inline_find_whole))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_toggle_find_option(
                            id,
                            &rp_whole,
                            InlineFindOption::WholeWord,
                            cx,
                        );
                    })),
                )
                .child(
                    components::marked_choice(
                        components::compact_button(".*", Variant::Ghost, metrics),
                        find_options.regex,
                        metrics,
                    )
                    .id("files.inline.find.regex")
                    .debug_selector(|| "files.inline.find.regex".to_owned())
                    .tooltip(components::tooltip(minimal.sftp_inline_find_regex))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_toggle_find_option(
                            id,
                            &rp_regex,
                            InlineFindOption::Regex,
                            cx,
                        );
                    })),
                )
                .child(
                    div()
                        .w(metrics.scale(INLINE_GOTO_WIDTH))
                        .debug_selector(|| "files.inline.goto.row".to_owned())
                        .child(inline.goto_field.clone()),
                )
                .child(
                    components::compact_button(minimal.sftp_inline_goto, Variant::Ghost, metrics)
                        .id("files.inline.goto")
                        .debug_selector(|| "files.inline.goto".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let line = view
                                .active_remote_edits
                                .iter()
                                .find(|e| {
                                    e.session == id
                                        && e.remote_path == rp_goto
                                        && e.mode == RemoteEditMode::InlineEdit
                                })
                                .and_then(|e| e.inline_edit.as_ref())
                                .map(|inline| inline.goto_field.read(cx).text().to_owned())
                                .unwrap_or_default();
                            view.files_inline_goto_line(id, &rp_goto, &line, cx);
                        })),
                )
                .child(
                    components::icon_only_button(Icon::Close, metrics)
                        .id("files.inline.find.close")
                        .debug_selector(|| "files.inline.find.close".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                                e.session == id
                                    && e.remote_path == rp_close_find
                                    && e.mode == RemoteEditMode::InlineEdit
                            }) && let Some(inline) = edit.inline_edit.as_mut()
                            {
                                inline.find_open = false;
                                inline.find_matches = 0;
                                inline.find_active = None;
                                let editor = inline.editor.clone();
                                editor.update(cx, |a, cx| a.clear_find(cx));
                                cx.notify();
                            }
                        })),
                );
            let replace_row = div()
                .flex()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .debug_selector(|| "files.inline.replace.row".to_owned())
                .child(
                    div()
                        .w(metrics.scale(INLINE_FIND_WIDTH))
                        .child(inline.replace_field.clone()),
                )
                .child(
                    components::compact_button(
                        minimal.sftp_inline_replace,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("files.inline.replace")
                    .debug_selector(|| "files.inline.replace".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_replace(id, &rp_replace, false, cx);
                    })),
                )
                .child(
                    components::compact_button(
                        minimal.sftp_inline_replace_all,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("files.inline.replace_all")
                    .debug_selector(|| "files.inline.replace_all".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.files_inline_replace(id, &rp_replace_all, true, cx);
                    })),
                );
            bar = bar.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "files.inline.find.bar".to_owned())
                    .capture_key_down(cx.listener({
                        let rp = remote_path.clone();
                        move |view, event: &KeyDownEvent, _window, cx| {
                            if event.keystroke.key == "f3" {
                                cx.stop_propagation();
                                view.files_inline_step_find(
                                    id,
                                    &rp,
                                    !event.keystroke.modifiers.shift,
                                    cx,
                                );
                            }
                        }
                    }))
                    .on_key_down(cx.listener({
                        let rp = remote_path.clone();
                        move |view, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                                if let Some(edit) = view.active_remote_edits.iter_mut().find(|e| {
                                    e.session == id
                                        && e.remote_path == rp
                                        && e.mode == RemoteEditMode::InlineEdit
                                }) && let Some(inline) = edit.inline_edit.as_mut()
                                {
                                    inline.find_open = false;
                                    let editor = inline.editor.clone();
                                    let focus = editor.read(cx).focus_handle().clone();
                                    editor.update(cx, |a, cx| a.clear_find(cx));
                                    window.focus(&focus);
                                    cx.notify();
                                }
                            } else if event.keystroke.key == "enter" {
                                cx.stop_propagation();
                                view.files_inline_step_find(
                                    id,
                                    &rp,
                                    !event.keystroke.modifiers.shift,
                                    cx,
                                );
                            }
                        }
                    }))
                    .child(find_row)
                    .child(replace_row),
            );
        }

        // Body: Edit (TextArea with integrated line-number gutter) / Preview / Diff (Myers hunks)
        let body = match inline.tab {
            InlineEditTab::Edit => div()
                .id("files.inline.editor")
                .debug_selector(|| "files.inline.editor".to_owned())
                .flex()
                .flex_col()
                .h(metrics.scale(INLINE_EDITOR_HEIGHT))
                .overflow_hidden()
                .rounded(metrics.radius_small())
                .bg(theme::swatch(palette::CANVAS))
                .child(inline.editor.clone()),
            InlineEditTab::Preview => {
                let (lines, truncated) = inline.doc.highlight_draft(&draft);
                let gutter_w = metrics.scale(REMOTE_PREVIEW_LINE_GUTTER_WIDTH);
                let mut list = div()
                    .id("files.inline.preview")
                    .debug_selector(|| "files.inline.preview".to_owned())
                    .flex()
                    .flex_col()
                    .max_h(metrics.scale(INLINE_EDITOR_HEIGHT))
                    .overflow_y_scroll()
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch(palette::CANVAS))
                    .font_family(terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY));
                for (idx, line) in lines.iter().enumerate() {
                    list = list.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(metrics.space(spacing::TIGHT))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .w(gutter_w)
                                    .text_right()
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from((idx + 1).to_string())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .child(render_highlighted_line(line)),
                            ),
                    );
                }
                if truncated {
                    list = list.child(
                        div()
                            .pt(metrics.space(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(sftp_ux.preview_truncated_notice),
                    );
                }
                list
            }
            InlineEditTab::Diff => {
                let computed;
                let diff = if let Some(conflict_diff) = inline.conflict_diff.as_ref() {
                    conflict_diff
                } else {
                    computed = inline.doc.diff(&draft);
                    &computed
                };
                let summary = if !diff.has_changes() {
                    minimal.sftp_inline_no_changes.to_owned()
                } else {
                    copy::fill(
                        minimal.sftp_inline_diff_summary,
                        &[
                            ("added", &diff.added_lines().to_string()),
                            ("removed", &diff.removed_lines().to_string()),
                        ],
                    )
                };
                let mut container = div()
                    .id("files.inline.diff")
                    .debug_selector(|| "files.inline.diff".to_owned())
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .max_h(metrics.scale(INLINE_EDITOR_HEIGHT))
                    .overflow_y_scroll()
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch(palette::CANVAS))
                    .font_family(terminal::monospace_family())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pb(metrics.space(spacing::HAIRLINE))
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "files.inline.diff.summary".to_owned())
                            .child(SharedString::from(summary))
                            .child(SharedString::from(diff.line_ending.label())),
                    );
                let gutter_w = metrics.scale(DIFF_GUTTER_WIDTH);
                for hunk in &diff.diff.hunks {
                    for line in &hunk.lines {
                        let (prefix, bg, ink) = match line.kind {
                            shellune_core::DiffLineKind::Added => {
                                ("+", Some(palette::POSITIVE_TINT), palette::POSITIVE)
                            }
                            shellune_core::DiffLineKind::Removed => {
                                ("-", Some(palette::DANGER_TINT), palette::DANGER)
                            }
                            shellune_core::DiffLineKind::Context => {
                                (" ", None, palette::TEXT_SECONDARY)
                            }
                        };
                        let old_no = line.old_line.map_or_else(String::new, |n| n.to_string());
                        let new_no = line.new_line.map_or_else(String::new, |n| n.to_string());
                        container = container.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(metrics.space(spacing::HAIRLINE))
                                .min_w_0()
                                .when_some(bg, |row, token| row.bg(theme::swatch(token)))
                                .child(
                                    div()
                                        .flex_none()
                                        .w(gutter_w)
                                        .text_right()
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(old_no)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(gutter_w)
                                        .text_right()
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(SharedString::from(new_no)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(theme::swatch(ink))
                                        .child(prefix),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(line.text.clone())),
                                ),
                        );
                    }
                }
                container
            }
        };
        bar.child(body)
    }

    fn files_inline_step_find(
        &mut self,
        id: SessionId,
        remote_path: &str,
        forward: bool,
        cx: &mut Context<Self>,
    ) {
        let state = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| {
                e.inline_edit
                    .as_ref()
                    .map(|i| (i.editor.clone(), i.find_field.read(cx).text().to_owned()))
            });
        let Some((editor, query)) = state else {
            return;
        };
        let (count, active) = editor.update(cx, |area, cx| {
            let active = area.find_next(&query, forward, cx).map(|(idx, _)| idx);
            let count = if query.is_empty() {
                0
            } else {
                area.find_matches(&query).len()
            };
            (count, active)
        });
        if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
            e.session == id && e.remote_path == remote_path && e.mode == RemoteEditMode::InlineEdit
        }) && let Some(inline) = edit.inline_edit.as_mut()
        {
            inline.find_matches = count;
            inline.find_active = active;
        }
        cx.notify();
    }

    fn files_inline_toggle_find_option(
        &mut self,
        id: SessionId,
        remote_path: &str,
        option: InlineFindOption,
        cx: &mut Context<Self>,
    ) {
        let Some((editor, next_options)) = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| {
                e.inline_edit.as_ref().map(|inline| {
                    let mut options = inline.find_options;
                    match option {
                        InlineFindOption::CaseSensitive => {
                            options.case_sensitive = !options.case_sensitive;
                        }
                        InlineFindOption::WholeWord => {
                            options.whole_word = !options.whole_word;
                        }
                        InlineFindOption::Regex => options.regex = !options.regex,
                    }
                    (inline.editor.clone(), options)
                })
            })
        else {
            return;
        };
        let (count, active) = editor.update(cx, |area, cx| {
            let count = area.set_find_options(next_options, cx);
            let active = if count == 0 {
                None
            } else {
                area.select_find_match(area.active_find_index().unwrap_or(0), cx)
                    .map(|(index, _)| index)
            };
            (count, active)
        });
        if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
            e.session == id && e.remote_path == remote_path && e.mode == RemoteEditMode::InlineEdit
        }) && let Some(inline) = edit.inline_edit.as_mut()
        {
            inline.find_options = next_options;
            inline.find_matches = count;
            inline.find_active = active;
        }
        cx.notify();
    }

    fn files_inline_replace(
        &mut self,
        id: SessionId,
        remote_path: &str,
        all: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((editor, replacement)) = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| {
                e.inline_edit.as_ref().map(|inline| {
                    (
                        inline.editor.clone(),
                        inline.replace_field.read(cx).text().to_owned(),
                    )
                })
            })
        else {
            return;
        };
        let (count, active) = editor.update(cx, |area, cx| {
            if all {
                let _ = area.replace_all_matches(&replacement, cx);
            } else {
                let _ = area.replace_next(&replacement, true, cx);
            }
            (area.find_match_count(), area.active_find_index())
        });
        let text = editor.read(cx).text().to_owned();
        if let Some(edit) = self.active_remote_edits.iter_mut().find(|e| {
            e.session == id && e.remote_path == remote_path && e.mode == RemoteEditMode::InlineEdit
        }) && let Some(inline) = edit.inline_edit.as_mut()
        {
            edit.dirty = inline.doc.is_dirty(&text);
            edit.unchanged_save_skipped = false;
            inline.find_matches = count;
            inline.find_active = active;
        }
        cx.notify();
    }

    fn files_inline_goto_line(
        &mut self,
        id: SessionId,
        remote_path: &str,
        line_text: &str,
        cx: &mut Context<Self>,
    ) {
        let Ok(line) = line_text.trim().parse::<usize>() else {
            return;
        };
        let Some(editor) = self
            .active_remote_edits
            .iter()
            .find(|e| {
                e.session == id
                    && e.remote_path == remote_path
                    && e.mode == RemoteEditMode::InlineEdit
            })
            .and_then(|e| e.inline_edit.as_ref().map(|inline| inline.editor.clone()))
        else {
            return;
        };
        editor.update(cx, |area, cx| {
            let _ = area.goto_line(line, cx);
        });
        let focus = editor.read(cx).focus_handle().clone();
        self.field_focus_pending = Some(focus);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn files_inline_editor_for_test(&self, id: SessionId) -> Option<Entity<TextArea>> {
        self.active_remote_edit_for(id)
            .filter(|e| e.mode == RemoteEditMode::InlineEdit)
            .and_then(|e| e.inline_edit.as_ref().map(|i| i.editor.clone()))
    }

    #[cfg(test)]
    pub(crate) fn files_inline_find_field_for_test(
        &self,
        id: SessionId,
    ) -> Option<Entity<TextField>> {
        self.active_remote_edit_for(id)
            .filter(|e| e.mode == RemoteEditMode::InlineEdit)
            .and_then(|e| e.inline_edit.as_ref().map(|i| i.find_field.clone()))
    }

    #[cfg(test)]
    pub(crate) fn files_inline_replace_field_for_test(
        &self,
        id: SessionId,
    ) -> Option<Entity<TextField>> {
        self.active_remote_edit_for(id)
            .filter(|e| e.mode == RemoteEditMode::InlineEdit)
            .and_then(|e| e.inline_edit.as_ref().map(|i| i.replace_field.clone()))
    }

    #[cfg(test)]
    pub(crate) fn files_inline_goto_field_for_test(
        &self,
        id: SessionId,
    ) -> Option<Entity<TextField>> {
        self.active_remote_edit_for(id)
            .filter(|e| e.mode == RemoteEditMode::InlineEdit)
            .and_then(|e| e.inline_edit.as_ref().map(|i| i.goto_field.clone()))
    }

    #[cfg(test)]
    pub(crate) fn files_inline_edit_summary_for_test(
        &self,
        id: SessionId,
        cx: &gpui::App,
    ) -> Option<(bool, &'static str, usize, usize, usize)> {
        let edit = self
            .active_remote_edit_for(id)
            .filter(|e| e.mode == RemoteEditMode::InlineEdit)?;
        let inline = edit.inline_edit.as_ref()?;
        let draft = inline.editor.read(cx).text();
        let diff = inline.doc.diff(draft);
        Some((
            inline.doc.is_dirty(draft),
            inline.doc.line_ending.label(),
            diff.added_lines(),
            diff.removed_lines(),
            inline.find_matches,
        ))
    }

    #[cfg(test)]
    pub(crate) fn files_preview_highlight_info_for_test(
        &self,
        id: SessionId,
    ) -> Option<(Option<&'static str>, &'static str, usize)> {
        let edit = self.active_remote_edit_for(id)?;
        match edit.preview_body.as_ref()? {
            PreviewBody::NumberedLines {
                language,
                line_ending,
                lines,
                ..
            } => {
                let colored_spans: usize = lines
                    .iter()
                    .flat_map(|line| line.spans.iter())
                    .filter(|span| span.kind != shellune_core::SyntaxKind::Plain)
                    .count();
                Some((*language, line_ending.label(), colored_spans))
            }
            _ => None,
        }
    }
}
