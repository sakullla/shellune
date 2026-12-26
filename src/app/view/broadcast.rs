//! Broadcast input (R1, R4): what the user types, pastes or inserts in one terminal,
//! sent to the other chosen terminals within the same tab or across multiple open tabs.
//!
//! The window keeps the groups and a pane only knows whether it is actively sending.
//! Input is passed on before it is encoded ([`BroadcastInput`]), so every member writes
//! it with the cursor-key and paste modes its own program set. Nothing is saved and
//! nothing is queued: a member whose session is not live is skipped and is not sent
//! what it missed once it is back, remote desktops are always excluded, and closed
//! sessions or moved tabs are auto-pruned.

use std::collections::BTreeSet;

use gpui::prelude::*;
use gpui::{Context, Div, Entity, KeyDownEvent, SharedString, Window, div, px};
use shellune_core::{EventTag, SessionId, SessionKind, TabId};

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::{self, Icon};
use crate::app::terminal::{BroadcastInput, TerminalPane};
use crate::app::theme::{self, Metrics, Tone, palette, spacing};

/// The height of a broadcast mark, in logical pixels before zoom: a chip's height.
const BADGE_HEIGHT: f32 = 20.0;

/// The edge of the icon inside a broadcast mark.
const BADGE_ICON: f32 = 12.0;

/// Width of the non-blocking broadcast target popover before clamping to the viewport.
const POPOVER_WIDTH: f32 = 460.0;

/// Maximum height of the scrollable target list inside the non-blocking popover.
const POPOVER_LIST_MAX_HEIGHT: f32 = 280.0;

/// Vertical offset of the broadcast target popover below the top edge of the window.
const POPOVER_TOP_OFFSET: f32 = 84.0;

/// How opaque a focus-mode corner mark is drawn while the pointer rests on it: faint
/// enough to read the grid text behind it, still there to say the pane broadcasts.
const CORNER_MARK_HOVER_OPACITY: f32 = 0.2;

/// How much more readily a pane's name and its "Zoomed" chip give way than the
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

/// Which panes the non-blocking broadcast target popover currently lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BroadcastPickerScope {
    /// Only panes inside the active tab.
    CurrentTab,
    /// Every pane across all open tabs in this window.
    AllTabs,
}

/// One broadcast group, spanning panes inside a single tab or across multiple open tabs (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BroadcastGroup {
    /// Anchor tab where the group was started (re-anchored if that tab closes while
    /// at least two members remain in other tabs).
    anchor_tab: TabId,
    /// Temporarily pauses forwarding without dropping the chosen target set.
    paused: bool,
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

    /// Whether delivery is currently paused.
    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }
}

/// The open non-blocking target picker popover of one broadcast group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BroadcastPicker {
    /// The tab whose group is being edited.
    tab: TabId,
    /// Whether the list shows only the active tab or all open tabs.
    scope: BroadcastPickerScope,
    /// The row the keyboard is on.
    cursor: usize,
    /// Why the last change was refused, shown under the rows until the next change.
    refused: bool,
}

/// One row of the target picker popover: one pane in either the current tab or across tabs.
struct PickerRow {
    /// The session in the pane; `None` for a pane that was never started.
    session: Option<SessionId>,
    /// What the pane is called on its own header.
    name: String,
    /// Where the pane sits (tab name when listing all tabs, pane position and target).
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

    /// Every broadcast-capable terminal session across all open tabs, in tab/pane order.
    fn broadcast_candidates_all_tabs(&self) -> Vec<SessionId> {
        self.workspace
            .layout()
            .tabs()
            .iter()
            .flat_map(|tab| tab.session_ids())
            .filter(|id| self.broadcast_capable(*id))
            .collect()
    }

    /// Every live broadcast-capable terminal session across all open tabs, in tab/pane order.
    fn broadcast_live_candidates_all_tabs(&self, cx: &gpui::App) -> Vec<SessionId> {
        self.broadcast_candidates_all_tabs()
            .into_iter()
            .filter(|id| self.broadcast_live(*id, cx))
            .collect()
    }

    /// The index of the broadcast group participating in `tab`, if any.
    fn broadcast_group_index(&self, tab: TabId) -> Option<usize> {
        let tab_sessions = self
            .workspace
            .layout()
            .tab(tab)
            .map(|t| t.session_ids())
            .unwrap_or_default();
        self.broadcasts
            .iter()
            .position(|group| tab_sessions.iter().any(|id| group.has(*id)))
    }

    /// The broadcast group of one tab (single-tab or cross-tab), when it has one.
    pub(super) fn broadcast_group(&self, tab: TabId) -> Option<&BroadcastGroup> {
        let idx = self.broadcast_group_index(tab)?;
        self.broadcasts.get(idx)
    }

    /// Whether `tab` currently participates in an active broadcast group (for tab badges).
    pub(super) fn tab_in_broadcast(&self, tab: TabId) -> bool {
        self.broadcast_group(tab).is_some()
    }

    /// How many distinct open tabs currently contain members of `group`.
    fn broadcast_tab_count(&self, group: &BroadcastGroup) -> usize {
        self.workspace
            .layout()
            .tabs()
            .iter()
            .filter(|tab| tab.session_ids().iter().any(|id| group.has(*id)))
            .count()
    }

    /// The broadcast group a session sends and receives in, when it is in one.
    pub(super) fn broadcast_group_of(&self, id: SessionId) -> Option<&BroadcastGroup> {
        self.broadcasts.iter().find(|group| group.has(id))
    }

    /// Whether broadcast can be started from `tab`: either `tab` itself has two terminals
    /// or the window has at least two terminal panes across open tabs (R4).
    pub(super) fn broadcast_possible(&self, tab: TabId) -> bool {
        self.broadcast_candidates(tab).len() >= 2 || self.broadcast_candidates_all_tabs().len() >= 2
    }

    /// Starts broadcast input from the active tab, or stops its group (R1, R4).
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

    /// Opens the non-blocking target picker popover for the active tab, starting a
    /// broadcast first when none is running.
    pub(super) fn choose_active_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.workspace.layout().active_tab_id() {
            self.start_broadcast(tab, window, cx);
        }
    }

    /// Starts broadcast input from `tab` and opens the non-blocking target popover.
    ///
    /// When `tab` itself contains at least two terminals, those panes are chosen first
    /// (opening the picker in `CurrentTab` scope); when `tab` holds a single terminal and
    /// other open tabs hold live terminals, all live terminals across open tabs are chosen
    /// (opening the picker in `AllTabs` scope, R4).
    pub(super) fn start_broadcast(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut initial_scope = BroadcastPickerScope::CurrentTab;
        if let Some(group) = self.broadcast_group(tab) {
            if self.broadcast_tab_count(group) > 1 {
                initial_scope = BroadcastPickerScope::AllTabs;
            }
        } else {
            let in_tab: BTreeSet<SessionId> = self.broadcast_candidates(tab).into_iter().collect();
            let members = if in_tab.len() >= 2 {
                initial_scope = BroadcastPickerScope::CurrentTab;
                in_tab
            } else {
                let live_all: BTreeSet<SessionId> = self
                    .broadcast_live_candidates_all_tabs(cx)
                    .into_iter()
                    .collect();
                if live_all.len() >= 2 {
                    initial_scope = BroadcastPickerScope::AllTabs;
                    live_all
                } else {
                    let all: BTreeSet<SessionId> =
                        self.broadcast_candidates_all_tabs().into_iter().collect();
                    if all.len() >= 2 {
                        initial_scope = BroadcastPickerScope::AllTabs;
                        all
                    } else {
                        let title = copy::broadcast_for(self.workspace.locale()).too_few;
                        self.toast(Tone::Warning, title, None, cx);
                        return;
                    }
                }
            };
            // Remove any members that belonged to another group so a session never sits
            // in two groups at once.
            for existing in &mut self.broadcasts {
                existing.members.retain(|id| !members.contains(id));
            }
            self.broadcasts.push(BroadcastGroup {
                anchor_tab: tab,
                paused: false,
                members,
            });
            self.settle_broadcasts(cx);
        }
        if self.broadcast_group(tab).is_some() {
            self.open_broadcast_picker(tab, initial_scope, window, cx);
        }
    }

    /// Toggles pause/resume on `tab`'s broadcast group without losing its target selection.
    fn toggle_broadcast_pause(&mut self, tab: TabId, cx: &mut Context<Self>) {
        if let Some(idx) = self.broadcast_group_index(tab)
            && let Some(group) = self.broadcasts.get_mut(idx)
        {
            group.paused = !group.paused;
            self.settle_broadcasts(cx);
        }
    }

    /// Ends the broadcast group participating in `tab`. Nothing is sent and nothing is kept.
    pub(super) fn stop_broadcast(
        &mut self,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(idx) = self.broadcast_group_index(tab) {
            self.broadcasts.remove(idx);
        }
        if self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| picker.tab == tab || self.broadcast_group(picker.tab).is_none())
        {
            self.close_broadcast_picker(window, cx);
        }
        self.settle_broadcasts(cx);
        cx.notify();
    }

    /// Drops the members of a tab that leaves this window, and clears the marks of its
    /// panes, before the panes go: a moved tab arrives in the other window broadcasting
    /// nothing (R1, R4).
    pub(super) fn end_broadcast_of_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let leaving: BTreeSet<SessionId> = self
            .workspace
            .layout()
            .tab(tab)
            .map(|t| t.session_ids().into_iter().collect())
            .unwrap_or_default();
        if leaving.is_empty() && !self.broadcasts.iter().any(|g| g.anchor_tab == tab) {
            return;
        }
        let mut unmarked: BTreeSet<SessionId> = BTreeSet::new();
        self.broadcasts.retain_mut(|group| {
            let had_leaving =
                group.anchor_tab == tab || group.members.iter().any(|id| leaving.contains(id));
            if !had_leaving {
                return true;
            }
            for id in &leaving {
                if group.members.remove(id) {
                    unmarked.insert(*id);
                }
            }
            if group.members.len() < 2 {
                unmarked.extend(group.members.iter().copied());
                return false;
            }
            if group.anchor_tab == tab
                && let Some(new_anchor) = group
                    .members
                    .iter()
                    .find_map(|id| self.workspace.tab_of_session(*id))
                    .filter(|t| *t != tab)
            {
                group.anchor_tab = new_anchor;
            }
            true
        });
        if self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| picker.tab == tab || self.broadcast_group(picker.tab).is_none())
        {
            self.broadcast_picker = None;
            self.restore_focus_pending = true;
        }
        let panes: Vec<Entity<TerminalPane>> = unmarked
            .iter()
            .filter_map(|id| self.pane_for(*id).cloned())
            .collect();
        for pane in panes {
            pane.update(cx, |pane, cx| pane.set_broadcasting(false, cx));
        }
        cx.notify();
    }

    /// Hands what the user gave one member to every other member of its group (R1, R4),
    /// whether in the same tab or across other open tabs.
    ///
    /// Each receiver encodes the input itself; one that is not live takes nothing,
    /// which is what "skipped" means: it is not kept for later.
    pub(super) fn broadcast_from(
        &mut self,
        from: SessionId,
        input: &BroadcastInput,
        reviewed: Option<&[EventTag]>,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.broadcast_group_of(from) else {
            return;
        };
        if group.paused {
            return;
        }
        let order: Vec<SessionId> = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .flat_map(|tab| tab.session_ids())
            .collect();
        let receivers: Vec<Entity<TerminalPane>> = order
            .into_iter()
            .filter(|id| *id != from && group.has(*id))
            .filter_map(|id| self.pane_for(id).cloned())
            .filter(|pane| reviewed.is_none_or(|tags| tags.contains(&pane.read(cx).tag())))
            .collect();
        for pane in receivers {
            pane.update(cx, |pane, cx| {
                pane.receive_broadcast(input, cx);
            });
        }
    }

    /// Whether the groups or the marks of the panes no longer agree with the open tabs.
    ///
    /// The render asks this every frame: a pane closed, a session gone or a tab moved
    /// away is noticed wherever it happened, and the work is then done outside the
    /// frame by [`Self::settle_broadcasts`].
    pub(super) fn broadcasts_out_of_step(&self, cx: &gpui::App) -> bool {
        let all_sessions: BTreeSet<SessionId> = self
            .workspace
            .layout()
            .tabs()
            .iter()
            .flat_map(|tab| tab.session_ids())
            .collect();
        let stale_group = self.broadcasts.iter().any(|group| {
            group.members.len() < 2
                || group
                    .members
                    .iter()
                    .any(|id| !all_sessions.contains(id) || !self.broadcast_capable(*id))
                || self
                    .workspace
                    .layout()
                    .tab(group.anchor_tab)
                    .is_none_or(|tab| !tab.session_ids().iter().any(|id| group.has(*id)))
        });
        let stale_picker = self
            .broadcast_picker
            .as_ref()
            .is_some_and(|picker| self.broadcast_group(picker.tab).is_none());
        let stale_mark = self.panes.iter().any(|open| {
            open.content.terminal().is_some_and(|pane| {
                let active_send = self
                    .broadcast_group_of(open.tag.session)
                    .is_some_and(|group| !group.paused);
                pane.read(cx).is_broadcasting() != active_send
            })
        });
        stale_group || stale_picker || stale_mark
    }

    /// Brings the groups and the marks back in line with the open tabs (R1, R4).
    ///
    /// A closed or disconnected-and-removed session leaves its group automatically; a
    /// group left with fewer than two panes ends and says so; a group whose sole tab
    /// closed ends quietly, because the tab went with it.
    pub(super) fn settle_broadcasts(&mut self, cx: &mut Context<Self>) {
        let capable_sessions: BTreeSet<SessionId> =
            self.broadcast_candidates_all_tabs().into_iter().collect();
        let layout = self.workspace.layout();
        let mut shrank = false;
        self.broadcasts.retain_mut(|group| {
            let anchor_exists = layout.tab(group.anchor_tab).is_some();
            group.members.retain(|id| capable_sessions.contains(id));
            if group.members.len() < 2 {
                // Only show the "ended" toast if at least one member's tab stayed open
                // (when a whole tab closes with all members, end quietly).
                if anchor_exists || !group.members.is_empty() {
                    shrank = true;
                }
                return false;
            }
            let anchor_has_member = layout
                .tab(group.anchor_tab)
                .is_some_and(|tab| tab.session_ids().iter().any(|id| group.has(*id)));
            if !anchor_has_member
                && let Some(new_anchor) = group.members.iter().find_map(|id| {
                    layout
                        .tabs()
                        .iter()
                        .find(|tab| tab.session_ids().contains(id))
                        .map(|tab| tab.id())
                })
            {
                group.anchor_tab = new_anchor;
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
                let on = self
                    .broadcast_group_of(open.tag.session)
                    .is_some_and(|group| !group.paused);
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

    /// Adds a pane (from the current tab or another open tab) to `tab`'s group, or takes
    /// it out (R1, R4).
    ///
    /// A remote desktop and a pane that was never started cannot be chosen. Taking out
    /// a member that would leave one alone is refused with the way to stop instead.
    fn toggle_broadcast_member(&mut self, tab: TabId, id: SessionId, cx: &mut Context<Self>) {
        if !self.broadcast_capable(id) || !self.broadcast_candidates_all_tabs().contains(&id) {
            return;
        }
        let Some(idx) = self.broadcast_group_index(tab) else {
            return;
        };
        let already_in = self.broadcasts[idx].members.contains(&id);
        let refused = if already_in {
            if self.broadcasts[idx].members.len() <= 2 {
                true
            } else {
                self.broadcasts[idx].members.remove(&id);
                false
            }
        } else {
            // Pull out of any other group before joining this one.
            for (other_idx, group) in self.broadcasts.iter_mut().enumerate() {
                if other_idx != idx {
                    group.members.remove(&id);
                }
            }
            self.broadcasts[idx].members.insert(id);
            false
        };
        if let Some(picker) = self.broadcast_picker.as_mut() {
            picker.refused = refused;
        }
        self.settle_broadcasts(cx);
    }

    /// Selects every live terminal pane in the picker's current scope (current tab or all
    /// open tabs).
    fn broadcast_select_all_live(&mut self, tab: TabId, cx: &mut Context<Self>) {
        let scope = self
            .broadcast_picker
            .as_ref()
            .map_or(BroadcastPickerScope::CurrentTab, |p| p.scope);
        let candidates: Vec<SessionId> = match scope {
            BroadcastPickerScope::CurrentTab => self
                .broadcast_candidates(tab)
                .into_iter()
                .filter(|id| self.broadcast_live(*id, cx))
                .collect(),
            BroadcastPickerScope::AllTabs => self.broadcast_live_candidates_all_tabs(cx),
        };
        if candidates.len() < 2 {
            return;
        }
        let Some(idx) = self.broadcast_group_index(tab) else {
            return;
        };
        let next_members: BTreeSet<SessionId> = candidates.into_iter().collect();
        // Strip chosen sessions from every other active broadcast group so a session can
        // never belong to two groups at once.
        for (other_idx, group) in self.broadcasts.iter_mut().enumerate() {
            if other_idx != idx {
                group.members.retain(|id| !next_members.contains(id));
            }
        }
        self.broadcasts[idx].members = next_members;
        if let Some(picker) = self.broadcast_picker.as_mut() {
            picker.refused = false;
        }
        self.settle_broadcasts(cx);
    }

    /// Opens the non-blocking target picker popover of `tab`'s group.
    fn open_broadcast_picker(
        &mut self,
        tab: TabId,
        scope: BroadcastPickerScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_open_launcher();
        self.tab_menu = None;
        self.session_menu = None;
        self.session_more = None;
        if self.broadcast_picker.is_none() {
            self.remember_focus(window, cx);
        }
        self.broadcast_picker = Some(BroadcastPicker {
            tab,
            scope,
            cursor: 0,
            refused: false,
        });
        window.focus(&self.broadcast_focus);
        cx.notify();
    }

    /// Closes the target picker popover and gives the keyboard back. The group stays active.
    pub(super) fn close_broadcast_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.broadcast_picker.take().is_some() {
            self.restore_overlay_focus(window, cx);
            cx.notify();
        }
    }

    /// Whether the non-blocking target picker popover is open.
    pub(super) fn broadcast_picker_open(&self) -> bool {
        self.broadcast_picker.is_some()
    }

    /// The rows of the picker for `tab` under `scope`: panes of the current tab or across
    /// all open tabs, in layout order.
    fn broadcast_rows(
        &self,
        tab: TabId,
        scope: BroadcastPickerScope,
        cx: &gpui::App,
    ) -> Vec<PickerRow> {
        let strings = copy::broadcast_for(self.workspace.locale());
        let group = self.broadcast_group(tab);
        let tabs_to_scan: Vec<&crate::app::layout::Tab> = match scope {
            BroadcastPickerScope::CurrentTab => {
                self.workspace.layout().tab(tab).into_iter().collect()
            }
            BroadcastPickerScope::AllTabs => self.workspace.layout().tabs().iter().collect(),
        };
        let multi_tab_view = scope == BroadcastPickerScope::AllTabs;
        let mut rows = Vec::new();
        for layout_tab in tabs_to_scan {
            let tab_title = layout_tab.title().to_owned();
            let leaves = layout_tab.leaves();
            for (index, leaf) in leaves.into_iter().enumerate() {
                let (name, detail, _, _) = self.leaf_identity(leaf);
                let position = copy::fill(
                    strings.picker_position,
                    &[("position", &(index + 1).to_string())],
                );
                let base_place = match detail {
                    Some(detail) => format!("{position} \u{b7} {detail}"),
                    None => position,
                };
                let place = if multi_tab_view {
                    format!("{tab_title} \u{b7} {base_place}")
                } else {
                    base_place
                };
                let session = leaf.session();
                let capable = session.is_some_and(|id| self.broadcast_capable(id));
                let member = session.is_some_and(|id| group.is_some_and(|group| group.has(id)));
                let live = session.is_some_and(|id| self.broadcast_live(id, cx));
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
                } else if !live {
                    Some(strings.picker_skipped)
                } else {
                    None
                };
                // Existing disconnected members can still be toggled off; new targets
                // require a live capable terminal (or in CurrentTab single-tab mode,
                // any capable non-desktop terminal so pre-connected flows stay consistent).
                let selectable = capable && !desktop && (member || live || !multi_tab_view);
                rows.push(PickerRow {
                    session,
                    name,
                    place,
                    selectable,
                    member,
                    note,
                });
            }
        }
        rows
    }

    /// Whether a member would take input now: its terminal is there and live.
    fn broadcast_live(&self, id: SessionId, cx: &gpui::App) -> bool {
        self.pane_for(id)
            .is_some_and(|pane| pane.read(cx).state().accepts_input())
    }

    /// Compact, non-blocking inline broadcast bar displayed above the active terminal
    /// workspace whenever the active tab participates in a broadcast group (R4).
    pub(super) fn broadcast_bar_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.focus_mode || self.desktop_fullscreen.is_some() {
            return None;
        }
        let tab = self.workspace.layout().active_tab_id()?;
        let group = self.broadcast_group(tab)?;
        let metrics = self.metrics();
        let strings = copy::broadcast_for(self.workspace.locale());
        let paused = group.is_paused();
        let tab_count = self.broadcast_tab_count(group);
        let reach_num = self.broadcast_reach_number(group, cx);
        let summary = if paused {
            copy::fill(strings.bar_paused, &[("count", &reach_num)])
        } else if tab_count > 1 {
            copy::fill(
                strings.bar_broadcasting_tabs,
                &[("tabs", &tab_count.to_string()), ("count", &reach_num)],
            )
        } else {
            copy::fill(strings.bar_broadcasting, &[("count", &reach_num)])
        };
        let tone = if paused { Tone::Neutral } else { Tone::Warning };
        let picker_open = self.broadcast_picker_open();
        let pause_label = if paused {
            strings.bar_resume
        } else {
            strings.bar_pause
        };
        let pause_icon = if paused { Icon::Play } else { Icon::Stop };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::HAIRLINE))
                .bg(tone.chip_background())
                .border_b_1()
                .border_color(theme::faded(tone.text(), 0.22))
                .debug_selector(|| "broadcast.bar".to_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(icons::icon(
                            Icon::Broadcast,
                            metrics.small_icon_size(),
                            tone.text(),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.caption_size())
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(tone.text())
                                .debug_selector(|| "broadcast.bar.summary".to_owned())
                                .child(SharedString::from(summary)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(
                            components::icon_label_button_sized(
                                Icon::Layers,
                                strings.bar_targets,
                                if picker_open {
                                    Variant::Primary
                                } else {
                                    Variant::Secondary
                                },
                                components::ButtonSize::Compact,
                                metrics,
                            )
                            .id("broadcast.bar.targets")
                            .debug_selector(|| "broadcast.bar.targets".to_owned())
                            .h(metrics.hit_target())
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    if this.broadcast_picker_open() {
                                        this.close_broadcast_picker(window, cx);
                                    } else {
                                        let scope = if tab_count > 1 {
                                            BroadcastPickerScope::AllTabs
                                        } else {
                                            BroadcastPickerScope::CurrentTab
                                        };
                                        this.open_broadcast_picker(tab, scope, window, cx);
                                    }
                                },
                            )),
                        )
                        .child(
                            components::icon_label_button_sized(
                                pause_icon,
                                pause_label,
                                Variant::Ghost,
                                components::ButtonSize::Compact,
                                metrics,
                            )
                            .id("broadcast.bar.pause")
                            .debug_selector(|| "broadcast.bar.pause".to_owned())
                            .h(metrics.hit_target())
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    this.toggle_broadcast_pause(tab, cx);
                                },
                            )),
                        )
                        .child(
                            components::icon_label_button_sized(
                                Icon::Close,
                                strings.stop,
                                Variant::Ghost,
                                components::ButtonSize::Compact,
                                metrics,
                            )
                            .id("broadcast.bar.stop")
                            .debug_selector(|| "broadcast.bar.stop".to_owned())
                            .h(metrics.hit_target())
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.stop_broadcast(tab, window, cx);
                                },
                            )),
                        ),
                ),
        )
    }

    /// The keys of the target picker popover: arrows walk rows, Space or Enter ticks
    /// one, Escape closes.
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
        let rows = self.broadcast_rows(picker.tab, picker.scope, cx);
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

    /// The target picker of a broadcast group as a lightweight non-blocking popover (R4),
    /// replacing the former 520px blocking modal.
    pub(super) fn broadcast_picker_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let picker = self.broadcast_picker.as_ref()?;
        let tab = picker.tab;
        let scope = picker.scope;
        self.broadcast_group(tab)?;
        let metrics = self.metrics();
        let strings = copy::broadcast_for(self.workspace.locale());
        let viewport = window.viewport_size();
        let rows = self.broadcast_rows(tab, scope, cx);
        let cursor = picker.cursor.min(rows.len().saturating_sub(1));
        let width = px(POPOVER_WIDTH).min(viewport.width - metrics.space(spacing::LOOSE) * 2.0);
        let max_list_h = px(POPOVER_LIST_MAX_HEIGHT).min(viewport.height * 0.45);
        let has_multiple_tabs = self.workspace.layout().tabs().len() > 1;

        let mut list = div()
            .id("broadcast.picker.rows")
            .debug_selector(|| "broadcast.picker.rows".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(max_list_h)
            .overflow_y_scroll()
            .gap(metrics.space(spacing::HAIRLINE));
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
                .gap(metrics.space(spacing::HAIRLINE))
                .child(components::kbd(keys, metrics))
                .child(label)
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::BASE))
            .pt(metrics.space(spacing::SNUG))
            .pb(metrics.space(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .min_w_0()
                    .child(icons::icon(
                        Icon::Broadcast,
                        metrics.icon_size(),
                        Tone::Warning.text(),
                    ))
                    .child(
                        div()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.picker_title),
                    ),
            )
            .child(
                components::icon_only_button(Icon::Close, metrics)
                    .id("broadcast.picker.close")
                    .debug_selector(|| "broadcast.picker.close".to_owned())
                    .size(metrics.hit_target())
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_broadcast_picker(window, cx);
                    })),
            );

        let scope_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(
                        components::compact_button(
                            strings.scope_current_tab,
                            if scope == BroadcastPickerScope::CurrentTab {
                                Variant::Primary
                            } else {
                                Variant::Secondary
                            },
                            metrics,
                        )
                        .id("broadcast.picker.scope.tab")
                        .debug_selector(|| "broadcast.picker.scope.tab".to_owned())
                        .h(metrics.hit_target())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                if let Some(picker) = this.broadcast_picker.as_mut() {
                                    picker.scope = BroadcastPickerScope::CurrentTab;
                                    picker.cursor = 0;
                                    picker.refused = false;
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .when(has_multiple_tabs, |row| {
                        row.child(
                            components::compact_button(
                                strings.scope_all_tabs,
                                if scope == BroadcastPickerScope::AllTabs {
                                    Variant::Primary
                                } else {
                                    Variant::Secondary
                                },
                                metrics,
                            )
                            .id("broadcast.picker.scope.all")
                            .debug_selector(|| "broadcast.picker.scope.all".to_owned())
                            .h(metrics.hit_target())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    if let Some(picker) = this.broadcast_picker.as_mut() {
                                        picker.scope = BroadcastPickerScope::AllTabs;
                                        picker.cursor = 0;
                                        picker.refused = false;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    }),
            )
            .child(
                components::compact_button(strings.select_all_live, Variant::Ghost, metrics)
                    .id("broadcast.picker.select_all")
                    .debug_selector(|| "broadcast.picker.select_all".to_owned())
                    .h(metrics.hit_target())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.broadcast_select_all_live(tab, cx);
                    })),
            );

        let keys = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::SNUG))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .child(hint("\u{2191}\u{2193}", strings.picker_key_move))
            .child(hint("Space", strings.picker_key_toggle))
            .child(hint("Esc", strings.picker_key_done));

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::BASE))
            .py(metrics.space(spacing::TIGHT))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CHROME))
            .child(self.text_button(
                SharedString::from("broadcast.picker.stop"),
                strings.stop,
                Variant::Ghost,
                cx,
                move |this, cx| {
                    if let Some(idx) = this.broadcast_group_index(tab) {
                        this.broadcasts.remove(idx);
                    }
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

        let popover = components::popover_surface()
            .id("broadcast.picker")
            .debug_selector(|| "broadcast.picker".to_owned())
            .occlude()
            .absolute()
            .top(
                metrics
                    .scale(POPOVER_TOP_OFFSET)
                    .min(viewport.height * 0.18),
            )
            .left((viewport.width - width) / 2.0)
            .w(width)
            .max_h(viewport.height * 0.76)
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(&self.broadcast_focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.broadcast_picker_key(event, window, cx);
            }))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::SNUG))
                    .child(scope_bar)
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
                    .child(keys),
            )
            .child(footer);

        Some(
            super::overlay_layer().child(
                div()
                    .relative()
                    .w(viewport.width)
                    .h(viewport.height)
                    .child(
                        div()
                            .id("broadcast.picker.backdrop")
                            .absolute()
                            .inset_0()
                            .on_any_mouse_down(cx.listener(|this, _event, window, cx| {
                                this.close_broadcast_picker(window, cx);
                            })),
                    )
                    .child(popover),
            ),
        )
    }

    /// One row of the target picker popover.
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
            .gap(metrics.space(spacing::TIGHT))
            .min_h(metrics.hit_target())
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .rounded(metrics.radius_small())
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
        if group.paused {
            return None;
        }
        let strings = copy::broadcast_for(self.workspace.locale());
        Some(self.broadcast_reach_label(
            group,
            strings.paste_receivers,
            strings.paste_receivers_partial,
            cx,
        ))
    }

    /// Identify the recipients by the same pane numbers as the group picker.
    /// Program-supplied window titles never identify a destination in a prompt.
    pub(super) fn broadcast_paste_labels(&self, targets: &[EventTag]) -> Vec<String> {
        let locale = self.workspace.locale();
        let strings = copy::broadcast_for(locale);
        let targets = targets
            .iter()
            .map(|tag| tag.session)
            .collect::<BTreeSet<_>>();
        let mut tabs = Vec::new();
        for (tab_index, tab) in self.workspace.layout().tabs().iter().enumerate() {
            let leaves = tab.leaves();
            let items = leaves
                .into_iter()
                .enumerate()
                .filter_map(|(index, leaf)| {
                    if !targets.contains(&leaf.session()?) {
                        return None;
                    }
                    let (name, detail, _, _) = self.leaf_identity(leaf);
                    let destination = detail.unwrap_or(name);
                    let place = copy::fill(
                        strings.picker_position,
                        &[("position", &(index + 1).to_string())],
                    );
                    Some(format!("{place}  {destination}"))
                })
                .collect::<Vec<_>>();
            if !items.is_empty() {
                tabs.push((tab_index + 1, items.join("  ·  ")));
            }
        }
        let across_tabs = tabs.len() > 1;
        tabs.into_iter()
            .map(|(index, items)| {
                if across_tabs {
                    let tab = copy::fill(strings.paste_tab, &[("number", &index.to_string())]);
                    format!("{tab}   {items}")
                } else {
                    items
                }
            })
            .collect()
    }

    /// The live recipients of a pending broadcast, in stable order.
    pub(super) fn broadcast_paste_targets(
        &self,
        id: SessionId,
        cx: &gpui::App,
    ) -> Option<Vec<EventTag>> {
        let group = self
            .broadcast_group_of(id)
            .filter(|group| !group.is_paused())?;
        Some(
            group
                .members
                .iter()
                .filter_map(|&id| self.pane_for(id))
                .map(|pane| pane.read(cx))
                .filter(|pane| pane.state().accepts_input())
                .map(TerminalPane::tag)
                .collect(),
        )
    }

    /// The mark a member's pane carries (R1, R4): an icon and words, never a colour alone.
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
        let (segments, tone, tip, state): (Vec<(String, Give)>, Tone, SharedString, &str) =
            if group.paused {
                (
                    vec![
                        (strings.badge_member.to_owned(), Give::First),
                        (strings.badge_paused.to_owned(), Give::Never),
                    ],
                    Tone::Neutral,
                    SharedString::from(strings.bar_pause),
                    "paused",
                )
            } else if !live {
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
            .px(metrics.space(spacing::TIGHT))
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
                    .mr(metrics.space(spacing::NARROW))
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

    /// The broadcast mark of a member pane in focus mode, where pane heads are hidden (R1).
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
                .left(metrics.space(spacing::TIGHT))
                .right(metrics.space(spacing::TIGHT))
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

    /// The broadcast members of `tab`'s group, in layout order across open tabs, for tests.
    #[cfg(test)]
    pub fn broadcast_members_for_test(&self, tab: TabId) -> Vec<SessionId> {
        let Some(group) = self.broadcast_group(tab) else {
            return Vec::new();
        };
        self.workspace
            .layout()
            .tabs()
            .iter()
            .flat_map(|t| t.session_ids())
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

    /// Whether `tab` currently participates in an active broadcast group (drives both the
    /// tab broadcast badge and the inline broadcast bar), for tests.
    #[cfg(test)]
    pub fn tab_in_broadcast_for_test(&self, tab: TabId) -> bool {
        self.tab_in_broadcast(tab)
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
