//! One keyboard model for the session transfer strip and the cross-session queue.
mod actions;
mod center;
mod drawer;
mod index;
mod rows;
mod strip;

use super::*;
use crate::app::view::drawer::{
    DETAILS_SHARE, RowTarget, drawer_details, drawer_page, drawer_row_height, drawer_toolbar,
};
use actions::Action;
use index::{Filter, Index};
use shell::PickerItem;
use shellune_core::{TransferFailure, TransferId, TransferState};
use std::collections::HashSet;

type Scope = Option<SessionId>;

#[derive(Clone, Copy)]
struct Cursor {
    id: TransferId,
    expanded: bool,
    action: Option<Action>,
}

impl Cursor {
    fn row(id: TransferId) -> Self {
        Self {
            id,
            expanded: false,
            action: None,
        }
    }
}

pub(super) struct Inspection {
    cursors: HashMap<Scope, Cursor>,
    collapsed: HashSet<SessionId>,
    pub(super) host_names: HashMap<SessionId, String>,
    pub(super) center_focus: FocusHandle,
    pub(super) center_scroll: gpui::ScrollHandle,
    search: Entity<TextField>,
    index: Index,
    center_list: UniformListScrollHandle,
    strip_list: UniformListScrollHandle,
    center_details: gpui::ScrollHandle,
    strip_details: gpui::ScrollHandle,
}

impl Inspection {
    pub(super) fn new(cx: &mut Context<ShelluneView>, strip: gpui::ScrollHandle) -> Self {
        let center_list = UniformListScrollHandle::new();
        let center_scroll = center_list.0.borrow().base_handle.clone();
        let strip_list = UniformListScrollHandle::new();
        strip_list.0.borrow_mut().base_handle = strip;
        let search = cx.new(|cx| {
            let mut input = TextField::new("", cx);
            input.set_clearable(true, cx);
            input.set_leading_icon(Icon::Search, cx);
            input.set_bubbles_vertical_arrows(true);
            input
        });
        cx.observe(&search, |view, field, cx| {
            let input = field.read(cx);
            if input.is_composing() {
                return;
            }
            let query = input.text().trim().to_lowercase();
            let inspection = &mut view.transfer_inspection;
            if inspection.index.query != query {
                inspection.index.query = query;
                inspection.refilter(view.workspace.transfers().items());
                cx.notify();
            }
        })
        .detach();
        Self {
            cursors: HashMap::new(),
            collapsed: HashSet::new(),
            host_names: HashMap::new(),
            center_focus: cx.focus_handle(),
            center_scroll,
            search,
            index: Index::default(),
            center_list,
            strip_list,
            center_details: gpui::ScrollHandle::new(),
            strip_details: gpui::ScrollHandle::new(),
        }
    }

    fn refilter(&mut self, items: &[Transfer]) {
        self.index.refresh_center(items, &self.host_names);
        self.cursors.remove(&None);
        self.center_list
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
    }

    pub(super) fn sync(
        &mut self,
        items: &[Transfer],
        workspace: &Workspace,
        transfers: &TransferViews,
    ) {
        let sessions: HashSet<_> = items.iter().map(Transfer::session).collect();
        self.host_names.retain(|id, _| sessions.contains(id));
        self.collapsed.retain(|id| sessions.contains(id));
        let mut renamed = false;
        for id in &sessions {
            if let Some(session) = workspace.session(*id).filter(|s| !s.title().is_empty())
                && self.host_names.get(id).map(String::as_str) != Some(session.title())
            {
                self.host_names.insert(*id, session.title().to_owned());
                renamed = true;
            }
        }
        let changed = self.index.update_shape(items, transfers);
        if !changed && (!renamed || self.index.query.is_empty()) {
            return;
        }
        self.index.refresh_center(items, &self.host_names);
        if changed {
            self.index.refresh_strips(items);
        }
        self.cursors.retain(|scope, cursor| {
            self.index
                .rows(*scope)
                .iter()
                .any(|row| row.id == cursor.id)
        });
        if items.is_empty() {
            self.index.filter = Filter::All;
        }
    }

    fn list(&self, scope: Scope) -> &UniformListScrollHandle {
        if scope.is_some() {
            &self.strip_list
        } else {
            &self.center_list
        }
    }

    fn detail_scroll(&self, scope: Scope) -> &gpui::ScrollHandle {
        if scope.is_some() {
            &self.strip_details
        } else {
            &self.center_details
        }
    }

    fn cursor(&self, scope: Scope, id: TransferId) -> Option<Cursor> {
        self.cursors.get(&scope).copied().filter(|c| c.id == id)
    }
}

fn prefix(scope: Scope) -> &'static str {
    if scope.is_some() {
        "transfers"
    } else {
        "transfers.center"
    }
}

impl ShelluneView {
    fn transfer_list_focus(&self, scope: Scope) -> &FocusHandle {
        if scope.is_some() {
            &self.files_transfer_focus
        } else {
            &self.transfer_inspection.center_focus
        }
    }

    pub(crate) fn inspected_transfer(&self, scope: Scope) -> Option<TransferId> {
        self.transfer_inspection
            .cursors
            .get(&scope)
            .filter(|c| c.expanded)
            .map(|c| c.id)
    }

    fn place_transfer_cursor(
        &mut self,
        scope: Scope,
        cursor: Cursor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inspection = &mut self.transfer_inspection;
        let Some(index) = inspection
            .index
            .rows(scope)
            .iter()
            .position(|r| r.id == cursor.id)
        else {
            return;
        };
        let previous = inspection.cursors.insert(scope, cursor);
        let details = inspection.detail_scroll(scope);
        if previous.is_none_or(|p| p.id != cursor.id || !p.expanded) {
            details.set_offset(gpui::point(px(0.0), px(0.0)));
        }
        if cursor.expanded
            && let Some(action) = cursor.action
        {
            if matches!(action, Action::Source | Action::Target | Action::Partial) {
                let slot = match action {
                    Action::Target => 1,
                    Action::Partial => 2,
                    _ => 0,
                };
                details.scroll_to_item(slot);
            } else {
                details.set_offset(gpui::point(px(0.0), px(0.0)));
            }
        }
        inspection
            .list(scope)
            .scroll_to_item(index, gpui::ScrollStrategy::Center);
        window.focus(self.transfer_list_focus(scope));
        cx.notify();
    }

    pub(super) fn close_transfer_detail(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(id) = self.inspected_transfer(scope) {
            self.place_transfer_cursor(scope, Cursor::row(id), window, cx);
            return true;
        }
        false
    }

    fn toggle_transfer_detail(
        &mut self,
        scope: Scope,
        id: TransferId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expanded = self.inspected_transfer(scope) != Some(id);
        self.place_transfer_cursor(
            scope,
            Cursor {
                expanded,
                ..Cursor::row(id)
            },
            window,
            cx,
        );
    }

    pub(super) fn transfer_list_key(
        &mut self,
        scope: Scope,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if scope.is_none()
            && key == "f"
            && (mods.platform || mods.control)
            && !mods.alt
            && !mods.shift
        {
            window.focus(self.transfer_inspection.search.read(cx).focus_handle());
            return true;
        }
        if scope.is_none() && self.drawer_tools.ring.focused_control(window).is_some() {
            // A control of the toolbar answers its own keys; only the walk goes on.
            if key != "tab" || mods.control || mods.alt || mods.platform {
                return false;
            }
            self.drawer_tools.ring.step("", mods.shift, window);
            cx.notify();
            return true;
        }
        if mods.shift && key == "f10" && !mods.control && !mods.alt && !mods.platform {
            return self.open_transfer_cursor_menu(scope, window, cx);
        }
        if mods.control || mods.alt || mods.platform || (mods.shift && key != "tab") {
            return false;
        }
        if event.is_held && matches!(key, "enter" | "space") {
            return true;
        }
        if self.drawer_menu_open() {
            return false;
        }
        if key == "escape" {
            return self.close_transfer_detail(scope, window, cx);
        }
        if let Some(session) = scope
            && self.transfer_inspection.collapsed.contains(&session)
        {
            if matches!(key, "enter" | "space" | "right") {
                self.transfer_inspection.collapsed.remove(&session);
                cx.notify();
                return true;
            }
            return false;
        }
        if !matches!(
            key,
            "up" | "down"
                | "left"
                | "right"
                | "pageup"
                | "pagedown"
                | "home"
                | "end"
                | "space"
                | "enter"
                | "tab"
        ) {
            return false;
        }
        let rows = self.transfer_inspection.index.rows(scope);
        let Some(first) = rows.first() else {
            if scope.is_none() && key == "tab" {
                self.drawer_tools.ring.step("", mods.shift, window);
                cx.notify();
                return true;
            }
            return false;
        };
        let previous = self.transfer_inspection.cursors.get(&scope).copied();
        let mut cursor = previous.unwrap_or_else(|| Cursor::row(first.id));
        let Some(index) = rows.iter().position(|r| r.id == cursor.id) else {
            self.place_transfer_cursor(scope, Cursor::row(first.id), window, cx);
            return true;
        };
        match key {
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                let last = rows.len() - 1;
                let height = self
                    .transfer_inspection
                    .list(scope)
                    .0
                    .borrow()
                    .base_handle
                    .bounds()
                    .size
                    .height;
                let page = (height / self.transfer_row_height(scope)).floor().max(1.0) as usize;
                let next = match key {
                    "home" => 0,
                    "end" => last,
                    "pageup" => index.saturating_sub(page),
                    "pagedown" => (index + page).min(last),
                    _ if previous.is_none() => 0,
                    "up" => index.saturating_sub(1),
                    _ => (index + 1).min(last),
                };
                cursor = Cursor {
                    expanded: cursor.expanded,
                    ..Cursor::row(rows[next].id)
                };
            }
            "enter" | "space" => {
                // Inspecting a job never dispatches a command. Only a visibly focused
                // action may pause, cancel or overwrite, even if a key repeats.
                if let Some(action) = cursor.action {
                    self.run_transfer_action(scope, cursor.id, action, cx);
                } else {
                    self.toggle_transfer_detail(scope, cursor.id, window, cx);
                }
                return true;
            }
            "right" => cursor.expanded = true,
            "left" => cursor = Cursor::row(cursor.id),
            "tab" if cursor.expanded => {
                let Some(task) = self.transfers.get(cursor.id) else {
                    return false;
                };
                let choices = self.task_actions(task, true);
                let old = cursor
                    .action
                    .and_then(|action| choices.iter().position(|a| *a == action));
                cursor.action = if mods.shift {
                    old.unwrap_or(choices.len())
                        .checked_sub(1)
                        .and_then(|i| choices.get(i))
                        .copied()
                } else {
                    choices.get(old.map_or(0, |i| i + 1)).copied()
                };
                if cursor.action.is_none() {
                    self.transfer_inspection.cursors.insert(scope, cursor);
                    if scope.is_some() {
                        return false;
                    }
                    self.drawer_tools.ring.step("", mods.shift, window);
                    cx.notify();
                    return true;
                }
            }
            "tab" if scope.is_none() => {
                self.drawer_tools.ring.step("", mods.shift, window);
                cx.notify();
                return true;
            }
            _ => return false,
        }
        self.place_transfer_cursor(scope, cursor, window, cx);
        true
    }

    /// The menu of one transfer: everything its row and its details offer.
    fn open_transfer_menu(
        &mut self,
        id: TransferId,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expanded = self.inspected_transfer(None).is_some();
        self.place_transfer_cursor(
            None,
            Cursor {
                expanded,
                ..Cursor::row(id)
            },
            window,
            cx,
        );
        let list = self.transfer_inspection.center_focus.clone();
        self.open_drawer_row_menu(RowTarget::Transfer(id), position, &list, window, cx);
    }

    /// Opens the drawer's menu of one transfer, for a test.
    #[cfg(test)]
    pub(crate) fn open_transfer_menu_for_test(
        &mut self,
        id: TransferId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_transfer_menu(id, gpui::point(px(200.), px(200.)), window, cx);
    }

    /// Shift+F10: the menu of the row under the cursor.
    fn open_transfer_cursor_menu(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let inspection = &self.transfer_inspection;
        let Some((id, index)) = inspection.cursors.get(&scope).and_then(|cursor| {
            let rows = inspection.index.rows(scope);
            let index = rows.iter().position(|row| row.id == cursor.id)?;
            Some((cursor.id, index))
        }) else {
            return false;
        };
        if scope.is_some() {
            return false;
        }
        let height = self.transfer_row_height(scope);
        let position = self.drawer_row_point(inspection.list(scope), index, height);
        self.open_transfer_menu(id, position, window, cx);
        true
    }

    /// The open menu of a transfer. What it offers follows the task: one that finished
    /// while its menu was open is no longer offered a cancel.
    fn transfer_menu(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let Some(RowTarget::Transfer(id)) = self.drawer_row_target(BottomDrawerTab::Transfers)
        else {
            return None;
        };
        let task = self.transfers.get(id)?;
        let locale = self.workspace.locale();
        let actions = self.task_actions(task, true);
        let items = actions
            .iter()
            .map(|action| {
                let words = action.label(task, self.strings(), locale);
                let words = if action.path(task).is_some() {
                    format!("{} · {words}", copy::ux_for(locale).files_copy_path)
                } else {
                    words.to_owned()
                };
                PickerItem::new(format!("transfers.menu.{}", action.key(task)), words)
            })
            .collect();
        self.drawer_row_popover(
            BottomDrawerTab::Transfers,
            items,
            move |view, index, _window, cx| {
                if let Some(action) = actions.get(index) {
                    view.run_transfer_choice(id, *action, cx);
                }
            },
            cx,
        )
    }

    #[cfg(feature = "ui-capture")]
    pub fn capture_failed_transfer_details(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(task) = self
            .transfers
            .for_session(id)
            .find(|task| actions::recoverable(task))
            .map(Transfer::id)
        else {
            return false;
        };
        let scope = (!self
            .bottom_drawer_showing(crate::app::workbench::BottomDrawerTab::Transfers))
        .then_some(id);
        if self.inspected_transfer(scope) != Some(task) {
            self.toggle_transfer_detail(scope, task, window, cx);
        }
        true
    }
}
