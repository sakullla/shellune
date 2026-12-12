//! Broadcast input (R1): what the user types, pastes or inserts in one terminal of a
//! tab, sent to the other terminals of that tab the user chose.
//!
//! The window keeps the groups and a pane only knows whether it is in one. Input is
//! passed on before it is encoded ([`BroadcastInput`]), so every member writes it with
//! the cursor-key and paste modes its own program set. Nothing is saved and nothing is
//! queued: a member whose session is not live is skipped and is not sent what it
//! missed once it is back, and a group ends with its tab, when the tab moves to another
//! window, or when fewer than two of its panes are left.

use std::collections::BTreeSet;

use gpui::prelude::*;
use gpui::{Context, Div, Entity, KeyDownEvent, SharedString, Window, div, px};
use shellune_core::{SessionId, SessionKind, TabId};

use super::ShelluneView;
use super::shell::{ModalBehaviour, ModalContent};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::layout::{Leaf, Node};
use crate::app::terminal::{BroadcastInput, TerminalPane};
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

/// The height of a broadcast mark, in logical pixels before zoom: a chip's height.
const BADGE_HEIGHT: f32 = 20.0;

/// The edge of the icon inside a broadcast mark.
const BADGE_ICON: f32 = 12.0;

/// How opaque a focus-mode corner mark is drawn while the pointer rests on it: faint
/// enough to read the grid text behind it, still there to say the pane broadcasts.
const CORNER_MARK_HOVER_OPACITY: f32 = 0.2;

/// How much more readily a pane's name and its "Active" chip give way than the
/// broadcast mark beside them, as a flex-shrink factor: in a narrow pane head they
/// shorten first, so the mark - and the count the pane with the keys shows - stays
/// whole for as long as the head has room for it (R1).
const BROADCAST_YIELD: f32 = 1000.0;

/// How one part of a broadcast mark gives way when its pane head is narrow (R1).
#[derive(Clone, Copy)]
enum Give {
    /// Shortens first, as readily as the pane's name: the leading words.
    First,
    /// Shortens once the leading words are gone: the unit after the count.
    Last,
    /// Never shortens: the count and the skipped state.
    Never,
}

impl Give {
    /// The last part of the debug selector of a part of the mark.
    fn part(self) -> &'static str {
        match self {
            Self::First => "lead",
            Self::Last => "unit",
            Self::Never => "count",
        }
    }
}

/// Lets a pane head item give way before the broadcast mark (R1).
pub(super) fn yields_to_broadcast<E: Styled>(mut element: E) -> E {
    element.style().flex_shrink = Some(BROADCAST_YIELD);
    element
}

/// One tab's broadcast group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BroadcastGroup {
    /// The tab the group belongs to; its members are panes of this tab only.
    tab: TabId,
    /// The sessions that send and receive. Never a remote desktop.
    members: BTreeSet<SessionId>,
}

impl BroadcastGroup {
    /// Whether `id` sends and receives in this group.
    pub(crate) fn has(&self, id: SessionId) -> bool {
        self.members.contains(&id)
    }

    /// How many panes are in the group.
    pub(crate) fn len(&self) -> usize {
        self.members.len()
    }
}

/// The open member picker of one tab's group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BroadcastPicker {
    /// The tab whose panes are listed.
    tab: TabId,
    /// The row the keyboard is on.
    cursor: usize,
    /// Why the last change was refused, shown under the rows until the next change.
    refused: bool,
}

/// One row of the member picker: one pane of the tab, in the order the tab draws them.
struct PickerRow {
    /// The session in the pane; `None` for a pane that was never started.
    session: Option<SessionId>,
    /// What the pane is called on its own header.
    name: String,
    /// Where the pane sits in the tab and, when it has one, the address it shows, so
    /// two panes of the same shell or host are told apart.
    place: String,
    /// Whether the pane can be in the group at all.
    selectable: bool,
    /// Whether it is in the group now.
    member: bool,
    /// Why it cannot be chosen, or that it would be skipped now.
    note: Option<&'static str>,
}

impl ShelluneView {
    /// Whether a session can send and receive broadcast input: any terminal, local, SSH,
    /// Telnet or serial, but never a remote desktop, whose keys are not a terminal's.
    fn broadcast_capable(&self, id: SessionId) -> bool {
        self.workspace.session(id).is_some_and(|session| {
            !matches!(
                session.kind(),
                SessionKind::Rdp { .. } | SessionKind::Vnc { .. }
            )
        })
    }

    /// The terminal sessions of one tab, in the order its panes are drawn.
    fn broadcast_candidates(&self, tab: TabId) -> Vec<SessionId> {
        self.workspace
            .layout()
            .tab(tab)
            .map(|tab| {
                tab.session_ids()
                    .into_iter()
                    .filter(|id| self.broadcast_capable(*id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The broadcast group of one tab, when it has one.
    pub(super) fn broadcast_group(&self, tab: TabId) -> Option<&BroadcastGroup> {
        self.broadcasts.iter().find(|group| group.tab == tab)
    }

    /// The broadcast group a session sends and receives in, when it is in one.
    pub(super) fn broadcast_group_of(&self, id: SessionId) -> Option<&BroadcastGroup> {
        self.broadcasts.iter().find(|group| group.has(id))
    }

    /// Whether one tab could start broadcasting: it holds two terminals at least.
    pub(super) fn broadcast_possible(&self, tab: TabId) -> bool {
        self.broadcast_candidates(tab).len() >= 2
    }

    /// Starts broadcast input in the tab on screen, or stops it there (R1).
    ///
    /// This is the shortcut and the palette entry: starting selects every terminal of
    /// the tab and opens the picker, so the members can be changed at once with the
    /// keyboard; stopping ends the group and writes nothing anywhere.
    pub(super) fn toggle_active_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.workspace.layout().active_tab_id() else {
            return;
        };
        if self.broadcast_group(tab).is_some() {
            self.stop_broadcast(tab, window, cx);
        } else {
            self.start_broadcast(tab, window, cx);
        }
    }

    /// Opens the member picker of the broadcast in the tab on screen, starting the
    /// broadcast first when there is none.
    pub(super) fn choose_active_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.workspace.layout().active_tab_id() {
            self.start_broadcast(tab, window, cx);
        }
    }

    /// Starts broadcast input in `tab` with all of its terminals, and opens the picker.
    ///
    /// A tab with a group already only opens the picker. A tab with fewer than two
    /// terminals says why nothing started.
    pub(super) fn start_broadcast(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.broadcast_group(tab).is_none() {
            let members: BTreeSet<SessionId> = self.broadcast_candidates(tab).into_iter().collect();
            if members.len() < 2 {
                let title = copy::broadcast_for(self.workspace.locale()).too_few;
                self.toast(Tone::Warning, title, None, cx);
                return;
            }
            self.broadcasts.push(BroadcastGroup { tab, members });
            self.settle_broadcasts(cx);
        }
        self.open_broadcast_picker(tab, window, cx);
    }

    /// Ends the broadcast of `tab`. Nothing is sent and nothing is kept.
    pub(super) fn stop_broadcast(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.broadcasts.retain(|group| group.tab != tab);
        if self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| picker.tab == tab)
        {
            self.close_broadcast_picker(window, cx);
        }
        self.settle_broadcasts(cx);
        cx.notify();
    }

    /// Drops the group of a tab that leaves this window, and the marks of its panes,
    /// before the panes go: a moved tab arrives in the other window broadcasting
    /// nothing (R1).
    pub(super) fn end_broadcast_of_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let Some(index) = self.broadcasts.iter().position(|group| group.tab == tab) else {
            return;
        };
        let group = self.broadcasts.remove(index);
        if self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| picker.tab == tab)
        {
            self.broadcast_picker = None;
            self.restore_focus_pending = true;
        }
        let panes: Vec<Entity<TerminalPane>> = group
            .members
            .iter()
            .filter_map(|id| self.pane_for(*id).cloned())
            .collect();
        for pane in panes {
            pane.update(cx, |pane, cx| pane.set_broadcasting(false, cx));
        }
        cx.notify();
    }

    /// Hands what the user gave one member to every other member of its group (R1).
    ///
    /// Each receiver encodes the input itself; one that is not live takes nothing,
    /// which is what "skipped" means: it is not kept for later.
    pub(super) fn broadcast_from(
        &mut self,
        from: SessionId,
        input: &BroadcastInput,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.broadcast_group_of(from) else {
            return;
        };
        let order = self
            .workspace
            .layout()
            .tab(group.tab)
            .map(|tab| tab.session_ids())
            .unwrap_or_default();
        let receivers: Vec<Entity<TerminalPane>> = order
            .into_iter()
            .filter(|id| *id != from && group.has(*id))
            .filter_map(|id| self.pane_for(id).cloned())
            .collect();
        for pane in receivers {
            pane.update(cx, |pane, cx| {
                pane.receive_broadcast(input, cx);
            });
        }
    }

    /// Whether the groups or the marks of the panes no longer agree with the tabs.
    ///
    /// The render asks this every frame: a pane closed, a session gone or a tab moved
    /// away is noticed wherever it happened, and the work is then done outside the
    /// frame by [`Self::settle_broadcasts`].
    pub(super) fn broadcasts_out_of_step(&self, cx: &gpui::App) -> bool {
        let layout = self.workspace.layout();
        let stale_group = self.broadcasts.iter().any(|group| {
            let Some(tab) = layout.tab(group.tab) else {
                return true;
            };
            let sessions = tab.session_ids();
            group.members.len() < 2 || group.members.iter().any(|id| !sessions.contains(id))
        });
        let stale_picker = self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| self.broadcast_group(picker.tab).is_none());
        let stale_mark = self.panes.iter().any(|open| {
            open.content.terminal().is_some_and(|pane| {
                pane.read(cx).is_broadcasting()
                    != self.broadcast_group_of(open.tag.session).is_some()
            })
        });
        stale_group || stale_picker || stale_mark
    }

    /// Brings the groups and the marks back in line with the tabs (R1).
    ///
    /// A member that left its tab - closed, or gone with the session - leaves the group;
    /// a group left with fewer than two panes ends and says so; a group whose tab is
    /// gone ends quietly, because the tab went with it. Every terminal is then told
    /// whether it is in a group.
    pub(super) fn settle_broadcasts(&mut self, cx: &mut Context<Self>) {
        let layout = self.workspace.layout();
        let mut shrank = false;
        self.broadcasts.retain_mut(|group| {
            let Some(tab) = layout.tab(group.tab) else {
                return false;
            };
            let sessions = tab.session_ids();
            group.members.retain(|id| sessions.contains(id));
            if group.members.len() < 2 {
                shrank = true;
                return false;
            }
            true
        });
        if self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| self.broadcast_group(picker.tab).is_none())
        {
            self.broadcast_picker = None;
            self.restore_focus_pending = true;
        }
        let changes: Vec<(Entity<TerminalPane>, bool)> = self
            .panes
            .iter()
            .filter_map(|open| {
                let pane = open.content.terminal()?;
                let on = self.broadcast_group_of(open.tag.session).is_some();
                (pane.read(cx).is_broadcasting() != on).then(|| (pane.clone(), on))
            })
            .collect();
        for (pane, on) in changes {
            pane.update(cx, |pane, cx| pane.set_broadcasting(on, cx));
        }
        if shrank {
            let title = copy::broadcast_for(self.workspace.locale()).ended;
            self.toast(Tone::Neutral, title, None, cx);
        }
        cx.notify();
    }

    /// Adds a pane to its tab's group, or takes it out (R1).
    ///
    /// A remote desktop and a pane that was never started cannot be chosen. Taking out
    /// a member that would leave one alone is refused with the way to stop instead: a
    /// group of one would broadcast to nobody while still marking the pane.
    fn toggle_broadcast_member(&mut self, tab: TabId, id: SessionId, cx: &mut Context<Self>) {
        if !self.broadcast_capable(id) || !self.broadcast_candidates(tab).contains(&id) {
            return;
        }
        let Some(group) = self.broadcasts.iter_mut().find(|group| group.tab == tab) else {
            return;
        };
        let refused = if group.members.contains(&id) {
            if group.members.len() <= 2 {
                true
            } else {
                group.members.remove(&id);
                false
            }
        } else {
            group.members.insert(id);
            false
        };
        if let Some(picker) = self.broadcast_picker.as_mut() {
            picker.refused = refused;
        }
        self.settle_broadcasts(cx);
    }

    /// Opens the member picker of `tab`'s group, with the keyboard on its first row.
    fn open_broadcast_picker(&mut self, tab: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.session_menu = None;
        self.session_more = None;
        if self.broadcast_picker.is_none() {
            self.remember_focus(window, cx);
        }
        self.broadcast_picker = Some(BroadcastPicker {
            tab,
            cursor: 0,
            refused: false,
        });
        window.focus(&self.broadcast_focus);
        cx.notify();
    }

    /// Closes the member picker and gives the keyboard back. The group stays as it is.
    pub(super) fn close_broadcast_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.broadcast_picker.take().is_some() {
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Whether the member picker is open.
    pub(super) fn broadcast_picker_open(&self) -> bool {
        self.broadcast_picker.is_some()
    }

    /// The rows of the picker of `tab`: every pane of the tab, in the order it is drawn.
    fn broadcast_rows(&self, tab: TabId, cx: &gpui::App) -> Vec<PickerRow> {
        let strings = copy::broadcast_for(self.workspace.locale());
        let Some(layout_tab) = self.workspace.layout().tab(tab) else {
            return Vec::new();
        };
        let mut leaves = Vec::new();
        leaves_of(layout_tab.root(), &mut leaves);
        let group = self.broadcast_group(tab);
        leaves
            .into_iter()
            .enumerate()
            .map(|(index, leaf)| {
                let (name, detail, _, _) = self.leaf_identity(leaf);
                let position = copy::fill(
                    strings.picker_position,
                    &[("position", &(index + 1).to_string())],
                );
                let place = match detail {
                    Some(detail) => format!("{position} \u{b7} {detail}"),
                    None => position,
                };
                let session = leaf.session();
                let capable = session.is_some_and(|id| self.broadcast_capable(id));
                let member = session.is_some_and(|id| group.is_some_and(|group| group.has(id)));
                let desktop = session.is_some_and(|id| !self.broadcast_capable(id))
                    || matches!(
                        leaf.target(),
                        shellune_core::PaneTarget::Rdp { .. }
                            | shellune_core::PaneTarget::Vnc { .. }
                    );
                let note = if desktop {
                    Some(strings.picker_desktop)
                } else if session.is_none() {
                    Some(strings.picker_pending)
                } else if member && !session.is_some_and(|id| self.broadcast_live(id, cx)) {
                    Some(strings.picker_skipped)
                } else {
                    None
                };
                PickerRow {
                    session,
                    name,
                    place,
                    selectable: capable && !desktop,
                    member,
                    note,
                }
            })
            .collect()
    }

    /// Whether a member would take input now: its terminal is there and live.
    fn broadcast_live(&self, id: SessionId, cx: &gpui::App) -> bool {
        self.pane_for(id)
            .is_some_and(|pane| pane.read(cx).state().accepts_input())
    }

    /// The keys of the member picker: the arrows walk the rows, Space or Enter ticks
    /// one, Escape closes. Every key is spent here, so nothing reaches a terminal behind
    /// the picker.
    fn broadcast_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.broadcast_picker.clone() else {
            return;
        };
        let modifiers = &event.keystroke.modifiers;
        // A shortcut of the window - stopping the broadcast with its own key - goes
        // through untouched; the picker answers only plain keys.
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let rows = self.broadcast_rows(picker.tab, cx);
        let count = rows.len();
        let cursor = picker.cursor.min(count.saturating_sub(1));
        let next = match event.keystroke.key.as_str() {
            "down" => Some(crate::app::palette::step(cursor, 1, count)),
            "up" => Some(crate::app::palette::step(cursor, -1, count)),
            "home" => Some(0),
            "end" => Some(count.saturating_sub(1)),
            "space" | "enter" => {
                if !event.is_held
                    && let Some(id) = rows
                        .get(cursor)
                        .filter(|row| row.selectable)
                        .and_then(|row| row.session)
                {
                    self.toggle_broadcast_member(picker.tab, id, cx);
                }
                None
            }
            "escape" => {
                self.close_broadcast_picker(window, cx);
                cx.stop_propagation();
                return;
            }
            "tab" => return,
            _ => None,
        };
        if let (Some(next), Some(picker)) = (next, self.broadcast_picker.as_mut()) {
            picker.cursor = next;
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The member picker of one tab's group, as a dialog (R1).
    ///
    /// Every pane of the tab is a row, so the picker says which panes are left out and
    /// why: a remote desktop is listed and cannot be ticked, and a member that is not
    /// connected says it will be skipped. The keyboard ticks rows with Space; the two
    /// buttons stop the broadcast or keep it.
    pub(super) fn broadcast_picker_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let picker = self.broadcast_picker.as_ref()?;
        let tab = picker.tab;
        self.broadcast_group(tab)?;
        let metrics = self.metrics();
        let strings = copy::broadcast_for(self.workspace.locale());
        let rows = self.broadcast_rows(tab, cx);
        let cursor = picker.cursor.min(rows.len().saturating_sub(1));
        let (header, subtitle) = self.modal_header(
            Some(Icon::Broadcast),
            strings.picker_title.to_owned(),
            Some(strings.picker_hint.to_owned()),
            "broadcast.picker.close",
            cx,
            |this, cx| {
                if this.broadcast_picker.take().is_some() {
                    this.restore_focus_pending = true;
                    cx.notify();
                }
            },
        );
        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(|| "broadcast.picker.rows".to_owned());
        for (index, row) in rows.iter().enumerate() {
            list = list.child(self.broadcast_picker_row(
                tab,
                index,
                row,
                index == cursor,
                metrics,
                cx,
            ));
        }
        let hint = |keys: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE + 1.0))
                .child(components::kbd(keys, metrics))
                .child(label)
        };
        let keys = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::SNUG))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(hint("\u{2191}\u{2193}", strings.picker_key_move))
            .child(hint("Space", strings.picker_key_toggle))
            .child(hint("Esc", strings.picker_key_done));
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .px(metrics.scale(spacing::LOOSE))
            .pb(metrics.scale(spacing::LOOSE))
            .track_focus(&self.broadcast_focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.broadcast_picker_key(event, window, cx);
            }))
            .child(list)
            .when(picker.refused, |body| {
                body.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .debug_selector(|| "broadcast.picker.refused".to_owned())
                        .child(strings.picker_keep_two),
                )
            })
            .child(keys)
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .child(self.text_button(
                SharedString::from("broadcast.picker.stop"),
                strings.stop,
                Variant::Ghost,
                cx,
                move |this, cx| {
                    this.broadcasts.retain(|group| group.tab != tab);
                    this.broadcast_picker = None;
                    this.restore_focus_pending = true;
                    this.settle_broadcasts(cx);
                },
            ))
            .child(self.text_button(
                SharedString::from("broadcast.picker.done"),
                strings.picker_done,
                Variant::Primary,
                cx,
                |this, cx| {
                    if this.broadcast_picker.take().is_some() {
                        this.restore_focus_pending = true;
                        cx.notify();
                    }
                },
            ));
        Some(self.modal_with(
            window,
            "broadcast.picker",
            520.0,
            ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
            ModalBehaviour::default(),
        ))
    }

    /// One row of the member picker: a box, the pane's name, where it sits and what it
    /// is connected to and, when it has one, why it cannot be chosen or that it would be
    /// skipped.
    fn broadcast_picker_row(
        &self,
        tab: TabId,
        index: usize,
        row: &PickerRow,
        on_keyboard: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let selector = format!("broadcast.picker.row.{index}");
        let hover = theme::swatch(palette::SURFACE_HOVER);
        let session = row.session.filter(|_| row.selectable);
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector({
                let selector = selector.clone();
                move || selector.clone()
            })
            .group(components::CHECK_GROUP)
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .min_h(metrics.hit_target())
            .px(metrics.scale(spacing::TIGHT + 2.0))
            .py(metrics.scale(spacing::HALF))
            .rounded(px(radius::SMALL))
            .when(on_keyboard, |row| {
                row.bg(theme::swatch(palette::SURFACE_SELECTED))
            })
            .when(row.selectable, |row| {
                row.cursor_pointer().hover(move |style| style.bg(hover))
            })
            .when_some(session, |row, id| {
                row.on_click(cx.listener(move |this, _event, _window, cx| {
                    if let Some(picker) = this.broadcast_picker.as_mut() {
                        picker.cursor = index;
                    }
                    this.toggle_broadcast_member(tab, id, cx);
                }))
            })
            .child({
                let ticked = if row.member { "on" } else { "off" };
                div()
                    .flex_none()
                    .when(!row.selectable, |boxed| boxed.opacity(0.45))
                    .debug_selector(move || format!("broadcast.picker.box.{index}.{ticked}"))
                    .child(components::checkbox_box(row.member, metrics))
            })
            // The name keeps one line and the reason wraps under it, so a long reason
            // in a narrow window grows the row downwards instead of squeezing the name.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(if row.selectable {
                                palette::TEXT_PRIMARY
                            } else {
                                palette::TEXT_MUTED
                            }))
                            .child(SharedString::from(row.name.clone())),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(move || format!("broadcast.picker.place.{index}"))
                            .child(SharedString::from(row.place.clone())),
                    )
                    .children(row.note.map(|note| {
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(move || format!("broadcast.picker.note.{index}"))
                            .child(note)
                    })),
            )
    }

    /// How far input given in a group reaches now: its members that are live, and all
    /// of its members. A member that is not live is skipped, so it is not counted as
    /// reached (R1).
    pub(super) fn broadcast_reach(&self, group: &BroadcastGroup, cx: &gpui::App) -> (usize, usize) {
        let live = group
            .members
            .iter()
            .filter(|id| self.broadcast_live(**id, cx))
            .count();
        (live, group.len())
    }

    /// The number a mark gives for how far input reaches: "3" when every member is
    /// live, "2/3" when one of three is skipped (R1).
    pub(super) fn broadcast_reach_number(&self, group: &BroadcastGroup, cx: &gpui::App) -> String {
        match self.broadcast_reach(group, cx) {
            (live, total) if live == total => total.to_string(),
            (live, total) => format!("{live}/{total}"),
        }
    }

    /// Says how far input given in a group reaches: `whole` when every member is
    /// live, `partial` ("2 of 3") when some are skipped (R1).
    fn broadcast_reach_label(
        &self,
        group: &BroadcastGroup,
        whole: &str,
        partial: &str,
        cx: &gpui::App,
    ) -> String {
        let (live, total) = self.broadcast_reach(group, cx);
        let total_text = total.to_string();
        if live == total {
            copy::fill(whole, &[("count", &total_text)])
        } else {
            copy::fill(
                partial,
                &[("live", &live.to_string()), ("count", &total_text)],
            )
        }
    }

    /// What the paste dialog of `id` says about where a broadcast paste goes, when the
    /// paste waiting in `pane` answers for its group (R1).
    pub(super) fn broadcast_paste_receivers(
        &self,
        id: SessionId,
        pane: &Entity<TerminalPane>,
        cx: &gpui::App,
    ) -> Option<String> {
        if !pane.read(cx).pending_paste_broadcasts() {
            return None;
        }
        let group = self.broadcast_group_of(id)?;
        let strings = copy::broadcast_for(self.workspace.locale());
        Some(self.broadcast_reach_label(
            group,
            strings.paste_receivers,
            strings.paste_receivers_partial,
            cx,
        ))
    }

    /// The mark a member's pane carries (R1): an icon and words, never a colour alone.
    /// The pane the keys are in says how many panes its input reaches - only the live
    /// ones, "2/3" when one of three is skipped; a member that is not connected says
    /// it is skipped.
    ///
    /// The mark is the last thing on a pane head to give way: the pane's name and its
    /// "Active" chip yield first ([`BROADCAST_YIELD`]). When the mark itself has to
    /// shorten, its leading words go and the count or the state after them stays: only
    /// a head too narrow for the icon, that tail and the pane's own buttons cuts it.
    pub(super) fn broadcast_badge(
        &self,
        session: SessionId,
        active: bool,
        cx: &gpui::App,
    ) -> Option<gpui::Stateful<Div>> {
        let group = self.broadcast_group_of(session)?;
        let strings = copy::broadcast_for(self.workspace.locale());
        let metrics = self.metrics();
        let live = self.broadcast_live(session, cx);
        // The words of the mark, in the order they are drawn, each with how it gives
        // way in a narrow head.
        let (segments, tone, tip, state): (Vec<(String, Give)>, Tone, SharedString, &str) = if !live
        {
            (
                vec![
                    (strings.badge_member.to_owned(), Give::First),
                    (strings.badge_skipped.to_owned(), Give::Never),
                ],
                Tone::Neutral,
                SharedString::from(strings.badge_skipped_tip),
                "skipped",
            )
        } else if active {
            let (reached, _) = self.broadcast_reach(group, cx);
            (
                vec![
                    (strings.badge_focus_lead.to_owned(), Give::First),
                    (self.broadcast_reach_number(group, cx), Give::Never),
                    (strings.badge_focus_unit.to_owned(), Give::Last),
                ],
                Tone::Warning,
                SharedString::from(copy::fill(
                    strings.badge_focus_tip,
                    &[("count", &reached.to_string())],
                )),
                "focus",
            )
        } else {
            (
                vec![(strings.badge_member.to_owned(), Give::First)],
                Tone::Warning,
                SharedString::from(strings.badge_tip),
                "member",
            )
        };
        let parts = segments.len();
        let badge = div()
            .id(SharedString::from(format!("pane.broadcast.{session:?}")))
            .debug_selector(move || format!("pane.broadcast.{state}"))
            .flex()
            .flex_initial()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .h(metrics.scale(BADGE_HEIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .rounded_full()
            .bg(tone.chip_background())
            .border_1()
            .border_color(theme::faded(tone.text(), 0.16))
            .text_size(metrics.caption_size())
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(tone.text())
            .tooltip(components::tooltip(tip))
            .child(
                div()
                    .flex_none()
                    .mr(metrics.scale(spacing::NARROW))
                    .child(icons::icon(
                        Icon::Broadcast,
                        metrics.scale(BADGE_ICON),
                        tone.text(),
                    )),
            )
            .children(
                segments
                    .into_iter()
                    .enumerate()
                    .map(move |(index, (text, give))| {
                        let last = index + 1 == parts;
                        let part = give.part();
                        // The space between two parts belongs to the part that gives way, so
                        // it goes with that part instead of being kept as a gap beside a part
                        // that has shrunk to nothing.
                        let text = match give {
                            Give::First if !last => format!("{text}\u{a0}"),
                            Give::Last => format!("\u{a0}{text}"),
                            _ => text,
                        };
                        let segment = div()
                            .debug_selector(move || format!("pane.broadcast.{state}.{part}"))
                            .child(SharedString::from(text));
                        match give {
                            Give::Never => segment.flex_none().whitespace_nowrap(),
                            Give::Last => segment.flex_initial().min_w_0().truncate(),
                            Give::First => {
                                yields_to_broadcast(segment.flex_initial().min_w_0().truncate())
                            }
                        }
                    }),
            );
        Some(badge)
    }

    /// The broadcast mark of a member pane in focus mode, where pane heads are hidden
    /// (R1).
    ///
    /// It floats in the top-right corner of the grid's frame, inside the strip every
    /// terminal keeps clear of its overlays in focus mode, so it covers no overlay of
    /// the terminal and the grid keeps its size: turning broadcast on or off never
    /// resizes a session. A terminal draws it under its banner, so a skipped member's
    /// Reconnect, Details and close stay in view and in reach.
    ///
    /// It takes no clicks from what lies under it: a selection or a click on the
    /// grid's first rows goes through, and with the pointer on it the mark fades so the
    /// text behind it can be read. Its tooltip still answers.
    pub(super) fn broadcast_corner_mark(
        &self,
        session: SessionId,
        active: bool,
        cx: &gpui::App,
    ) -> Option<Div> {
        let badge = self.broadcast_badge(session, active, cx)?;
        let metrics = self.metrics();
        let strip = metrics.scale(crate::app::terminal::FOCUS_EXIT_BAR_HEIGHT);
        let top = ((strip - metrics.scale(BADGE_HEIGHT)) / 2.0).max(px(0.0));
        Some(
            div()
                .absolute()
                .top(top)
                .left(metrics.scale(spacing::TIGHT))
                .right(metrics.scale(spacing::TIGHT))
                .flex()
                .justify_end()
                .debug_selector(|| "pane.broadcast.corner".to_owned())
                .child(badge.hover(|style| style.opacity(CORNER_MARK_HOVER_OPACITY))),
        )
    }

    /// Starts broadcast input in the tab on screen for a capture, with the picker open
    /// or closed. It goes through the same start the shortcut takes.
    #[cfg(feature = "ui-capture")]
    pub fn capture_start_broadcast(
        &mut self,
        picker: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let tab = self
            .workspace
            .layout()
            .active_tab_id()
            .ok_or_else(|| "no tab is on screen to broadcast in".to_owned())?;
        self.start_broadcast(tab, window, cx);
        if self.broadcast_group(tab).is_none() {
            return Err("the tab did not start broadcasting".to_owned());
        }
        if !picker {
            self.close_broadcast_picker(window, cx);
        }
        Ok(())
    }

    /// Puts the window in focus mode for a capture, the way its shortcut does.
    #[cfg(feature = "ui-capture")]
    pub fn capture_enter_focus_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.focus_mode {
            self.toggle_focus_mode(window, cx);
        }
        if self.focus_mode {
            Ok(())
        } else {
            Err("the window did not enter focus mode".to_owned())
        }
    }

    /// What a capture reads to confirm a broadcast shot arrived: how many panes are in
    /// the group on screen, and whether its picker is open.
    #[cfg(feature = "ui-capture")]
    pub fn capture_broadcast(&self) -> (usize, bool) {
        let members = self
            .workspace
            .layout()
            .active_tab_id()
            .and_then(|tab| self.broadcast_group(tab))
            .map_or(0, BroadcastGroup::len);
        (members, self.broadcast_picker_open())
    }

    /// The broadcast members of `tab`, in the order its panes are drawn, for tests.
    #[cfg(test)]
    pub fn broadcast_members_for_test(&self, tab: TabId) -> Vec<SessionId> {
        let Some(group) = self.broadcast_group(tab) else {
            return Vec::new();
        };
        self.workspace
            .layout()
            .tab(tab)
            .map(|tab| tab.session_ids())
            .unwrap_or_default()
            .into_iter()
            .filter(|id| group.has(*id))
            .collect()
    }

    /// Opens the member picker of the tab on screen the way the palette entry does, for
    /// tests.
    #[cfg(test)]
    pub fn choose_broadcast_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_active_broadcast(window, cx);
    }

    /// Whether the member picker is open, for tests.
    #[cfg(test)]
    pub fn broadcast_picker_open_for_test(&self) -> bool {
        self.broadcast_picker_open()
    }

    /// How many broadcast groups the window holds, for tests.
    #[cfg(test)]
    pub fn broadcast_group_count_for_test(&self) -> usize {
        self.broadcasts.len()
    }

    /// Saves a command into the library, for tests.
    #[cfg(test)]
    pub fn add_snippet_for_test(&mut self, name: &str, body: &str) -> shellune_core::SnippetId {
        self.snippets
            .create(name, body)
            .expect("the command is saved")
    }

    /// The number the mark of the pane with the keys gives, for tests.
    #[cfg(test)]
    pub fn broadcast_focus_count_for_test(&self, cx: &gpui::App) -> Option<String> {
        let group = self.broadcast_group_of(self.active?)?;
        Some(self.broadcast_reach_number(group, cx))
    }

    /// What the paste dialog says about the panes a broadcast paste goes to, for tests.
    #[cfg(test)]
    pub fn broadcast_paste_receivers_for_test(&self, cx: &gpui::App) -> Option<String> {
        let (id, pane) = self.paste_prompt(cx)?;
        self.broadcast_paste_receivers(id, &pane, cx)
    }

    /// Closes a whole tab the way its menu does, for tests.
    #[cfg(test)]
    pub fn close_tab_for_test(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.close_tab_by_id(tab, cx);
    }
}

/// Every leaf of a tab's tree, in the order the tab draws them.
fn leaves_of<'a>(node: &'a Node, out: &mut Vec<&'a Leaf>) {
    match node {
        Node::Leaf(leaf) => out.push(leaf),
        Node::Split { first, second, .. } => {
            leaves_of(first, out);
            leaves_of(second, out);
        }
    }
}
