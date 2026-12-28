//! Short messages about something that just happened, beside the current work area.
//!
//! A toast is for a result the user does not have to act on: a change applied, a
//! path copied, an upload started or that could not start. A success leaves after a few
//! seconds, a problem stays a little longer and can be closed at once, and the
//! pointer over the stack holds them while they are read. Anything the user must
//! answer stays where it belongs - in the dialog or beside the item - not here.
//!
//! Every toast speaks in the same tones as the status chips and banners, with the
//! same colours and the same icon per tone.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{Context, Div, SharedString, div};
use shellune_core::NoteId;

use super::ShelluneView;
use crate::app::components;
use crate::app::icons::Icon;
use crate::app::theme::{self, Tone, palette, spacing};

/// How long a success stays.
const SHORT: Duration = Duration::from_secs(4);
/// How long a warning stays.
const MEDIUM: Duration = Duration::from_secs(6);
/// How long a problem stays.
const LONG: Duration = Duration::from_secs(9);
/// How many toasts show at once; the one shown longest makes way for a newer.
const MOST: usize = 3;

/// One message in the corner.
#[derive(Clone, Debug)]
pub(super) struct Toast {
    id: u64,
    tone: Tone,
    title: String,
    copied: bool,
    detail: Option<String>,
    action: Option<ToastAction>,
    /// An approval has covered it since its time last started.
    covered: std::cell::Cell<bool>,
    /// An approval has covered it at some time, so a newer one makes it wait instead of
    /// taking it away unread.
    kept: std::cell::Cell<bool>,
    /// It is not drawn until one of those on screen leaves.
    waiting: bool,
}

/// What the one button on a toast does (ADR-3). Pressing it does the thing and takes
/// the toast away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// Saving or appending an AI reply to a note offers it (ADR-4).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum ToastAction {
    /// Show this note in the notes panel, or open the notes tool on it.
    OpenNote(NoteId),
}

/// The icon a tone carries, here and wherever a state is shown with an icon.
pub(super) fn tone_icon(tone: Tone) -> Icon {
    match tone {
        Tone::Positive => Icon::Check,
        Tone::Danger => Icon::AlertCircle,
        Tone::Warning => Icon::AlertTriangle,
        Tone::Neutral | Tone::Accent | Tone::Planned | Tone::Info => Icon::Info,
    }
}

impl ShelluneView {
    /// A value a person may want to paste elsewhere - an address, a path, a reason,
    /// a fingerprint - drawn in `base` and copied with one click.
    ///
    /// Text drawn by the shell cannot be dragged over and selected, so the values
    /// worth copying say so under the pointer and go to the clipboard whole, with a
    /// brief confirmation that never repeats clipboard contents.
    pub(super) fn copyable_text(
        &self,
        selector: &'static str,
        text: impl Into<String>,
        base: gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let text: String = text.into();
        let copied = text.clone();
        let hover = theme::swatch(palette::TEXT_PRIMARY);
        base.id(selector)
            .debug_selector(move || selector.to_owned())
            .cursor_pointer()
            .hover(move |style| style.text_color(hover).underline())
            .tooltip(crate::app::components::tooltip(
                crate::app::copy::ux().copy_click_hint,
            ))
            .on_click(cx.listener(move |view, _event, _window, cx| {
                cx.stop_propagation();
                view.copy_text(copied.clone(), cx);
            }))
            .child(gpui::SharedString::from(text))
    }

    /// Puts text on the clipboard and says so.
    pub(crate) fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.show_copied(cx);
    }

    pub(super) fn show_copied(&mut self, cx: &mut Context<Self>) {
        self.toast(
            Tone::Positive,
            crate::app::copy::ux().toast_copied,
            None,
            cx,
        );
    }

    /// Shows a message in the corner for a while, and says which one it was.
    ///
    /// The id lets a caller take the message away when what it describes stops being
    /// true, instead of leaving a note about a state that is over.
    pub(super) fn toast(
        &mut self,
        tone: Tone,
        title: impl Into<String>,
        detail: Option<String>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.toast_with_action(tone, title, detail, None, cx)
    }

    /// [`Self::toast`] with one button that acts on what the message is about, such
    /// as opening the note that was just saved (ADR-3).
    pub(crate) fn toast_with_action(
        &mut self,
        tone: Tone,
        title: impl Into<String>,
        detail: Option<String>,
        action: Option<ToastAction>,
        cx: &mut Context<Self>,
    ) -> u64 {
        let title = title.into();
        let copied = action.is_none() && title == crate::app::copy::ux().toast_copied;
        if copied && let Some(old) = self.toasts.iter().find(|t| t.copied) {
            self.dismiss_toast(old.id, cx);
        }
        let covers = self.approval_covers_toasts(cx);
        self.next_toast += 1;
        let id = self.next_toast;
        self.toasts.push(Toast {
            id,
            tone,
            title,
            copied,
            detail: if copied { None } else { detail },
            action,
            covered: std::cell::Cell::new(covers),
            kept: std::cell::Cell::new(covers),
            waiting: false,
        });
        if self.shown_toasts().count() > MOST
            && let Some(longest) = self.toasts.iter().position(|toast| !toast.waiting)
        {
            let toast = &mut self.toasts[longest];
            self.toast_cards_hovered.remove(&toast.id);
            if toast.kept.get() {
                toast.waiting = true;
                toast.covered.set(true);
            } else {
                self.toasts.remove(longest);
            }
        }
        let stay = match tone {
            _ if copied => Duration::from_secs(2),
            Tone::Danger => LONG,
            Tone::Warning => MEDIUM,
            _ => SHORT,
        };
        self.expire_toast(id, stay, cx);
        cx.notify();
        id
    }

    /// The toasts that have a place on screen, the one shown longest first; never more than
    /// [`MOST`].
    fn shown_toasts(&self) -> impl Iterator<Item = &Toast> {
        self.toasts.iter().filter(|toast| !toast.waiting)
    }

    /// Gives the places that toasts have left to those waiting, oldest first. Each goes
    /// behind those already shown, so that the next new one does not take its place at once.
    fn show_waiting_toasts(&mut self) {
        while self.shown_toasts().count() < MOST
            && let Some(next) = self.toasts.iter().position(|toast| toast.waiting)
        {
            let mut toast = self.toasts.remove(next);
            toast.waiting = false;
            self.toasts.push(toast);
        }
    }

    /// Whether the pointer is over the toast stack or any toast card.
    fn is_toasts_hovered(&self) -> bool {
        self.toasts_hovered || !self.toast_cards_hovered.is_empty()
    }

    /// Whether an approval over a dialog may be hiding the toasts.
    fn approval_covers_toasts(&self, cx: &gpui::App) -> bool {
        self.approval_over_toasts.get() && self.mcp_approval_open(cx)
    }

    /// Notes, for each frame, whether it draws an approval over the toasts.
    pub(super) fn note_approval_over_toasts(&self, over: bool, cx: &gpui::App) {
        self.approval_over_toasts.set(over);
        if self.approval_covers_toasts(cx) {
            for toast in &self.toasts {
                toast.covered.set(true);
                toast.kept.set(true);
            }
        }
    }

    /// Takes a toast away after `after`, or later while the pointer is over the
    /// stack. One that an approval covers, or that waits for a place, stays its full time
    /// once it is seen.
    fn expire_toast(&mut self, id: u64, after: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = after;
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |view, cx| {
                    let toast = view.toasts.iter().find(|t| t.id == id)?;
                    if toast.waiting || view.approval_covers_toasts(cx) {
                        return Some(Duration::from_millis(500));
                    }
                    if toast.covered.take() {
                        return Some(after);
                    }
                    if view.is_toasts_hovered() {
                        return Some(Duration::from_secs(2));
                    }
                    view.dismiss_toast(id, cx);
                    None
                });
                match next {
                    Ok(Some(next)) => wait = next,
                    _ => return,
                }
            }
        })
        .detach();
    }

    /// Does what a toast's button says, then takes the toast away.
    fn run_toast_action(&mut self, id: u64, action: ToastAction, cx: &mut Context<Self>) {
        self.dismiss_toast(id, cx);
        match action {
            ToastAction::OpenNote(note) => self.reveal_note(note, cx),
        }
    }

    /// Shows one note: in the session's notes panel when it is open, otherwise in the
    /// notes tool. A note that has been deleted since says so instead.
    pub(crate) fn reveal_note(&mut self, note: NoteId, cx: &mut Context<Self>) {
        if !self.notes_enabled() {
            return;
        }
        if self.notes.get(note).is_none() {
            let locale = self.workspace.locale();
            self.toast(
                Tone::Warning,
                crate::app::copy::notes_for(locale).problem_unknown,
                None,
                cx,
            );
            return;
        }
        // A draft with unsaved changes is not dropped behind the user's back: the
        // editor asks first and shows the note once the draft is discarded. A draft
        // that is not on screen (behind the AI tab, the files, another page or
        // dialog) is brought back - onto the side panel's Notes tab beside a
        // terminal, into the notes dialog elsewhere - so the question is seen.
        if self.notes_panel.editor.is_some() {
            if self.notes_draft_dirty(cx) {
                self.notes_ask_before(crate::app::notes::LeaveEditor::RevealNote(note), cx);
            } else {
                self.notes_leave_editor(crate::app::notes::LeaveEditor::RevealNote(note), cx);
            }
            return;
        }
        // Beside a terminal the note opens on the side panel's Notes tab, in its own
        // page of the panel; elsewhere in the notes dialog (ADR-1, ADR-3).
        if self.side_panel_context() {
            self.notes_panel.reset_transient();
            self.show_side_panel_tab(super::SessionSidePanel::Notes, cx);
        } else {
            self.open_notes_tool(cx);
        }
        // The note is shown whatever the list was narrowed to: by scope, tag or a
        // search that it does not match. The mirror is cleared first so the field's
        // observer finds nothing to change.
        self.notes_panel.scope_filter = crate::app::notes::NotesFilter::All;
        self.notes_panel.clear_tag_filters();
        self.notes_panel.query.clear();
        if let Some(field) = self.notes_panel.search.clone() {
            field.update(cx, |field, cx| {
                if !field.text().is_empty() {
                    field.set_text(String::new(), cx);
                }
            });
        }
        self.notes_panel.selected = Some(note);
        self.notes_panel.side_detail = Some(note);
        self.notes_panel.on_note_switched();
        cx.notify();
    }

    pub(super) fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        let before = self.toasts.len();
        self.toasts.retain(|toast| toast.id != id);
        self.toast_cards_hovered.remove(&id);
        self.show_waiting_toasts();
        if self.toasts.is_empty() {
            self.toasts_hovered = false;
            self.toast_cards_hovered.clear();
        }
        if self.toasts.len() != before {
            cx.notify();
        }
    }

    /// Dismisses the most recent toast, for Escape; returns whether one was dismissed.
    pub(super) fn dismiss_latest_toast(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(last) = self.shown_toasts().last().map(|toast| toast.id) else {
            return false;
        };
        self.dismiss_toast(last, cx);
        true
    }

    /// Keep notices that arrive during log browsing out of the way of the
    /// recording options and file actions. Details remain available on hover.
    pub(super) fn log_notices(&self, after: u64) -> Vec<gpui::Stateful<Div>> {
        let metrics = self.metrics();
        self.shown_toasts()
            .filter(|toast| toast.id > after)
            .enumerate()
            .map(|(index, toast)| {
                let text = SharedString::from(match &toast.detail {
                    Some(detail) => format!("{} · {detail}", toast.title),
                    None => toast.title.clone(),
                });
                div()
                    .id(("logs.notice", toast.id as usize))
                    .debug_selector(move || format!("logs.notice.{index}"))
                    .w_full()
                    .min_w_0()
                    .px(metrics.scale(spacing::BASE))
                    .pb(metrics.scale(spacing::TIGHT))
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(toast.tone.text())
                    .tooltip(components::tooltip(text.clone()))
                    .child(text)
            })
            .collect()
    }

    /// Keep the floating stack clear of a waiting approval, the editor's decisions, the
    /// serial toolbar and the Back button when a dock fills the window.
    pub(super) fn needs_inline_notices(&self, cx: &gpui::App) -> bool {
        if self.toasts.is_empty() {
            return false;
        }
        // A long request reaches down to where the stack stands, which would then lie over
        // Reject and Approve and take their presses (R9). So would the assistant's own
        // request, at the foot of its page.
        if self.mcp_approval_open(cx) || self.ai_page_review_drawn() {
            return true;
        }
        if self.workspace.destination() == crate::app::nav::Destination::Notes {
            return self.notes_panel.editor.is_some();
        }
        // A split keeps the serial toolbar visible when another leaf has focus.
        let layout = self.workspace.layout();
        self.shows_terminal(self.workspace.destination())
            && (self.right_dock_layout() == crate::app::workbench::RightDockLayout::NarrowFull
                || self
                    .active_pane()
                    .is_some_and(|pane| pane.read(cx).is_serial())
                || layout.active_tab().is_some_and(|tab| {
                    tab.zoomed().is_none()
                        && tab.pane_count() > 1
                        && self.workspace.sessions().items().iter().any(|session| {
                            matches!(session.kind(), shellune_core::SessionKind::Serial { .. })
                                && layout.tab_id_of_session(session.id()) == Some(tab.id())
                        })
                }))
    }

    /// The messages, newest at the bottom, in the corner above the page.
    pub(super) fn toast_stack(
        &self,
        inline: bool,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if self.toasts.is_empty()
            || (self.workspace.destination() == crate::app::nav::Destination::Logs
                && self.log_browser.is_some())
        {
            return None;
        }
        let metrics = self.metrics();
        let side = self.right_dock_layout() != crate::app::workbench::RightDockLayout::Hidden;
        // Lift the stack above the bottom session bar (and above the bottom drawer's
        // actual clamped/maximized rendered height when open) so a toast never covers
        // controls inside the drawer or bottom bar (R3).
        let base_clearance = metrics
            .hit_target()
            .max(metrics.scale(crate::app::terminal::SHELL_BAR_HEIGHT))
            + metrics.scale(spacing::SNUG);
        let bottom_clearance = base_clearance + self.bottom_drawer_rendered_height(window);
        let mut stack = div()
            .id("toasts")
            .debug_selector(|| "toasts".to_owned())
            .flex()
            .when(inline, |stack| {
                stack
                    .flex_none()
                    .items_center()
                    .w_full()
                    .bg(theme::swatch(palette::CHROME))
            })
            .when(!inline, |stack| {
                stack
                    .absolute()
                    .flex_col()
                    .items_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .when(side, |stack| stack.left(metrics.scale(spacing::LOOSE)))
                    .when(!side, |stack| stack.right(metrics.scale(spacing::LOOSE)))
                    .when(side && !self.side_panel_dock_capable(), |stack| {
                        stack.top(bottom_clearance + metrics.control_height())
                    })
                    .when(!side || self.side_panel_dock_capable(), |stack| {
                        stack.bottom(bottom_clearance)
                    })
            })
            .on_hover(cx.listener(|view, hovered: &bool, _window, cx| {
                view.toasts_hovered = *hovered;
                cx.notify();
            }));
        for (index, toast) in self.shown_toasts().enumerate() {
            let id = toast.id;
            let tone = toast.tone;
            let title = div()
                .debug_selector(move || format!("toast.{index}.title"))
                .child(SharedString::from(toast.title.clone()));
            let mut full_detail = toast
                .detail
                .as_deref()
                .filter(|detail| detail.chars().count() > 48 || detail.contains('\n'))
                .map(|detail| SharedString::from(detail.to_owned()));
            let action = toast.action.map(|action| {
                let label = match action {
                    ToastAction::OpenNote(_) => {
                        crate::app::copy::shared_for(self.workspace.locale()).toast_open_note
                    }
                };
                components::compact_button(label, components::Variant::Secondary, metrics)
                    .id(("toast.action", id as usize))
                    .debug_selector(move || format!("toast.action.{index}"))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        cx.stop_propagation();
                        view.run_toast_action(id, action, cx);
                    }))
                    .into_any_element()
            });
            let card = if inline {
                full_detail = Some(SharedString::from(match &toast.detail {
                    Some(detail) => format!("{} · {detail}", toast.title),
                    None => toast.title.clone(),
                }));
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .pl(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .text_color(tone.text())
                    .child(title.flex_1().min_w_0().truncate())
                    .children(action)
            } else if toast.copied {
                components::popover_surface()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .pl(metrics.space(spacing::SNUG))
                    .pr(metrics.space(spacing::HALF))
                    .py(metrics.space(spacing::HALF))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(crate::app::icons::icon(
                        Icon::Check,
                        metrics.small_icon_size(),
                        tone.text(),
                    ))
                    .child(title)
            } else {
                components::toast_with_action(
                    tone,
                    tone_icon(tone),
                    title,
                    toast.detail.clone().map(SharedString::from),
                    action,
                    metrics,
                )
            }
            .id(("toast", id as usize))
            .debug_selector(move || format!("toast.{index}"))
            .occlude()
            .when_some(full_detail, |card, detail| {
                card.tooltip(components::tooltip(detail))
            })
            .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                if *hovered {
                    view.toast_cards_hovered.insert(id);
                } else {
                    view.toast_cards_hovered.remove(&id);
                }
                cx.notify();
            }))
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .flex_none()
                    .size(metrics.hit_target())
                    .id(("toast.close", id as usize))
                    .debug_selector(move || format!("toast.close.{index}"))
                    .tooltip(components::tooltip(crate::app::copy::ux().toast_dismiss))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.dismiss_toast(id, cx);
                    })),
            );
            stack = stack.child(card);
        }
        Some(stack)
    }

    /// The toasts on screen, oldest first, for a test.
    #[cfg(test)]
    pub fn toast_titles(&self) -> Vec<String> {
        self.shown_toasts()
            .map(|toast| toast.title.clone())
            .collect()
    }

    /// The tone and title of every toast on screen, oldest first, for a test.
    #[cfg(test)]
    pub fn toast_entries(&self) -> Vec<(Tone, String)> {
        self.shown_toasts()
            .map(|toast| (toast.tone, toast.title.clone()))
            .collect()
    }

    /// Detail body of the most recently shown toast, for security tests asserting
    /// no secret was echoed into corner notifications.
    #[cfg(test)]
    pub(super) fn last_toast_detail(&self) -> Option<String> {
        self.toasts.last().and_then(|toast| toast.detail.clone())
    }

    #[cfg(test)]
    pub(crate) fn clear_toasts_for_test(&mut self, cx: &mut Context<Self>) {
        while self.dismiss_latest_toast(cx) {}
    }

    /// The title and detail of every toast, also one waiting for a place, oldest first,
    /// for tests.
    #[cfg(test)]
    pub(crate) fn toasts_for_test(&self) -> Vec<(String, Option<String>)> {
        self.toasts
            .iter()
            .map(|toast| (toast.title.clone(), toast.detail.clone()))
            .collect()
    }
}
