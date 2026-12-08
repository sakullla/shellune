//! The pane's side of ZMODEM and trzsz (R8).
//!
//! Every chunk of output a source delivers goes through [`TerminalPane::inband_output`]
//! before the log, the parser and the output watchers see it, which is the one hook the
//! local, SSH, Telnet and serial panes share. While a transfer runs its bytes stay out
//! of the terminal, the answers the protocol writes go out on the protocol-answer queue
//! (raw, in order, ahead of any user input), and the keyboard only stops it. The
//! questions the transfer asks go to the window, which owns the file dialogs and the
//! remembered folders, and come back through the `inband_*` methods.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, KeyDownEvent, SharedString, div};
use shellune_inband::{Direction, Outcome, Protocol};

use super::{PaneRequest, TerminalPane};
use crate::app::components;
use crate::app::inband::{Ended, InbandChannel, InbandNotice, InbandRequest, Question, Step, TICK};
use crate::app::theme::{self, Metrics, palette as shell_palette, spacing};

/// What the pane's transfer is doing, for the tests.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InbandStatus {
    /// A transfer runs and the terminal takes no input but a cancel.
    pub active: bool,
    /// The question the transfer waits on.
    pub question: Option<Question>,
    /// The save location the pane offers.
    pub offered: Option<PathBuf>,
    /// A trzsz upload waits for `trz` to answer.
    pub awaiting_trz: bool,
    /// The transfer is stopping.
    pub stopping: bool,
}

impl TerminalPane {
    /// The transfer list's end of this pane's in-band transfers; the window attaches
    /// it to the pane's session.
    #[must_use]
    pub fn inband_channel(&self) -> InbandChannel {
        self.inband.channel()
    }

    /// What the pane's transfer is doing.
    #[cfg(test)]
    #[must_use]
    pub fn inband_status(&self) -> InbandStatus {
        InbandStatus {
            active: self.inband.is_active(),
            question: self.inband.question().cloned(),
            offered: self.inband.offered_location().map(PathBuf::from),
            awaiting_trz: self.inband.awaiting_trz(),
            stopping: self.inband.is_stopping(),
        }
    }

    /// Whether a transfer owns the terminal's stream now.
    #[must_use]
    pub fn inband_running(&self) -> bool {
        self.inband.is_active()
    }

    /// Hands output to the transfer detection; returns what the terminal shows.
    pub(super) fn inband_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) -> Vec<u8> {
        self.inband.set_session(self.tag.session);
        let now = cx.background_executor().now();
        let refuse = self.broadcasting;
        let step = self.inband.output(bytes, refuse, now);
        self.apply_inband(step, cx)
    }

    /// The session under the transfer ended: its files fail and the pane is a plain
    /// terminal again.
    pub(super) fn inband_session_ended(
        &mut self,
        failure: shellune_core::TransferFailure,
        cx: &mut Context<Self>,
    ) {
        self.inband_tick = None;
        if !self.inband.needs_ticks() {
            return;
        }
        let step = self.inband.session_ended(failure);
        // The session is gone: nothing is written and nothing is asked any more.
        let Step { tasks, .. } = step;
        if tasks {
            cx.emit(PaneRequest::Inband(InbandRequest::Transfers));
        }
        cx.notify();
    }

    /// Applies a step that did not come with output: its terminal bytes are shown
    /// here.
    fn show_inband(&mut self, step: Step, cx: &mut Context<Self>) {
        let bytes = self.apply_inband(step, cx);
        if !bytes.is_empty() && self.state.accepts_input() {
            self.feed_output(&bytes, cx);
        }
        cx.notify();
    }

    /// Writes what the transfer wrote, tells the window what it needs to know, and
    /// returns the bytes for the terminal.
    fn apply_inband(&mut self, step: Step, cx: &mut Context<Self>) -> Vec<u8> {
        let Step {
            terminal,
            writes,
            question,
            started,
            ended,
            refused,
            no_trzsz,
            tasks,
        } = step;
        if !writes.is_empty() {
            // The protocol's own answers: raw bytes, in order, ahead of anything the
            // user types, and taken whole or not at all by the session's input budget.
            self.protocol_writes
                .extend(writes.into_iter().filter(|bytes| !bytes.is_empty()));
            self.flush_protocol_writes(cx);
        }
        if let Some(question) = question {
            let request = match question {
                Question::Upload { directory } => InbandRequest::ChooseUpload { directory },
                Question::SaveLocation => InbandRequest::ChooseSaveLocation,
            };
            cx.emit(PaneRequest::Inband(request));
        }
        if tasks {
            cx.emit(PaneRequest::Inband(InbandRequest::Transfers));
        }
        if refused {
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::RefusedWhileBroadcasting,
            )));
        }
        if no_trzsz {
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::NoTrzsz,
            )));
        }
        if let Some(Ended {
            protocol,
            outcome: Outcome::Failed(error),
        }) = &ended
            && !refused
        {
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::Failed {
                    protocol: *protocol,
                    error: error.clone(),
                },
            )));
        }
        if started.is_some() || ended.is_some() {
            // The cursor and the view come back with the terminal's own output.
            cx.notify();
        }
        if self.inband.needs_ticks() {
            self.schedule_inband_tick(cx);
        }
        terminal
    }

    /// Keeps the transfer's clock running while it needs one.
    fn schedule_inband_tick(&mut self, cx: &mut Context<Self>) {
        if self.inband_tick.is_some() {
            return;
        }
        let executor = cx.background_executor().clone();
        self.inband_tick = Some(cx.spawn(async move |this, cx| {
            loop {
                executor.timer(TICK).await;
                let more = this
                    .update(cx, |pane, cx| pane.inband_tick_now(cx))
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
            let _ = this.update(cx, |pane, _cx| pane.inband_tick = None);
        }));
    }

    /// One tick: the answers from the transfer list, the timeouts, and output held
    /// back that nothing completed. Returns whether another tick is needed.
    fn inband_tick_now(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.state.accepts_input() {
            return false;
        }
        self.inband.set_session(self.tag.session);
        let commands = self.inband.commands();
        self.show_inband(commands, cx);
        let now = cx.background_executor().now();
        let step = self.inband.tick(now);
        self.show_inband(step, cx);
        self.inband.needs_ticks()
    }

    /// Reads what the user did in the transfer list (a cancel, an overwrite answer)
    /// at once, rather than at the next tick.
    pub fn inband_commands(&mut self, cx: &mut Context<Self>) {
        self.inband.set_session(self.tag.session);
        let step = self.inband.commands();
        self.show_inband(step, cx);
    }

    /// The files the user chose for the upload the remote end waits for; `None` (the
    /// dialog was cancelled) cancels the remote end.
    pub fn inband_upload_chosen(&mut self, paths: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        self.inband.set_session(self.tag.session);
        let step = self.inband.choose_upload(paths);
        self.show_inband(step, cx);
    }

    /// The window offers where received files go: the folder the user saved into
    /// last time. The pane shows it until the user takes it or picks another.
    pub fn offer_save_location(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        self.inband.offer_save_location(directory);
        cx.notify();
    }

    /// Where the received files go; `None` (the folder dialog was cancelled) cancels
    /// the remote end.
    pub fn inband_save_location(&mut self, directory: Option<PathBuf>, cx: &mut Context<Self>) {
        self.inband.set_session(self.tag.session);
        let step = self.inband.confirm_save_location(directory);
        self.show_inband(step, cx);
    }

    /// Stops the transfer, or the trzsz upload still waiting for its handshake.
    pub fn cancel_inband(&mut self, cx: &mut Context<Self>) {
        self.inband.set_session(self.tag.session);
        let step = self.inband.cancel();
        self.show_inband(step, cx);
    }

    /// Sends `paths` with trzsz: types `trz` (or `trz -d` for a directory) and answers
    /// its handshake with them. The pane says so when `trz` never answers.
    pub fn start_trzsz_upload(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || !self.state.accepts_input() {
            return;
        }
        if self.broadcasting {
            // The command would reach every member of the group (R1).
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::RefusedWhileBroadcasting,
            )));
            return;
        }
        if self.alternate_screen() && !self.inband.is_engaged() {
            // A full-screen program (an editor, a pager) has the keyboard: `trz` would
            // be typed into it rather than run by the shell (R8).
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::FullScreen,
            )));
            return;
        }
        let now = cx.background_executor().now();
        let Some(command) = self.inband.start_trz(paths, now) else {
            cx.emit(PaneRequest::Inband(InbandRequest::Notice(
                InbandNotice::Busy,
            )));
            return;
        };
        self.write_input(command.as_bytes(), cx);
        self.schedule_inband_tick(cx);
        cx.notify();
    }

    /// A key while a transfer runs: Escape and Ctrl+C stop it, Enter takes the offered
    /// save location, and every other key is kept from the remote program. Returns
    /// whether the key was the transfer's.
    pub(super) fn inband_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if !self.inband.is_active()
            || !self.state.accepts_input()
            || self.search_captures_keyboard()
        {
            return false;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let bare = modifiers.number_of_modifiers() == 0;
        let control_c = keystroke.key == "c"
            && modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.shift;
        if (keystroke.key == "escape" && bare) || control_c {
            self.cancel_inband(cx);
            return true;
        }
        if keystroke.key == "enter" && bare && !event.is_held {
            if let Some(directory) = self.inband.offered_location().map(PathBuf::from) {
                self.inband_save_location(Some(directory), cx);
            }
            return true;
        }
        // The window's own shortcuts stay the window's.
        !modifiers.platform
    }

    /// The line above the grid while a transfer runs: what it does and how to stop it,
    /// and the offered save location with its answers.
    pub(super) fn inband_strip(
        &self,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !self.state.accepts_input() || !self.inband.is_engaged() {
            return None;
        }
        let strings = crate::app::copy::inband_for(self.locale);
        let fill = crate::app::copy::fill;
        let protocol = match self.inband.protocol() {
            Some(Protocol::Zmodem) => "ZMODEM",
            Some(Protocol::Trzsz) | None => "trzsz",
        };
        let offered = self.inband.offered_location().map(PathBuf::from);
        let text = if !self.inband.is_active() {
            strings.strip_waiting_trz.to_owned()
        } else if self.inband.is_stopping() {
            fill(strings.strip_stopping, &[("protocol", protocol)])
        } else {
            match self.inband.question() {
                Some(Question::Upload { directory: false }) => {
                    fill(strings.strip_choose_files, &[("protocol", protocol)])
                }
                Some(Question::Upload { directory: true }) => {
                    fill(strings.strip_choose_directory, &[("protocol", protocol)])
                }
                Some(Question::SaveLocation) => match &offered {
                    Some(directory) => fill(
                        strings.strip_save_to,
                        &[
                            ("protocol", protocol),
                            ("dir", &directory.to_string_lossy()),
                        ],
                    ),
                    None => fill(strings.strip_waiting, &[("protocol", protocol)]),
                },
                None => {
                    let count = self.inband.file_count();
                    let template = match self.inband.direction() {
                        _ if count == 0 => strings.strip_waiting,
                        Some(Direction::Upload) => strings.strip_sending,
                        _ => strings.strip_receiving,
                    };
                    fill(
                        template,
                        &[("protocol", protocol), ("count", &count.to_string())],
                    )
                }
            }
        };
        let mut buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if let Some(directory) = offered {
            let chosen = directory.clone();
            buttons = buttons
                .child(
                    components::compact_button(
                        strings.save_here,
                        components::Variant::Primary,
                        metrics,
                    )
                    .id("terminal.inband.save")
                    .debug_selector(|| "terminal.inband.save".to_owned())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.inband_save_location(Some(chosen.clone()), cx);
                    })),
                )
                .child(
                    components::compact_button(
                        strings.choose_folder,
                        components::Variant::Secondary,
                        metrics,
                    )
                    .id("terminal.inband.choose")
                    .debug_selector(|| "terminal.inband.choose".to_owned())
                    .on_click(cx.listener(|_this, _event, _window, cx| {
                        cx.emit(PaneRequest::Inband(InbandRequest::ChooseSaveFolder));
                    })),
                );
        }
        if !self.inband.is_stopping() {
            buttons = buttons.child(
                components::compact_button(strings.cancel, components::Variant::Ghost, metrics)
                    .id("terminal.inband.cancel")
                    .debug_selector(|| "terminal.inband.cancel".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.cancel_inband(cx);
                    })),
            );
        }
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .px(metrics.scale(spacing::BASE))
                .py(metrics.scale(spacing::HALF))
                .bg(theme::swatch(shell_palette::CHROME))
                .border_b_1()
                .border_color(theme::faded(theme::swatch(shell_palette::BORDER), 0.8))
                .text_size(metrics.caption_size())
                .debug_selector(|| "terminal.inband".to_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .flex_1()
                        .min_w_0()
                        .child(components::loading_indicator(metrics))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(theme::swatch(shell_palette::TEXT_SECONDARY))
                                .debug_selector(|| "terminal.inband.text".to_owned())
                                .child(SharedString::from(text)),
                        ),
                )
                .child(buttons),
        )
    }
}
