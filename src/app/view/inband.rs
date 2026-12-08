//! The window's side of ZMODEM and trzsz (R8): the file dialogs a transfer asks for,
//! the folders it remembers on this device, and what the user is told.
//!
//! A pane runs the transfer itself (`crate::app::inband`); it asks the window only for
//! what belongs to the window - the system's file chooser and the remembered folders -
//! and reports its files as rows of the window's transfer list.

use std::path::{Path, PathBuf};

use gpui::{Context, Entity, Window};
use shellune_core::SessionId;
use shellune_inband::{InbandError, Protocol};

use super::ShelluneView;
use crate::app::copy;
use crate::app::file_prompt::{PathRequest, choose_paths};
use crate::app::inband::{InbandNotice, InbandRequest};
use crate::app::terminal::TerminalPane;
use crate::app::theme::Tone;
use crate::app::transfers::default_download_directory;

/// The folders the last in-band transfer used, kept in this device's preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InbandDirs {
    /// Where the files of the last upload were chosen.
    pub upload: Option<String>,
    /// Where the files of the last download were saved.
    pub download: Option<String>,
}

impl ShelluneView {
    /// Answers what a pane's transfer asked of the window.
    pub(super) fn answer_inband(
        &mut self,
        _session: SessionId,
        pane: &Entity<TerminalPane>,
        request: InbandRequest,
        cx: &mut Context<Self>,
    ) {
        match request {
            InbandRequest::ChooseUpload { directory } => {
                let request = if directory {
                    PathRequest::DIRECTORY
                } else {
                    PathRequest::FILES
                };
                self.prompt_inband_paths(pane, request, InbandAnswer::Upload, cx);
            }
            InbandRequest::PickForTrzsz => {
                self.prompt_inband_paths(pane, PathRequest::FILES, InbandAnswer::Trzsz, cx);
            }
            InbandRequest::ChooseSaveLocation => {
                let directory = self.inband_download_dir();
                pane.update(cx, |pane, cx| pane.offer_save_location(directory, cx));
            }
            InbandRequest::ChooseSaveFolder => {
                self.prompt_inband_paths(pane, PathRequest::DIRECTORY, InbandAnswer::SaveTo, cx);
            }
            InbandRequest::Transfers => {
                // The pane's new rows are read into the list now and followed until
                // they end, like a transfer the file view started.
                self.watch_files(cx);
                let _ = self.pump_files(cx);
                cx.notify();
            }
            InbandRequest::Notice(notice) => self.tell_inband(&notice, cx),
        }
    }

    /// The folder received files are offered to go to: the last one used on this
    /// device while it still exists, or the downloads folder.
    fn inband_download_dir(&self) -> PathBuf {
        self.inband_dirs
            .download
            .as_deref()
            .map(PathBuf::from)
            .filter(|directory| directory.is_dir())
            .unwrap_or_else(|| PathBuf::from(default_download_directory()))
    }

    /// Opens the system's chooser and hands the answer to the pane; a cancelled
    /// dialog cancels the remote end.
    fn prompt_inband_paths(
        &mut self,
        pane: &Entity<TerminalPane>,
        request: PathRequest,
        answer: InbandAnswer,
        cx: &mut Context<Self>,
    ) {
        let chosen = choose_paths(cx, request);
        let pane = pane.downgrade();
        cx.spawn(async move |view, cx| {
            let paths = chosen.await.ok().flatten();
            let _ = view.update(cx, |view, cx| {
                view.remember_inband_paths(answer, paths.as_deref());
                let Some(pane) = pane.upgrade() else {
                    return;
                };
                pane.update(cx, |pane, cx| match answer {
                    InbandAnswer::Upload => pane.inband_upload_chosen(paths, cx),
                    InbandAnswer::SaveTo => {
                        let directory = paths.and_then(|paths| paths.into_iter().next());
                        pane.inband_save_location(directory, cx);
                    }
                    InbandAnswer::Trzsz => {
                        if let Some(paths) = paths {
                            pane.start_trzsz_upload(paths, cx);
                        }
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Keeps the folder the user just chose for the next transfer.
    fn remember_inband_paths(&mut self, answer: InbandAnswer, paths: Option<&[PathBuf]>) {
        let Some(first) = paths.and_then(|paths| paths.first()) else {
            return;
        };
        match answer {
            InbandAnswer::Upload | InbandAnswer::Trzsz => {
                if let Some(parent) = first
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    self.inband_dirs.upload = Some(path_text(parent));
                }
            }
            InbandAnswer::SaveTo => self.inband_dirs.download = Some(path_text(first)),
        }
    }

    /// Tells the user what happened to a transfer that did not go as asked.
    fn tell_inband(&mut self, notice: &InbandNotice, cx: &mut Context<Self>) {
        let strings = copy::inband_for(self.workspace.locale());
        match notice {
            InbandNotice::RefusedWhileBroadcasting => {
                self.toast(
                    Tone::Warning,
                    strings.refused_title,
                    Some(strings.refused_detail.to_owned()),
                    cx,
                );
            }
            InbandNotice::NoTrzsz => {
                self.toast(
                    Tone::Warning,
                    strings.no_trzsz_title,
                    Some(strings.no_trzsz_detail.to_owned()),
                    cx,
                );
            }
            InbandNotice::Busy => {
                self.toast(Tone::Warning, strings.busy_title, None, cx);
            }
            InbandNotice::FullScreen => {
                self.toast(
                    Tone::Warning,
                    strings.full_screen_title,
                    Some(strings.full_screen_detail.to_owned()),
                    cx,
                );
            }
            InbandNotice::Failed { protocol, error } => {
                let name = match protocol {
                    Protocol::Zmodem => "ZMODEM",
                    Protocol::Trzsz => "trzsz",
                };
                let title = copy::fill(strings.failed_title, &[("protocol", name)]);
                let detail = match error {
                    InbandError::Timeout => strings.error_timeout.to_owned(),
                    InbandError::RemoteAborted => strings.error_remote_aborted.to_owned(),
                    InbandError::Remote(reason) => {
                        copy::fill(strings.error_remote, &[("reason", reason)])
                    }
                    InbandError::Protocol(_) => strings.error_protocol.to_owned(),
                    InbandError::Checksum { .. } => strings.error_checksum.to_owned(),
                    InbandError::Local(reason) => {
                        copy::fill(strings.error_local, &[("reason", reason)])
                    }
                };
                self.toast(Tone::Danger, title, Some(detail), cx);
            }
        }
    }

    /// Hands what the user did in the transfer list to the pane that runs the task,
    /// at once (R8). A task of a file connection has nothing to hand over.
    pub(super) fn nudge_inband(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_for(session).cloned() {
            pane.update(cx, |pane, cx| pane.inband_commands(cx));
        }
    }

    /// Escape in a terminal whose transfer runs stops the transfer, before it closes a
    /// toast: the transfer is the pane's own layer, which answers before the notices
    /// under everything (R8, ADR-5).
    pub(super) fn escape_inband(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(pane) = self.active.and_then(|id| self.pane_for(id)).cloned() else {
            return false;
        };
        let focused = pane.read(cx).focus_handle().is_focused(window);
        if !focused || !pane.read(cx).inband_running() {
            return false;
        }
        pane.update(cx, |pane, cx| pane.cancel_inband(cx));
        true
    }

    /// The folders remembered for in-band transfers, for the tests.
    #[cfg(test)]
    pub(crate) fn inband_dirs_for_test(&self) -> InbandDirs {
        self.inband_dirs.clone()
    }

    /// Remembers the folder downloads are offered to go to, as a previous transfer
    /// would have.
    #[cfg(test)]
    pub(crate) fn remember_download_dir_for_test(&mut self, directory: &Path) {
        self.inband_dirs.download = Some(path_text(directory));
    }
}

/// What a chooser's answer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InbandAnswer {
    /// The files the remote end waits for.
    Upload,
    /// The folder received files go to.
    SaveTo,
    /// The files to send with trzsz from the right-click entry.
    Trzsz,
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
