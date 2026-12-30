//! What can be done with a record from its row: the quiet buttons at its end, the
//! context menu that holds every command, and the keyboard's way to both (ADR-2).
use super::catalog::Entry;
use super::*;
use crate::app::hosts::HomeSection;
use crate::app::view::Destination;
use crate::app::view::shell::{PickerItem, PickerKind};
use gpui::{FocusHandle, Pixels, Point};

/// The most buttons a row shows: two copies, the edit and the menu.
pub(super) const ROW_COMMANDS: usize = 4;

/// The controls beside the search, in the order Tab walks them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    /// "Needs attention", drawn only while something does.
    Attention,
    /// The filter menu.
    Filter,
    /// Drops the filter in force, drawn only while there is one.
    Clear,
}

/// How many [`Tool`]s there are.
pub(super) const TOOLS: usize = 3;

/// The record whose context menu is open, and where it was asked for.
#[derive(Clone, Copy)]
pub(super) struct RowMenu {
    record: SecurityRecord,
    position: Point<Pixels>,
}

/// One command of a record's row or menu.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RowCommand {
    Open,
    CopyPublicKey(KeyId),
    CopyUser(CredentialId),
    CopyPassword(CredentialId),
    Start(SecurityAction),
    More,
}

/// A control of the vault that can hold the keyboard. A row's is named by its record: the
/// same handle serves whichever row the cursor is on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    Row(SecurityRecord, RowCommand),
    Tool(Tool),
    List,
    Search,
    Unlock,
    /// Any control in the card of this record.
    Detail(SecurityRecord),
}

/// The buttons at the end of a row, in the order Tab walks them. Beside an open detail
/// card, which has a button for everything, only the menu is left: the row is narrow.
fn row_commands(entry: &Entry, inspector: bool) -> Vec<RowCommand> {
    let mut commands = Vec::with_capacity(ROW_COMMANDS);
    if !inspector {
        match entry.record {
            SecurityRecord::Key(id) => commands.extend([
                RowCommand::CopyPublicKey(id),
                RowCommand::Start(SecurityAction::EditKey(id)),
            ]),
            SecurityRecord::Credential(id) => {
                if entry.has_user() {
                    commands.push(RowCommand::CopyUser(id));
                }
                commands.extend([
                    RowCommand::CopyPassword(id),
                    RowCommand::Start(SecurityAction::EditCredential(id)),
                ]);
            }
        }
    }
    commands.push(RowCommand::More);
    commands
}

impl ShelluneView {
    fn vault_entry(&self, record: SecurityRecord) -> Option<&Entry> {
        self.security
            .catalog()
            .iter()
            .find(|entry| entry.record == record)
    }

    /// Runs one command of `record`, from its button or from the menu. The password is
    /// copied behind the same verification as everywhere else and is never drawn.
    fn run_row_command(
        &mut self,
        record: SecurityRecord,
        command: RowCommand,
        cx: &mut Context<Self>,
    ) {
        if self.vault_locked() {
            return;
        }
        let content = self.security.content.as_ref();
        match command {
            RowCommand::Open => self.security_pick(record, cx),
            RowCommand::CopyPublicKey(id) => {
                if let Some(key) = content.and_then(|vault| vault.key(id)) {
                    self.copy_text(key.meta().public_key().to_owned(), cx);
                }
            }
            RowCommand::CopyUser(id) => {
                if let Some(user) = content
                    .and_then(|vault| vault.credential(id))
                    .and_then(|entry| entry.meta().user())
                {
                    self.copy_text(user.to_owned(), cx);
                }
            }
            RowCommand::CopyPassword(id) => self.security_copy_password(id, cx),
            RowCommand::Start(action) => self.security_start(action, cx),
            RowCommand::More => {}
        }
    }

    /// The end of a row: when the record was made and, in the same place while the row has
    /// the pointer or the keyboard, its buttons. They are under the one rule for hiding
    /// them. A press in the gap between two of them is spent here rather than opening the
    /// record.
    pub(super) fn vault_row_actions(
        &self,
        entry: &Entry,
        number: usize,
        inspector: bool,
        created: String,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let record = entry.record;
        let kind = if entry.is_key() { "key" } else { "credential" };
        let cursor = self.security.cursor == Some(record);
        let mut buttons = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HALF));
        for (index, command) in row_commands(entry, inspector).into_iter().enumerate() {
            // Only the row under the keyboard's cursor has places in the focus order, so
            // a vault of any size is a few stops long.
            let stop = cursor.then(|| self.security.row_focus[index].clone());
            buttons = buttons.child(self.vault_row_button(record, kind, number, command, stop, cx));
        }
        let attention = components::Attention {
            selected: self.security.detail == Some(record),
            cursor,
            menu_open: self.vault_menu_target() == Some(record),
        };
        // Beside the open card the row is narrow, and its end has room for the menu alone.
        let made = (!inspector && !attention.holds()).then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_end()
                .group_hover(components::ROW_GROUP, |style| style.opacity(0.0))
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(created),
                )
        });
        div()
            .id(SharedString::from(format!(
                "security.{kind}.commands.{number}"
            )))
            .relative()
            .flex()
            .flex_none()
            .justify_end()
            .children(made)
            .when(!inspector, |slot| {
                let gaps = metrics.space(spacing::HALF) * (ROW_COMMANDS - 1) as f32;
                slot.w(metrics.hit_target() * ROW_COMMANDS as f32 + gaps)
            })
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(components::RevealedActions::new(
                format!("security.{kind}.actions.{number}"),
                components::ROW_GROUP,
                attention,
                buttons,
            ))
    }

    fn vault_row_button(
        &self,
        record: SecurityRecord,
        kind: &'static str,
        number: usize,
        command: RowCommand,
        stop: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let (name, icon, label) = match command {
            RowCommand::CopyPublicKey(_) => ("copy", Icon::Copy, strings.copy_public_key),
            RowCommand::CopyUser(_) => ("copy-user", Icon::Copy, strings.copy_username),
            RowCommand::CopyPassword(_) => ("copy-password", Icon::Lock, strings.copy_password),
            RowCommand::Start(_) => ("edit", Icon::Pencil, strings.edit),
            RowCommand::Open | RowCommand::More => ("more", Icon::More, copy::ux().home_card_more),
        };
        let blocked = matches!(command, RowCommand::Start(_))
            && (self.security.busy() || self.security.dialog.is_some());
        let selector = format!("security.{kind}.{name}.{number}");
        let button = components::icon_only_button(icon, metrics)
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(label))
            .when(blocked, |button| button.opacity(0.45));
        match stop {
            Some(stop) => components::tab_button(button).track_focus(&stop),
            None => button,
        }
        // A press leaves the keys with the list, and the menu opens on it, as every menu
        // does.
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                window.prevent_default();
                window.focus(&this.security.list_focus);
                if command == RowCommand::More {
                    cx.stop_propagation();
                    this.open_vault_menu(record, event.position, window, cx);
                }
            }),
        )
        .on_click(
            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                if command != RowCommand::More {
                    this.run_row_command(record, command, cx);
                } else if event.is_keyboard() {
                    this.open_vault_menu(record, event.position(), window, cx);
                }
            }),
        )
    }

    // -----------------------------------------------------------------------
    // The context menu
    // -----------------------------------------------------------------------

    /// The record whose menu is open.
    fn vault_menu_target(&self) -> Option<SecurityRecord> {
        self.security
            .row_menu
            .filter(|_| self.picker_is_open(PickerKind::VaultRow))
            .map(|menu| menu.record)
    }

    /// Everything that can be done with `record`: whatever a row hides is here.
    fn vault_menu_items(&self, record: SecurityRecord) -> Vec<(PickerItem, RowCommand)> {
        let Some(entry) = self.vault_entry(record) else {
            return Vec::new();
        };
        let strings = self.security_strings();
        let free = !self.security.busy() && self.security.dialog.is_none();
        let item = |name: &str, label: &'static str, icon| {
            PickerItem::new(format!("security.menu.{name}"), label.trim_end_matches('…')).icon(icon)
        };
        let start = |name: &str, label, icon, action| {
            (
                item(name, label, icon).enabled(free),
                RowCommand::Start(action),
            )
        };
        let mut items = vec![(
            item("open", strings.trust_details_action, Icon::Info),
            RowCommand::Open,
        )];
        match record {
            SecurityRecord::Key(id) => {
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                items.push((
                    item("copy", strings.copy_public_key, Icon::Copy),
                    RowCommand::CopyPublicKey(id),
                ));
                items.push(start(
                    "deploy",
                    minimal.deploy_key_action,
                    Icon::Upload,
                    SecurityAction::DeployKey(id),
                ));
                items.push(start(
                    "edit",
                    strings.edit,
                    Icon::Pencil,
                    SecurityAction::EditKey(id),
                ));
                let (mut rotate, command) = start(
                    "rotate",
                    strings.rotate,
                    Icon::Refresh,
                    SecurityAction::RotateKey(id),
                );
                if self.referencing_records(Some(id), None).is_empty() {
                    rotate = rotate
                        .enabled(false)
                        .tooltip(strings.rotate_disabled_unused);
                }
                items.push((rotate, command));
                items.push(start(
                    "export",
                    strings.export_short,
                    Icon::Upload,
                    SecurityAction::ExportKey(id),
                ));
                items.push(start(
                    "delete",
                    strings.delete,
                    Icon::Trash,
                    SecurityAction::DeleteKey(id),
                ));
            }
            SecurityRecord::Credential(id) => {
                if entry.has_user() {
                    items.push((
                        item("copy-user", strings.copy_username, Icon::Copy),
                        RowCommand::CopyUser(id),
                    ));
                }
                items.push((
                    item("copy-password", strings.copy_password, Icon::Lock),
                    RowCommand::CopyPassword(id),
                ));
                items.push(start(
                    "edit",
                    strings.edit,
                    Icon::Pencil,
                    SecurityAction::EditCredential(id),
                ));
                items.push(start(
                    "duplicate",
                    strings.duplicate,
                    Icon::Layers,
                    SecurityAction::DuplicateCredential(id),
                ));
                items.push(start(
                    "delete",
                    strings.delete,
                    Icon::Trash,
                    SecurityAction::DeleteCredential(id),
                ));
            }
        }
        items
    }

    /// Opens the menu of `record` at `position`, over a row that becomes the cursor's.
    pub(super) fn open_vault_menu(
        &mut self,
        record: SecurityRecord,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.vault_menu_items(record).len();
        if count == 0 {
            return;
        }
        self.close_picker(window, cx);
        self.settings_nav.clear_nav_focus();
        self.security.cursor = Some(record);
        // The menu hands the keyboard back to the list, whichever way it was opened.
        window.focus(&self.security.list_focus);
        self.security.row_menu = Some(RowMenu { record, position });
        self.toggle_picker(PickerKind::VaultRow, count, window, cx);
    }

    /// Shift+F10: the menu of the row under the cursor, just below it.
    fn open_vault_cursor_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let visible = self.security_visible_records(cx);
        let Some(index) = self
            .security
            .cursor
            .and_then(|record| visible.iter().position(|row| *row == record))
        else {
            return false;
        };
        let position = self.vault_menu_position(index, cx);
        self.open_vault_menu(visible[index], position, window, cx);
        true
    }

    /// The open menu, drawn where it was asked for.
    pub(super) fn vault_menu(&self, cx: &mut Context<Self>) -> Option<gpui::Anchored> {
        let record = self.vault_menu_target()?;
        let position = self.security.row_menu?.position;
        let (items, commands): (Vec<_>, Vec<_>) = self.vault_menu_items(record).into_iter().unzip();
        let menu = self.picker_popover(
            PickerKind::VaultRow,
            items,
            move |this, index, _window, cx| {
                if let Some(command) = commands.get(index) {
                    this.run_row_command(record, *command, cx);
                }
            },
            cx,
        )?;
        Some(gpui::anchored().position(position).child(div().child(menu)))
    }

    // -----------------------------------------------------------------------
    // The keyboard
    // -----------------------------------------------------------------------

    /// How many records need attention, whatever the search and the filter show.
    pub(super) fn vault_attention_count(&self) -> usize {
        self.security
            .catalog()
            .iter()
            .filter(|entry| entry.attention)
            .count()
    }

    /// The controls beside the search that are drawn now, in order.
    pub(super) fn vault_tools(&self) -> Vec<Tool> {
        let filter = self.security.filter;
        let mut tools = Vec::with_capacity(TOOLS);
        if filter != SecurityFilter::Attention && self.vault_attention_count() > 0 {
            tools.push(Tool::Attention);
        }
        if filter != SecurityFilter::All {
            tools.push(Tool::Clear);
        }
        tools.push(Tool::Filter);
        tools
    }

    /// What Tab walks after the list: the buttons of the cursor's row, then the controls
    /// beside the search.
    fn vault_stops(&self, cx: &App) -> Vec<(FocusHandle, Stop)> {
        if !self.vault_search_drawn() {
            return Vec::new();
        }
        let visible = self.security_visible_records(cx);
        let inspector = self.vault_detail_drawn(cx);
        let row = self
            .security
            .cursor
            .filter(|record| visible.contains(record))
            .and_then(|record| self.vault_entry(record));
        let commands = row.into_iter().flat_map(|entry| {
            row_commands(entry, inspector)
                .into_iter()
                .map(|command| Stop::Row(entry.record, command))
        });
        self.security
            .row_focus
            .iter()
            .cloned()
            .zip(commands)
            .chain(self.vault_tools().into_iter().map(|tool| {
                (
                    self.security.tool_focus[tool as usize].clone(),
                    Stop::Tool(tool),
                )
            }))
            .collect()
    }

    /// Shows the vault's page, from wherever the window is.
    pub(in crate::app::view) fn open_vault_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(Destination::Hosts, window, cx);
        self.show_home_section(HomeSection::Vault, cx);
    }

    /// Gives the keyboard to the vault's search, or to what stands in its place: the
    /// unlock button of a locked vault, or the page of an empty one.
    pub(in crate::app::view) fn focus_vault_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault_search_drawn() {
            window.focus(&self.security_search_focus(cx));
            cx.notify();
        } else {
            self.vault_take_keyboard(window, cx);
        }
    }

    /// Whether the search and the controls beside it are drawn.
    pub(super) fn vault_search_drawn(&self) -> bool {
        !self.vault_locked()
            && (!self.security.catalog().is_empty() || !self.security.query.is_empty())
    }

    /// Whether `handle` belongs to the vault, and which control it is in the coming frame:
    /// `None` inside when that control is no longer there.
    fn vault_stop_of(&self, handle: &FocusHandle, cx: &App) -> Option<Option<Stop>> {
        let locked = self.vault_locked();
        if self.security.unlock_focus == *handle {
            return Some(locked.then_some(Stop::Unlock));
        }
        if *handle == self.security.list_focus {
            let rows = !self.security_visible_records(cx).is_empty();
            return Some((!locked && (rows || !self.vault_search_drawn())).then_some(Stop::List));
        }
        if *handle == self.security_search_focus(cx) {
            return Some(self.vault_search_drawn().then_some(Stop::Search));
        }
        let security = &self.security;
        if !security.row_focus.contains(handle) && !security.tool_focus.contains(handle) {
            return None;
        }
        let mut stops = self.vault_stops(cx).into_iter();
        Some(stops.find(|(stop, _)| stop == handle).map(|(_, stop)| stop))
    }

    /// Before a frame is built: moves the keyboard off a control of the vault that is not
    /// in it, or that now belongs to another record, and drops a menu whose record or
    /// page has gone.
    pub(in crate::app::view) fn vault_settle_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.is_security_keys_surface_visible();
        let covered = self.palette.is_some() || self.has_blocking_modal(cx);
        let menu_gone = match self.open_picker_kind() {
            Some(PickerKind::VaultNew) => !shown || self.vault_locked(),
            Some(PickerKind::VaultFilter) => !shown || !self.vault_search_drawn(),
            Some(PickerKind::VaultRow) => {
                !shown
                    || self.security.row_menu.is_none_or(|menu| {
                        !self.security_visible_records(cx).contains(&menu.record)
                    })
            }
            _ => false,
        };
        if menu_gone {
            self.open_picker = None;
            if shown && !covered {
                self.vault_take_keyboard(window, cx);
            }
        }
        if covered {
            // What had the keyboard gets it back when the dialog closes.
            self.security.held_covered = true;
            return;
        }
        let uncovered = std::mem::take(&mut self.security.held_covered);
        if matches!(
            self.open_picker_kind(),
            Some(PickerKind::VaultFilter | PickerKind::VaultRow)
        ) {
            self.security.held_stop = Some((self.security.list_focus.clone(), Stop::List));
            return;
        }
        let focused = window.focused(cx).filter(|_| shown);
        if let Some(on) = &focused
            && self.security.detail_focus.card.contains(on, window)
        {
            // The card of the last frame. The keyboard stays in it only while the coming
            // frame draws the same record.
            let held = self.security.held_stop.take().map(|(_, stop)| stop);
            let record = self.security.detail.filter(|_| self.vault_detail_drawn(cx));
            match (record, held) {
                (Some(record), Some(Stop::Detail(was))) if was != record => {
                    self.vault_take_keyboard(window, cx);
                }
                (Some(record), _) => {
                    self.security.held_stop = Some((on.clone(), Stop::Detail(record)));
                }
                (None, _) => self.vault_take_keyboard(window, cx),
            }
            return;
        }
        if uncovered
            && self.security.held_stop.is_some()
            && focused.as_ref().is_some_and(|on| self.is_page_focus(on))
        {
            // Pressing a button of a question without a field leaves the bare page.
            self.security.held_stop = None;
            self.vault_take_keyboard(window, cx);
            return;
        }
        let Some((handle, stop)) =
            focused.and_then(|handle| Some((handle.clone(), self.vault_stop_of(&handle, cx)?)))
        else {
            self.security.held_stop = None;
            return;
        };
        let before = self.security.held_stop.take();
        match stop {
            Some(stop) if before.is_none_or(|(had, was)| had != handle || was == stop) => {
                self.security.held_stop = Some((handle, stop));
            }
            _ => {
                self.vault_take_keyboard(window, cx);
            }
        }
    }

    /// Keeps the keyboard in the vault when the control that had it is gone from the
    /// screen, and answers whether it did.
    pub(in crate::app::view) fn vault_keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.palette.is_some()
            || self.has_blocking_modal(cx)
            || !self.is_security_keys_surface_visible()
        {
            return false;
        }
        let Some((_, stop)) = self.security.held_stop.take() else {
            return false;
        };
        if matches!(stop, Stop::Detail(record) if self.security.detail == Some(record))
            && self.vault_detail_drawn(cx)
        {
            // One button of the card gave way to another, such as "unbind" to its question.
            self.focus_vault_detail(window, cx);
        } else {
            self.vault_take_keyboard(window, cx);
        }
        true
    }

    /// Gives the keyboard to the list, to the search when nothing is listed, or to the
    /// unlock button of a locked vault.
    fn vault_take_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_nav.clear_nav_focus();
        if self.vault_locked() {
            window.focus(&self.security.unlock_focus);
        } else if self
            .security
            .cursor
            .is_some_and(|record| self.security_visible_records(cx).contains(&record))
        {
            // The row may have been scrolled away on purpose, so it is not brought back.
            window.focus(&self.security.list_focus);
        } else if !self.security_focus_list(window, cx) {
            if self.vault_search_drawn() {
                window.focus(&self.security_search_focus(cx));
            } else {
                // Empty, or being read again: the page stands in for the list.
                window.focus(&self.security.list_focus);
            }
        }
        cx.notify();
    }

    /// Tab from the list: into the cursor's row, which is scrolled into view first.
    /// Answers whether there was somewhere to go.
    pub(super) fn focus_vault_stops(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let visible = self.security_visible_records(cx);
        self.reveal_vault_row(self.security.cursor, &visible, cx);
        let stops = self.vault_stops(cx);
        if let Some((first, _)) = stops.first() {
            window.focus(first);
        }
        cx.notify();
        !stops.is_empty()
    }

    /// The keys while one of [`Self::vault_stops`] holds the keyboard. Answers whether the
    /// key was spent; `None` is every other case, and any key a stop has no use for goes
    /// back to the list first and is read there.
    pub(super) fn vault_stop_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if self.security.detail_focus.card.contains_focused(window, cx) {
            return self.vault_detail_key(event, window, cx);
        }
        let focused = |stop: &FocusHandle| stop.is_focused(window);
        if !self.security.row_focus.iter().any(focused)
            && !self.security.tool_focus.iter().any(focused)
        {
            return None;
        }
        let stops = self.vault_stops(cx);
        let here = stops.iter().position(|(stop, _)| focused(stop));
        let modifiers = event.keystroke.modifiers;
        let bare = modifiers.number_of_modifiers() == 0;
        let back = modifiers.shift && modifiers.number_of_modifiers() == 1;
        let search = self.security_search_focus(cx);
        let list = if self.security_visible_records(cx).is_empty() {
            search.clone()
        } else {
            self.security.list_focus.clone()
        };
        let (next, spent) = match (event.keystroke.key.as_str(), here) {
            // The focused button runs when the key comes up.
            ("enter" | "space", Some(_)) if bare => return Some(false),
            ("tab", Some(here)) if bare => {
                let next = stops.get(here + 1).map(|(stop, _)| stop.clone());
                if next.is_none() && self.vault_detail_drawn(cx) {
                    self.focus_vault_detail(window, cx);
                    return Some(true);
                }
                (next.unwrap_or(search), true)
            }
            ("tab", Some(here)) if back && here > 0 => (stops[here - 1].0.clone(), true),
            ("tab", _) if bare || back => (list, true),
            ("escape", _) if bare => (list, true),
            _ => (list, false),
        };
        window.focus(&next);
        cx.notify();
        spent.then_some(true)
    }

    /// The keys while a button of the open record's card holds the keyboard, as
    /// [`Self::vault_stop_key`]. Tab goes through the card and on to the search.
    fn vault_detail_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let modifiers = event.keystroke.modifiers;
        let bare = modifiers.number_of_modifiers() == 0;
        let back = modifiers.shift && modifiers.number_of_modifiers() == 1;
        match event.keystroke.key.as_str() {
            // The focused button runs when the key comes up, and Escape closes the card.
            "enter" | "space" | "escape" if bare => return Some(false),
            "tab" if bare || back => {
                if back {
                    window.focus_prev();
                } else {
                    window.focus_next();
                }
                if self.security.detail_focus.card.contains_focused(window, cx) {
                    self.reveal_vault_detail_focus(window, cx);
                } else if back {
                    let stops = self.vault_stops(cx);
                    let last = stops.last().map(|(stop, _)| stop.clone());
                    window.focus(&last.unwrap_or_else(|| self.security.list_focus.clone()));
                } else {
                    window.focus(&self.security_search_focus(cx));
                }
                cx.notify();
                return Some(true);
            }
            _ => {}
        }
        window.focus(&self.security.list_focus);
        cx.notify();
        None
    }

    /// Shift+F10 on the list. Answers whether the key was spent.
    pub(super) fn vault_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.keystroke.modifiers;
        modifiers.shift
            && modifiers.number_of_modifiers() == 1
            && event.keystroke.key.eq_ignore_ascii_case("f10")
            && self.security_list_focused(window)
            && self.open_vault_cursor_menu(window, cx)
    }
}
