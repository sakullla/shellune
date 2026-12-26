//! Explicit file attachments. A read belongs to one composer, not the currently
//! visible panel when it finishes. No completion moves focus or sends a message.
use super::*;
use crate::app::ai::IncomingFile;
use crate::app::view::{PendingRemoteEdit, PendingRemoteEditKind};
use shellune_core::EventTag;
use std::io::Read as _;
use std::path::Path;
use uuid::Uuid;

pub(in crate::app::view) const AI_FILE_ATTACH_MAX_BYTES: u64 = 256 * 1024;

/// Check both the advertised length and the bytes read, including files that
/// grow or report a length of zero. Never wait for a named pipe on the UI thread.
fn read_text_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    if metadata.len() > AI_FILE_ATTACH_MAX_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    std::fs::File::open(path)?
        .take(AI_FILE_ATTACH_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= AI_FILE_ATTACH_MAX_BYTES).then_some(bytes))
}

impl ShelluneView {
    pub(in crate::app::view) fn ai_cancel_file_reads(&mut self, session: Option<SessionId>) {
        self.ai_panel.incoming_files.retain(|item| {
            if session.is_some_and(|sid| item.origin.is_none_or(|tag| tag.session != sid)) {
                return true;
            }
            if let (Some(tag), Some(request)) = (item.origin, item.download) {
                self.files.cancel_remote_op(tag.session, request);
            }
            false
        });
    }

    /// While the channel is live a cancelled request stays in the pending map
    /// until its reply, so cancellation failures never surface as file errors.
    /// Once detached there will be no more replies for this channel.
    pub(in crate::app::view) fn ai_detach_file_channel(&mut self, session: SessionId) {
        self.ai_cancel_file_reads(Some(session));
        self.pending_remote_edits.retain(|&(sid, _), pending| {
            if sid == session && matches!(pending.kind, PendingRemoteEditKind::AttachToAi { .. }) {
                let _ = std::fs::remove_file(&pending.local_temp_path);
                return false;
            }
            true
        });
    }

    fn cancel_incoming(&mut self, ticket: Uuid, cx: &mut Context<Self>) {
        if let Some(index) = self
            .ai_panel
            .incoming_files
            .iter()
            .position(|f| f.ticket == ticket)
        {
            let item = self.ai_panel.incoming_files.remove(index);
            if let (Some(tag), Some(request)) = (item.origin, item.download) {
                self.files.cancel_remote_op(tag.session, request);
            }
            cx.notify();
        }
    }

    fn begin_attachment(
        &mut self,
        path: String,
        source: FileContextSource,
        session_label: Option<String>,
        origin: Option<EventTag>,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        if !self.ai_enabled {
            return None;
        }
        if self.workspace.destination() != Destination::Ai && !self.ai_side_panel_drawn() {
            self.open_ai_panel(cx);
        }
        let conversation = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conversation, cx);
        if self
            .ai_panel
            .incoming_files
            .iter()
            .any(|f| f.path == path && f.source == source && f.origin == origin)
        {
            self.toast(
                Tone::Info,
                copy::ai_ux::ai_ux_for(self.workspace.locale()).wait_files,
                None,
                cx,
            );
            return None;
        }
        let ticket = Uuid::new_v4();
        self.ai_panel.incoming_files.push(IncomingFile {
            ticket,
            conversation,
            path,
            source,
            session_label,
            origin,
            download: None,
        });
        self.ai_panel.chip_scroll.scroll_to_bottom();
        cx.notify();
        Some(ticket)
    }

    pub(in crate::app::view) fn ai_read_local_file(
        &mut self,
        path: PathBuf,
        session_label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let display = path.to_string_lossy().into_owned();
        // A system file picker belongs to the draft. Only a directory
        // reference from a terminal is tied to that terminal's lifetime.
        let origin = session_label
            .as_ref()
            .and_then(|_| self.active_pane())
            .map(|pane| pane.read(cx).tag());
        if let Some(ticket) =
            self.begin_attachment(display, FileContextSource::Local, session_label, origin, cx)
        {
            self.read_attachment(ticket, path, false, cx);
        }
    }

    pub(in crate::app::view) fn start_remote_ai_file_attach(
        &mut self,
        id: SessionId,
        path: String,
        cx: &mut Context<Self>,
    ) {
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        let Some(tag) = self.pane_for(id).map(|pane| pane.read(cx).tag()) else {
            self.toast(Tone::Warning, ux.attachment_stale, None, cx);
            return;
        };
        let label = self
            .workspace
            .session(id)
            .map(|session| session.title().to_owned());
        let Some(ticket) =
            self.begin_attachment(path.clone(), FileContextSource::Sftp, label, Some(tag), cx)
        else {
            return;
        };
        let leaf = path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("file");
        let local_temp_path = Self::remote_edit_temp_path(leaf);
        let Some(request) = self.files.download_to_temp(
            id,
            path,
            local_temp_path.clone(),
            Some(AI_FILE_ATTACH_MAX_BYTES),
        ) else {
            self.ai_attachment_failure(ticket, ux.attachment_missing.to_owned(), cx);
            return;
        };
        if let Some(read) = self
            .ai_panel
            .incoming_files
            .iter_mut()
            .find(|f| f.ticket == ticket)
        {
            read.download = Some(request);
        }
        self.pending_remote_edits.insert(
            (id, request),
            PendingRemoteEdit {
                session: id,
                local_temp_path,
                kind: PendingRemoteEditKind::AttachToAi { ticket },
            },
        );
        self.watch_files(cx);
    }

    pub(in crate::app::view) fn ai_attachment_failure(
        &mut self,
        ticket: Uuid,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .ai_panel
            .incoming_files
            .iter()
            .position(|f| f.ticket == ticket)
        else {
            return;
        };
        self.ai_panel.incoming_files.remove(index);
        self.toast(
            Tone::Warning,
            copy::ai_ux::ai_ux_for(self.workspace.locale()).attachment_failed,
            Some(reason),
            cx,
        );
        cx.notify();
    }

    pub(in crate::app::view) fn ai_download_arrived(
        &mut self,
        ticket: Uuid,
        remote_path: &str,
        temp: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if let Some(file) = self
            .ai_panel
            .incoming_files
            .iter_mut()
            .find(|f| f.ticket == ticket)
            && file.path == remote_path
        {
            file.download = None;
            self.read_attachment(ticket, temp, true, cx);
        } else {
            let _ = std::fs::remove_file(temp);
            self.ai_attachment_failure(
                ticket,
                copy::ai_ux::ai_ux_for(self.workspace.locale())
                    .attachment_stale
                    .to_owned(),
                cx,
            );
        }
    }

    fn read_attachment(
        &mut self,
        ticket: Uuid,
        path: PathBuf,
        temporary: bool,
        cx: &mut Context<Self>,
    ) {
        let read = cx.background_executor().spawn(async move {
            let result = read_text_file(&path);
            if temporary {
                let _ = std::fs::remove_file(path);
            }
            result
        });
        cx.spawn(async move |view, cx| {
            let result = read.await;
            let _ = view.update(cx, |view, cx| {
                let Some(index) = view
                    .ai_panel
                    .incoming_files
                    .iter()
                    .position(|f| f.ticket == ticket)
                else {
                    return;
                };
                let item = view.ai_panel.incoming_files.remove(index);
                cx.notify();
                if !view.ai_enabled {
                    return;
                }
                let locale = view.workspace.locale();
                let ux = copy::ai_ux::ai_ux_for(locale);
                let valid_origin = item.origin.is_none_or(|tag| {
                    view.pane_for(tag.session)
                        .is_some_and(|pane| pane.read(cx).tag() == tag)
                });
                if !valid_origin
                    || view.ai_conversation_id() != item.conversation
                    || view.ai_panel.draft_conversation.as_deref()
                        != Some(item.conversation.as_str())
                {
                    view.toast(Tone::Warning, ux.attachment_stale, None, cx);
                    return;
                }
                match result {
                    Ok(Some(bytes)) => view.attach_file_bytes_to_ai(
                        item.path,
                        item.source,
                        item.session_label,
                        &bytes,
                        cx,
                    ),
                    Ok(None) => {
                        view.toast(
                            Tone::Warning,
                            copy::workbench_ux::workbench_ux_for(locale).ai_file_too_large,
                            Some(item.path),
                            cx,
                        );
                    }
                    Err(err) => {
                        view.toast(
                            Tone::Danger,
                            ux.attachment_failed,
                            Some(err.to_string()),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn incoming_file_chip(
        &self,
        index: usize,
        item: &IncomingFile,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ai_ux::ai_ux_for(self.workspace.locale());
        let name = item.path.rsplit(['/', '\\']).next().unwrap_or(&item.path);
        let label = copy::fill(ux.loading_file, &[("name", name)]);
        let ticket = item.ticket;
        div()
            .flex()
            .items_center()
            .min_w_0()
            .max_w_full()
            .gap(metrics.space(spacing::HALF))
            .pl(metrics.space(spacing::TIGHT))
            .h(metrics.hit_target())
            .rounded(px(radius::SMALL))
            .bg(theme::swatch(palette::ACCENT_TINT))
            .debug_selector(move || format!("ai.chip.loading.{index}"))
            .child(components::loading_indicator(metrics))
            .child(
                div()
                    .id(("ai.attach.loading", index))
                    .truncate()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                    .tooltip(components::tooltip(item.path.clone()))
                    .child(components::line_text(label)),
            )
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id(("ai.attach.cancel", index))
                    .debug_selector(move || format!("ai.attach.cancel.{index}"))
                    .tooltip(components::tooltip(copy::fill(
                        ux.chip_remove,
                        &[("name", name)],
                    )))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.cancel_incoming(ticket, cx);
                    })),
            )
    }
}
