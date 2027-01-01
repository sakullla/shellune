//! The dialog that creates or edits a saved host.
//!
//! A host is a few facts filled in together: where it is, who signs in, how they sign
//! in and what to run once connected. They used to sit in a card pushed into the hosts
//! list, which moved the list and mixed the form with the import panel. A dialog keeps
//! the form in one place over a dimmed window, with the sign-in choice deciding which
//! fields are asked for.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, ScrollHandle, SharedString,
    Stateful, Window, canvas, div, px,
};
use shellune_core::{
    AuthMethodKind, ConnectionRecord, GroupPath, HostConfig, HostId, ProtocolKind,
    RdpCertificatePolicy, SecretString, SerialFlow, SerialParity, SerialStopBits, TabAccent,
    TransferProtocol, VncSecurity, X11Forwarding,
};
use shellune_terminal::{BackspaceMode, DeleteMode, EnterMode, TerminalCharset};

use super::connection::MethodForm;
use super::proxy_form::{ProxyForm, StopKey};
use super::shell::{ModalBehaviour, ModalContent};
use super::{HostFields, ShelluneView};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::copy::workbench_ux::workbench_ux_for;
use crate::app::hosts::{
    ConnectionChoice, ConnectionField, ConnectionFormField, HostDraft, HostField, all_host_tags,
    connection_problem_text, parse_host_tags_input,
};
use crate::app::icons::{self, Icon};
use crate::app::remote::{self, ChainDraft, MethodChoice};
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

// A checkbox with its label is the shared component.
use crate::app::components::checkbox;

mod chrome;
mod controls;
pub(super) use controls::{HostEditorControls, HostSwitch};

/// The modal both forms of the host editor are drawn in.
///
/// One dialog asks for a host, whichever protocol that host speaks: changing the
/// protocol changes what the dialog asks, not which dialog is up. The id is therefore
/// shared. GPUI keys the entrance animation by it, and a per-protocol id replayed the
/// entrance on every switch - the dialog went transparent and slid eight pixels, which
/// is seen as the whole window flashing (R7).
const HOST_EDITOR_ID: &str = "hosts.editor";

/// Stable selector suffix for a host colour choice (R1).
fn host_color_selector(accent: TabAccent) -> &'static str {
    match accent {
        TabAccent::Iris => "iris",
        TabAccent::Violet => "violet",
        TabAccent::Teal => "teal",
        TabAccent::Lime => "lime",
        TabAccent::Orchid => "orchid",
        TabAccent::Clay => "clay",
    }
}

/// How many candidates the jump picker shows before its list scrolls.
const JUMP_PICKER_ROWS: f32 = 6.0;

/// How many group candidates the searchable group selector shows before scrolling (R12).
const GROUP_PICKER_ROWS: f32 = 5.0;

/// The widest a host's name is drawn in the jump picker before its address.
const JUMP_NAME_MAX_WIDTH: f32 = 200.0;

/// The least width of one override number of the host form.
const CONNECTION_FIELD_MIN_WIDTH: f32 = 120.0;

/// Minimum width of each field when Name, Group, and Tags share one three-column row.
const TRIPLE_FIELD_MIN_WIDTH: f32 = 140.0;

/// Maximum tag autocomplete suggestions shown below the tag chip input (R3).
const TAG_SUGGESTION_LIMIT: usize = 8;

/// Timeout for non-destructive Test Connection probes when no override is configured (R3).
const HOST_TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Polling interval while driving a background Test Connection probe (R3).
const HOST_TEST_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The pages of the SSH form's Advanced part. What a host needs before it can be dialled
/// is on the form itself; everything optional is on one of these (R9, ADR-10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostEditorTab {
    #[default]
    General,
    AuthSecurity,
    NetworkJump,
    Automation,
}

impl HostEditorTab {
    pub(super) const ALL: [Self; 4] = [
        Self::General,
        Self::AuthSecurity,
        Self::NetworkJump,
        Self::Automation,
    ];

    pub(super) fn selector(self) -> &'static str {
        match self {
            Self::General => "hosts.editor.tab.general",
            Self::AuthSecurity => "hosts.editor.tab.auth",
            Self::NetworkJump => "hosts.editor.tab.network",
            Self::Automation => "hosts.editor.tab.automation",
        }
    }

    fn label(
        self,
        wb: &'static crate::app::copy::workbench_ux::WorkbenchUxStrings,
    ) -> &'static str {
        match self {
            Self::General => wb.host_tab_general,
            Self::AuthSecurity => wb.host_tab_auth,
            Self::NetworkJump => wb.host_tab_network,
            Self::Automation => wb.host_tab_automation,
        }
    }

    /// The page that holds a refused field, or `None` for one of the first screen.
    fn for_problem(which: Result<HostField, ConnectionField>) -> Option<Self> {
        match which {
            Err(_) => Some(Self::NetworkJump),
            Ok(
                HostField::Name
                | HostField::Address
                | HostField::Port
                | HostField::User
                | HostField::IdentityFile
                | HostField::Secret,
            ) => None,
            Ok(HostField::Group | HostField::Tags | HostField::Notes) => Some(Self::General),
            Ok(
                HostField::ProxyCommand
                | HostField::ProxyHost
                | HostField::ProxyPort
                | HostField::ProxyUser
                | HostField::SftpRemoteDir,
            ) => Some(Self::NetworkJump),
            Ok(HostField::StartupCommand) => Some(Self::Automation),
        }
    }
}

/// The pages of the Advanced part of the other protocols' forms (RDP, VNC, Serial,
/// Telnet).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ConnectionEditorTab {
    #[default]
    General,
    Options,
    Network,
    Automation,
}

impl ConnectionEditorTab {
    pub(super) fn for_protocol(protocol: ProtocolKind) -> &'static [Self] {
        match protocol {
            ProtocolKind::Rdp | ProtocolKind::Vnc => &[Self::General, Self::Options, Self::Network],
            ProtocolKind::Serial => &[Self::General, Self::Options, Self::Automation],
            ProtocolKind::Telnet => &[Self::General, Self::Network, Self::Automation],
            ProtocolKind::Ssh => &[Self::General],
        }
    }

    pub(super) fn selector(self) -> &'static str {
        match self {
            Self::General => "connection.editor.tab.general",
            Self::Options => "connection.editor.tab.options",
            Self::Network => "connection.editor.tab.network",
            Self::Automation => "connection.editor.tab.automation",
        }
    }

    fn label(
        self,
        protocol: ProtocolKind,
        wb: &'static crate::app::copy::workbench_ux::WorkbenchUxStrings,
    ) -> &'static str {
        match self {
            Self::General => wb.host_tab_general,
            Self::Options => match protocol {
                ProtocolKind::Rdp => wb.connection_tab_display_devices,
                ProtocolKind::Vnc => wb.connection_tab_display_security,
                ProtocolKind::Serial => wb.connection_tab_port_settings,
                _ => wb.connection_tab_display_devices,
            },
            Self::Network => match protocol {
                ProtocolKind::Telnet => wb.host_tab_network,
                _ => wb.connection_tab_network,
            },
            Self::Automation => wb.host_tab_automation,
        }
    }

    /// The page that holds `field`, or `None` for one of the first screen.
    fn for_field(field: ConnectionFormField) -> Option<Self> {
        Some(match field {
            ConnectionFormField::Group | ConnectionFormField::Tags => Self::General,
            ConnectionFormField::Name
            | ConnectionFormField::Address
            | ConnectionFormField::Port
            | ConnectionFormField::User
            | ConnectionFormField::Domain
            | ConnectionFormField::Secret
            | ConnectionFormField::Device
            | ConnectionFormField::Baud => return None,
            ConnectionFormField::Certificate
            | ConnectionFormField::Security
            | ConnectionFormField::Clipboard
            | ConnectionFormField::Audio
            | ConnectionFormField::DriveFolder
            | ConnectionFormField::DataBits
            | ConnectionFormField::Parity
            | ConnectionFormField::StopBits
            | ConnectionFormField::Flow
            | ConnectionFormField::LocalEcho => Self::Options,
            ConnectionFormField::ProxyHost
            | ConnectionFormField::ProxyPort
            | ConnectionFormField::ProxyUser => Self::Network,
        })
    }
}

/// Status of one diagnostic stage inside a non-destructive Test Connection run (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostTestStageStatus {
    Pending,
    Running,
    Passed,
    Warning,
    Failed,
    Skipped,
}

/// One diagnostic stage inside a Test Connection run (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HostTestStage {
    pub label: &'static str,
    pub status: HostTestStageStatus,
    pub detail: Option<String>,
}

/// Overall state of a non-destructive Test Connection run (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostTestOutcome {
    Running,
    Passed,
    Failed,
    Cancelled,
}

/// Active or completed non-destructive Test Connection state in the Host Editor (R3).
pub(super) struct HostTestState {
    pub id: u64,
    pub outcome: HostTestOutcome,
    pub stages: [HostTestStage; 3],
    pub summary: String,
    pub task: Option<gpui::Task<()>>,
    pub cancel: Arc<AtomicBool>,
}

impl HostTestState {
    fn new(
        id: u64,
        wb: &'static crate::app::copy::workbench_ux::WorkbenchUxStrings,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            id,
            outcome: HostTestOutcome::Running,
            stages: [
                HostTestStage {
                    label: wb.host_test_stage_network,
                    status: HostTestStageStatus::Running,
                    detail: None,
                },
                HostTestStage {
                    label: wb.host_test_stage_handshake,
                    status: HostTestStageStatus::Pending,
                    detail: None,
                },
                HostTestStage {
                    label: wb.host_test_stage_auth,
                    status: HostTestStageStatus::Pending,
                    detail: None,
                },
            ],
            summary: wb.host_test_running.to_owned(),
            task: None,
            cancel,
        }
    }
}

/// One row of the group dropdown.
enum GroupChoice {
    /// A group that is saved or that a saved record names.
    Saved(GroupPath),
    /// The typed path, which saving creates.
    New(String),
}

/// Which form's jump chain a jump list and its picker work on.
///
/// The SSH host form and the Telnet form both reach their target through an ordered
/// chain of saved SSH hosts, and both edit it the same way: numbered hops that move up
/// and down, and one button that opens the searchable picker (R3, R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JumpTarget {
    /// The chain of the SSH host draft.
    Host,
    /// The chain of the Telnet connection draft.
    Telnet,
}

impl JumpTarget {
    /// The start every selector of this chain's rows and picker shares.
    fn selector_root(self) -> &'static str {
        match self {
            Self::Host => "hosts.jump",
            Self::Telnet => "connection.telnet.jump",
        }
    }

    /// The selector of one part of this chain's list or picker, such as `add`.
    fn selector(self, part: &str) -> String {
        format!("{}.{part}", self.selector_root())
    }
}

/// The jump host picker of the host dialog, while it is open (R3).
///
/// It is a search field over the saved SSH hosts that can still be added, with one
/// candidate marked for the keyboard. Each pick adds a hop and leaves the picker open
/// with an empty search, so a chain of several hops is built without reopening it.
pub(super) struct JumpPicker {
    /// The form whose chain a pick is added to.
    target: JumpTarget,
    search: Entity<TextField>,
    /// The search the candidates were last narrowed by: a new phrase moves the mark
    /// back to the first candidate, a caret move does not.
    phrase: String,
    /// The candidate Enter adds, as an index into the narrowed list.
    highlight: usize,
    scroll: ScrollHandle,
    /// Whether the dialog body still has to scroll the just-opened picker into view.
    reveal: Rc<Cell<bool>>,
}

impl ShelluneView {
    /// Opens the jump picker with an empty search that has the keyboard, or closes it
    /// when it is already open.
    pub(super) fn toggle_jump_picker(
        &mut self,
        target: JumpTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.jump_picker.is_some() {
            self.close_jump_picker(window, cx);
            return;
        }
        let placeholder = copy::ux_for(self.workspace.locale()).host_jump_search;
        let search = cx.new(|cx| {
            let mut field = TextField::new(placeholder, cx);
            field.set_leading_icon(Icon::Search, cx);
            field
        });
        // A new phrase marks the first candidate again; the list itself is read from
        // the field on every draw.
        cx.observe(&search, |this, search, cx| {
            let text = search.read(cx).text().to_owned();
            if let Some(picker) = this.jump_picker.as_mut()
                && picker.phrase != text
            {
                picker.phrase = text;
                picker.highlight = 0;
                picker.scroll.scroll_to_item(0);
            }
            cx.notify();
        })
        .detach();
        window.focus(search.read(cx).focus_handle());
        self.jump_picker = Some(JumpPicker {
            target,
            search,
            phrase: String::new(),
            highlight: 0,
            scroll: ScrollHandle::new(),
            reveal: Rc::new(Cell::new(true)),
        });
        cx.notify();
    }

    /// Puts the open picker's placeholder in the current language.
    pub(super) fn relabel_jump_picker(&self, cx: &mut Context<Self>) {
        if let Some(picker) = self.jump_picker.as_ref() {
            let placeholder = copy::ux_for(self.workspace.locale()).host_jump_search;
            picker
                .search
                .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
        }
    }

    /// Closes the jump picker and gives the keyboard back to the "Add jump host" button
    /// that opened it, one of the form's stops on the SSH form and the Telnet form alike.
    pub(super) fn close_jump_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.jump_picker.take() {
            let open = match picker.target {
                JumpTarget::Host => self.host_fields.is_some(),
                JumpTarget::Telnet => self.protocol_fields.is_some(),
            };
            if open {
                window.focus(&self.jump_add_focus);
            } else {
                window.focus(&self.root_focus);
            }
            cx.notify();
        }
    }

    /// Whether the book holds no SSH host `target`'s chain could ever take: none at all,
    /// or - on the SSH form - only the host being edited.
    fn jump_book_is_empty(&self, target: JumpTarget) -> bool {
        match target {
            JumpTarget::Host => {
                let editing = self.hosts.draft().and_then(HostDraft::editing);
                self.book
                    .hosts()
                    .iter()
                    .all(|host| Some(host.id()) == editing)
            }
            JumpTarget::Telnet => self.book.hosts().is_empty(),
        }
    }

    /// The hosts the open picker offers for what is typed in it, in saved order.
    ///
    /// The book's hosts are its SSH hosts, so a desktop or serial record is never a
    /// hop. The SSH form leaves out the host being edited as well; a Telnet record is
    /// never an SSH host, so its chain cannot come back to itself.
    fn jump_picker_candidates(&self, cx: &App) -> Vec<HostId> {
        let Some(picker) = self.jump_picker.as_ref() else {
            return Vec::new();
        };
        let phrase = picker.search.read(cx).text();
        match picker.target {
            JumpTarget::Host => self
                .hosts
                .draft()
                .map(|draft| draft.jump_candidates(self.book.hosts(), phrase))
                .unwrap_or_default(),
            JumpTarget::Telnet => self
                .hosts
                .protocol_draft()
                .map(|draft| {
                    draft
                        .jump_candidates(self.book.hosts())
                        .into_iter()
                        .filter(|id| {
                            self.book
                                .host(*id)
                                .is_some_and(|host| crate::app::hosts::jump_matches(host, phrase))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Adds a picked host to the end of the chain and readies the picker for the next
    /// hop: the search is emptied, the mark is on the first candidate and the field
    /// keeps the keyboard.
    fn pick_jump(&mut self, id: HostId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.jump_picker.as_ref().map(|picker| picker.target) else {
            return;
        };
        self.add_jump(target, id, cx);
        if let Some(picker) = self.jump_picker.as_mut() {
            picker.phrase.clear();
            picker.highlight = 0;
            picker.scroll.scroll_to_item(0);
            let search = picker.search.clone();
            search.update(cx, |field, cx| field.set_text("", cx));
            window.focus(search.read(cx).focus_handle());
        }
        cx.notify();
    }

    /// Up and Down move the mark through the candidates and Enter adds the marked one.
    ///
    /// Escape is not here: the window's own Escape closes what floats on top first,
    /// and the picker is above the dialog.
    fn jump_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.number_of_modifiers() != 0 {
            return;
        }
        let candidates = self.jump_picker_candidates(cx);
        let Some(picker) = self.jump_picker.as_mut() else {
            return;
        };
        let last = candidates.len().saturating_sub(1);
        match event.keystroke.key.as_str() {
            "down" => {
                picker.highlight = (picker.highlight + 1).min(last);
                picker.scroll.scroll_to_item(picker.highlight);
            }
            "up" => {
                picker.highlight = picker.highlight.saturating_sub(1).min(last);
                picker.scroll.scroll_to_item(picker.highlight);
            }
            "enter" => {
                if let Some(id) = candidates.get(picker.highlight.min(last)).copied() {
                    self.pick_jump(id, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Opens the form of another protocol on the page only it has, for a capture. Nothing
    /// is saved.
    #[cfg(feature = "ui-capture")]
    pub fn capture_protocol_page(&mut self, protocol: ProtocolKind, cx: &mut Context<Self>) {
        self.open_create_host(cx);
        self.host_editor_controls.advanced_open.set(true);
        self.choose_host_protocol(protocol, cx);
        self.connection_editor_tab = if protocol == ProtocolKind::Telnet {
            ConnectionEditorTab::Network
        } else {
            ConnectionEditorTab::Options
        };
        self.host_editor_controls.reveal_advanced.set(true);
    }

    /// Shows the authentication fields of an empty host in an off-screen capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_host_auth_editor(&mut self, method: AuthMethodKind, cx: &mut Context<Self>) {
        self.open_create_host(cx);
        self.set_host_auth(method, cx);
        self.focus_host_dialog = false;
        if let Some(fields) = &self.host_fields {
            let field = if method.needs_key_path() {
                &fields.identity
            } else {
                &fields.secret
            };
            self.field_focus_pending = Some(field.read(cx).focus_handle().clone());
        }
        cx.notify();
    }

    /// Chooses how the host in the dialog signs in.
    fn set_host_auth(&mut self, kind: AuthMethodKind, cx: &mut Context<Self>) {
        self.host_auth_touched = true;
        if let Some(draft) = self.hosts.draft_mut() {
            let cleared_inherit = draft.set_inherit_auth(false);
            if draft.set_auth(kind) || cleared_inherit {
                let saved = draft.has_saved_secret();
                let strings = self.strings();
                let placeholder = if saved {
                    strings.host_secret_saved_placeholder
                } else if kind.needs_passphrase() {
                    strings.host_secret_passphrase
                } else {
                    strings.auth_password
                };
                if let Some(fields) = &self.host_fields {
                    fields
                        .secret
                        .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
                }
                self.mark_host_draft_dirty();
                self.clear_resolved_host_validation(cx);
                cx.notify();
            }
        }
    }

    fn toggle_remember(&mut self, cx: &mut Context<Self>) {
        self.host_auth_touched = true;
        if let Some(draft) = self.hosts.draft_mut() {
            draft.set_inherit_auth(false);
            let remember = !draft.remember();
            draft.set_remember(remember);
            self.mark_host_draft_dirty();
            cx.notify();
        }
    }

    /// Adds a saved SSH host to the end of the chain of `target`'s form.
    fn add_jump(&mut self, target: JumpTarget, id: HostId, cx: &mut Context<Self>) {
        match target {
            JumpTarget::Host => {
                if let Some(draft) = self.hosts.draft_mut()
                    && draft.add_jump(id)
                {
                    self.mark_host_draft_dirty();
                    self.clear_resolved_host_validation(cx);
                }
            }
            JumpTarget::Telnet => {
                if let Some(draft) = self.hosts.protocol_draft_mut()
                    && draft.add_jump(id)
                {
                    self.mark_host_draft_dirty();
                }
            }
        }
        cx.notify();
    }

    /// Takes the hop at `index` out of the chain of `target`'s form.
    fn remove_jump(&mut self, target: JumpTarget, index: usize, cx: &mut Context<Self>) {
        match target {
            JumpTarget::Host => {
                if let Some(draft) = self.hosts.draft_mut() {
                    draft.remove_jump(index);
                    self.mark_host_draft_dirty();
                    self.clear_resolved_host_validation(cx);
                }
            }
            JumpTarget::Telnet => {
                if let Some(draft) = self.hosts.protocol_draft_mut()
                    && draft.remove_jump(index)
                {
                    self.mark_host_draft_dirty();
                }
            }
        }
        cx.notify();
    }

    /// Moves the hop at `index` of `target`'s chain one place up or down.
    fn move_jump(&mut self, target: JumpTarget, index: usize, up: bool, cx: &mut Context<Self>) {
        match target {
            JumpTarget::Host => {
                if let Some(draft) = self.hosts.draft_mut() {
                    draft.move_jump(index, up);
                    self.mark_host_draft_dirty();
                }
            }
            JumpTarget::Telnet => {
                if let Some(draft) = self.hosts.protocol_draft_mut()
                    && draft.move_jump(index, up)
                {
                    self.mark_host_draft_dirty();
                }
            }
        }
        cx.notify();
    }

    /// The keyboard stops of the form whose chain `target` is, in drawn order.
    fn jump_form_stops(&self, target: JumpTarget) -> Vec<TabStop> {
        match target {
            JumpTarget::Host => self.host_dialog_tab_stops(),
            JumpTarget::Telnet => self.protocol_dialog_tab_stops(),
        }
    }

    /// How many hops the chain of `target`'s form holds.
    fn jump_chain_len(&self, target: JumpTarget) -> usize {
        match target {
            JumpTarget::Host => self.hosts.draft().map_or(0, |draft| draft.jumps().len()),
            JumpTarget::Telnet => self
                .hosts
                .protocol_draft()
                .map_or(0, |draft| draft.jumps().len()),
        }
    }

    /// Moves the keyboard from `handle`, one of the jump stops of `target`'s form, to
    /// the form's next stop, or its previous one for Shift+Tab.
    fn leave_jump_stop(
        &mut self,
        target: JumpTarget,
        handle: &FocusHandle,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stops = self.jump_form_stops(target);
        if let Some(index) = stops.iter().position(|stop| stop.is_control(handle)) {
            TabStop::step(&stops, index, back, window, cx);
        }
        cx.notify();
    }

    /// A key on the "Add jump host" button of the SSH or Telnet form, one of the
    /// form's stops: Enter or Space opens the picker, whose search then has the
    /// keyboard, and Tab and Shift+Tab go on to the form's next or previous stop (R3,
    /// R6).
    fn jump_add_key(
        &mut self,
        target: JumpTarget,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" | "space" if !modifiers.shift => {
                cx.stop_propagation();
                self.toggle_jump_picker(target, window, cx);
            }
            "tab" => {
                cx.stop_propagation();
                let handle = self.jump_add_focus.clone();
                self.leave_jump_stop(target, &handle, modifiers.shift, window, cx);
            }
            _ => {}
        }
    }

    /// A key on the chosen hops of the SSH or Telnet form, one stop of the form (R3,
    /// R6). It follows the form's other lists: the arrows, Home and End point at a hop
    /// and Tab leaves. Delete or Backspace takes the pointed hop out, and Alt+Up or
    /// Alt+Down moves it one place, the pointer going with it. When the last hop is
    /// taken out, the keyboard goes on to "Add jump host".
    fn jump_list_key(
        &mut self,
        target: JumpTarget,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.jump_chain_len(target);
        if count == 0 {
            return;
        }
        let at = self.jump_cursor.unwrap_or(0).min(count - 1);
        let modifiers = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if modifiers.alt
            && !modifiers.control
            && !modifiers.platform
            && !modifiers.shift
            && matches!(key, "up" | "down")
        {
            cx.stop_propagation();
            let up = key == "up";
            let to = if up {
                at.checked_sub(1)
            } else {
                Some(at + 1).filter(|to| *to < count)
            };
            if to.is_some() {
                self.move_jump(target, at, up, cx);
            }
            self.jump_cursor = Some(to.unwrap_or(at));
            cx.notify();
            return;
        }
        if matches!(key, "delete" | "backspace") && !modifiers.modified() {
            cx.stop_propagation();
            self.remove_jump(target, at, cx);
            self.jump_cursor = Some(at.min(count.saturating_sub(2)));
            self.settle_jump_focus(target, window, cx);
            return;
        }
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        match key {
            StopKey::Tab { back } => {
                self.jump_cursor = None;
                let handle = self.jump_list_focus.clone();
                self.leave_jump_stop(target, &handle, back, window, cx);
            }
            // A hop is not pressed: it is moved or taken out.
            StopKey::Choose => {}
            moving => {
                self.jump_cursor = Some(moving.moved(at, count));
                cx.notify();
            }
        }
    }

    /// Hands the keyboard on to "Add jump host" when the chosen hops held it and the
    /// last of them was just taken out, so it is not left on a list that is gone.
    fn settle_jump_focus(
        &mut self,
        target: JumpTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.jump_chain_len(target) == 0 && self.jump_list_focus.is_focused(window) {
            self.jump_cursor = None;
            window.focus(&self.jump_add_focus);
        }
        cx.notify();
    }

    /// The hops of `target`'s chain in the order they are travelled, numbered, with
    /// their reordering as small arrows - a first hop cannot go up, nor a last one
    /// down - and a button that takes the hop out.
    ///
    /// The hops are one keyboard stop of the form, ringed while it holds the keyboard:
    /// the hop the arrows point at is edged in the accent, and the keys are told
    /// under the list (see [`Self::jump_list_key`]). A press on a hop points at it.
    fn jump_rows(
        &self,
        target: JumpTarget,
        jumps: &[HostId],
        column: Div,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if jumps.is_empty() {
            return column;
        }
        let metrics = self.metrics();
        let strings = self.strings();
        let count = jumps.len();
        let keyed = self.jump_list_focus.is_focused(window);
        let pointed = keyed.then(|| self.jump_cursor.unwrap_or(0).min(count - 1));
        let list_selector = target.selector("list");
        let mut list = div()
            .id(SharedString::from(list_selector.clone()))
            .debug_selector(move || list_selector)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::NARROW))
            .p(metrics.scale(spacing::HALF))
            .rounded(px(radius::MEDIUM))
            // The ring's edge is there when it is off as well, so holding the
            // keyboard does not move the hops.
            .border_1()
            .border_color(gpui::transparent_black())
            .track_focus(&self.jump_list_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.jump_list_key(target, event, window, cx);
            }));
        for (index, id) in jumps.iter().copied().enumerate() {
            let name = self
                .book
                .host(id)
                .map(|host| host.name().to_owned())
                .unwrap_or_else(|| id.to_string());
            let selector = target.selector(&index.to_string());
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .pl(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::MEDIUM))
                    .border_1()
                    .border_color(theme::swatch(if pointed == Some(index) {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(palette::CHROME))
                    .debug_selector(move || selector)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.jump_cursor = Some(index);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(format!("{}", index + 1))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(name)),
                    )
                    .when(index > 0, |row| {
                        row.child(self.row_icon_button(
                            SharedString::from(target.selector(&format!("up.{index}"))),
                            Icon::ChevronUp,
                            strings.host_jump_up,
                            false,
                            cx,
                            move |view, cx| {
                                view.move_jump(target, index, true, cx);
                                view.jump_cursor = Some(index - 1);
                            },
                        ))
                    })
                    .when(index + 1 < count, |row| {
                        row.child(self.row_icon_button(
                            SharedString::from(target.selector(&format!("down.{index}"))),
                            Icon::ChevronDown,
                            strings.host_jump_down,
                            false,
                            cx,
                            move |view, cx| {
                                view.move_jump(target, index, false, cx);
                                view.jump_cursor = Some(index + 1);
                            },
                        ))
                    })
                    .child(
                        self.row_icon_button(
                            SharedString::from(target.selector(&format!("remove.{index}"))),
                            Icon::Close,
                            strings.host_jump_remove,
                            true,
                            cx,
                            move |view, cx| {
                                view.remove_jump(target, index, cx);
                                view.jump_cursor = Some(index.min(count.saturating_sub(2)));
                            },
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.settle_jump_focus(target, window, cx);
                            },
                        )),
                    ),
            );
        }
        let column = column.child(list);
        if !keyed {
            return column;
        }
        let alt = if cfg!(target_os = "macos") {
            "\u{2325}"
        } else {
            "Alt+"
        };
        column.child(
            div()
                .debug_selector(move || target.selector("list.keys"))
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(SharedString::from(
                    copy::ux_for(self.workspace.locale())
                        .host_jump_list_keys
                        .replace("{alt}", alt),
                )),
        )
    }

    /// Effective group defaults inherited by the host form's current group path, if any (R5).
    pub(super) fn inherited_group_defaults(
        &self,
        draft: &HostDraft,
    ) -> Option<shellune_core::EffectiveHost> {
        let path = draft.parsed_group_path()?;
        Some(shellune_core::resolve_group_defaults(
            &path,
            &self.groups,
            shellune_core::GlobalHostDefaults {
                connection: self.connection_defaults(),
                security_profile: self.ssh_security_profile(),
                auto_reconnect: self.auto_reconnect_config(),
            },
        ))
    }

    /// Formats a `FieldSource::Group` provenance string in the active window locale (R5).
    pub(super) fn inherited_group_label(
        &self,
        source: &shellune_core::FieldSource,
    ) -> Option<String> {
        let shellune_core::FieldSource::Group(path) = source else {
            return None;
        };
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        Some(copy::fill(
            minimal.inherited_from_group,
            &[("group", &path.to_canonical())],
        ))
    }

    /// The ordered jump list and the ProxyCommand. Neither is executed from here.
    fn jump_section(
        &self,
        fields: &HostFields,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let inherited = self.inherited_group_defaults(draft);
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .debug_selector(|| "hosts.jump".to_owned())
            .child(components::form_label(strings.host_jump_title, metrics));
        if draft.jumps().is_empty() {
            if let Some(eff) = inherited.as_ref()
                && let Some(source) = eff
                    .jumps_source
                    .as_ref()
                    .and_then(|src| self.inherited_group_label(src))
                && !eff.jumps.is_empty()
            {
                let hop_names = eff
                    .jumps
                    .iter()
                    .map(|id| {
                        self.book
                            .host(*id)
                            .map_or_else(|| id.to_string(), |h| h.name().to_owned())
                    })
                    .collect::<Vec<_>>()
                    .join(" → ");
                column = column.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "hosts.jump.inherited".to_owned())
                        .child(SharedString::from(format!("{hop_names} · {source}"))),
                );
            } else {
                column = column.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.host_jump_empty),
                );
            }
        }
        column = self.jump_rows(JumpTarget::Host, draft.jumps(), column, window, cx);
        column = column.child(self.jump_adder(JumpTarget::Host, window, cx));
        // The proxy and the ProxyCommand are two ways out of this machine: while one
        // is set the other is off, and says why (R5).
        let proxy_set = draft.proxy().is_set();
        let command_set = !draft.text(HostField::ProxyCommand).trim().is_empty();
        let proxy_strings = copy::proxy_for(self.workspace.locale());
        let mut proxy_block = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .mt(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "hosts.proxy".to_owned())
            .child(components::form_label(proxy_strings.section, metrics))
            .child(self.proxy_section(
                ProxyForm::Host,
                command_set && !proxy_set,
                [
                    self.dialog_field(fields, HostField::ProxyHost, None, 0.72),
                    self.dialog_field(fields, HostField::ProxyPort, None, 0.28),
                    self.dialog_field(fields, HostField::ProxyUser, None, 1.0),
                ],
                window,
                cx,
            ));
        if !proxy_set
            && !command_set
            && let Some(eff) = self.inherited_group_defaults(draft)
            && let Some(inherited_proxy) = eff.proxy.as_ref()
            && let Some(src) = eff
                .proxy_source
                .as_ref()
                .and_then(|source| self.inherited_group_label(source))
        {
            let summary = format!(
                "{} {} · {src}",
                inherited_proxy.kind().label(),
                inherited_proxy.endpoint()
            );
            proxy_block = proxy_block.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "hosts.proxy.inherited".to_owned())
                    .child(SharedString::from(summary)),
            );
        }
        column = column.child(proxy_block);
        if proxy_set && !command_set {
            column = column.child(
                components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
                    .mt(metrics.scale(spacing::TIGHT))
                    .opacity(0.6)
                    .debug_selector(|| "hosts.field.proxy.disabled".to_owned())
                    .child(components::form_label(strings.host_proxy_label, metrics))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px(metrics.scale(spacing::TIGHT + 2.0))
                            .py(metrics.scale(spacing::NARROW))
                            .rounded(px(radius::MEDIUM))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .bg(theme::swatch(palette::CHROME))
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(proxy_strings.command_off_for_proxy),
                    ),
            );
        } else {
            column = column
                .child(
                    self.dialog_field(fields, HostField::ProxyCommand, None, 1.0)
                        .mt(metrics.scale(spacing::TIGHT)),
                )
                .child(components::form_hint(strings.host_proxy_note, metrics));
        }
        if draft.proxy_command_conflicts() {
            column = column.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .debug_selector(|| "hosts.proxy.command_conflict".to_owned())
                    .child(SharedString::from(crate::app::hosts::proxy_conflict_text())),
            );
        }
        if draft.proxy_conflicts() {
            column = column.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .debug_selector(|| "hosts.proxy.conflict".to_owned())
                    .child(strings.host_proxy_conflict),
            );
        }
        column
    }

    /// "Add jump host" and, while it is open, the picker under it (R3).
    ///
    /// The picker scrolls with the form so its edge remains reachable in a short
    /// dialog. Its own list is capped at a few rows and scrolls, so a book of a hundred
    /// hosts makes it no taller than a book of six. A press anywhere outside the button
    /// and the picker closes it.
    ///
    /// The SSH form and the Telnet form share it, `target` saying whose chain a pick
    /// joins. On both the button is one of the form's keyboard stops, where Enter or
    /// Space opens the picker and Escape in the picker comes back to it (R3, R6).
    fn jump_adder(&self, target: JumpTarget, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let open = self.jump_picker.is_some();
        let add = target.selector("add");
        let keyed = self.jump_add_focus.is_focused(window);
        let button = components::icon_label_button(
            Icon::Plus,
            self.strings().host_jump_add,
            Variant::Ghost,
            metrics,
        )
        .h(metrics.compact_control_height())
        .pl(metrics.scale(spacing::TIGHT))
        .pr(metrics.scale(spacing::TIGHT + 2.0))
        .text_size(metrics.caption_size())
        .when(open, |button| {
            button.bg(theme::swatch(palette::SURFACE_SELECTED))
        })
        .when(keyed, |button| {
            button.border_color(theme::swatch(palette::ACCENT))
        })
        .id(SharedString::from(add.clone()))
        .debug_selector(move || add)
        .track_focus(&self.jump_add_focus)
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            this.jump_add_key(target, event, window, cx);
        }))
        .on_click(cx.listener(move |this, _event, window, cx| {
            this.toggle_jump_picker(target, window, cx);
        }));
        let mut adder = div()
            .flex()
            .flex_col()
            .items_start()
            .gap(metrics.scale(spacing::HAIRLINE))
            .w_full()
            .min_w_0()
            .child(button);
        if open {
            adder = adder
                .on_mouse_down_out(cx.listener(|this, _event, window, cx| {
                    this.close_jump_picker(window, cx);
                }))
                .children(self.jump_picker_card(cx));
        }
        adder
    }

    /// Maximum height of the scrollable managed-key and shared-credential pickers, before zoom.
    const PICKER_LIST_MAX_HEIGHT: f32 = 180.0;

    /// What the open jump picker says in place of candidates when it has none.
    ///
    /// A book with no SSH host the chain could take is told apart from a chain that
    /// already holds all of them, and both from a search that matches nothing.
    fn jump_picker_note(&self, cx: &App) -> Option<&'static str> {
        let picker = self.jump_picker.as_ref()?;
        if !self.jump_picker_candidates(cx).is_empty() {
            return None;
        }
        let ux = copy::ux();
        Some(if self.jump_book_is_empty(picker.target) {
            ux.host_jump_none_saved
        } else if !picker.search.read(cx).text().trim().is_empty() {
            ux.host_jump_no_match
        } else {
            ux.host_jump_none_left
        })
    }

    /// The open jump picker: its search field over the candidates it narrows.
    fn jump_picker_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let picker = self.jump_picker.as_ref()?;
        let metrics = self.metrics();
        let candidates = self.jump_picker_candidates(cx);
        let marked = picker.highlight.min(candidates.len().saturating_sub(1));
        // The candidates are menu entries: one compact control high, like every menu.
        let row_height = metrics.compact_control_height();
        let target = picker.target;
        let options = target.selector("options");
        let mut list = div()
            .id(SharedString::from(options.clone()))
            .debug_selector(move || options)
            .flex()
            .flex_col()
            .gap(px(components::HAIRLINE_WIDTH))
            // Exactly the rows and the hairline gaps between them: a book of six fills
            // the list to the cap and a longer one scrolls at that same height.
            .max_h(
                row_height * JUMP_PICKER_ROWS
                    + px(components::HAIRLINE_WIDTH) * (JUMP_PICKER_ROWS - 1.0),
            )
            .overflow_y_scroll()
            .track_scroll(&picker.scroll);
        for (index, id) in candidates.iter().copied().enumerate() {
            let Some(host) = self.book.host(id) else {
                continue;
            };
            let selected = index == marked;
            let hover = theme::swatch(palette::SURFACE_HOVER);
            let option = target.selector(&format!("option.{index}"));
            list = list.child(
                div()
                    .id(SharedString::from(option.clone()))
                    .debug_selector(move || option)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .h(row_height)
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(theme::swatch(palette::SURFACE_SELECTED))
                    })
                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                    .child(icons::icon(
                        Icon::Server,
                        metrics.small_icon_size(),
                        theme::swatch(if selected {
                            palette::ACCENT
                        } else {
                            palette::TEXT_MUTED
                        }),
                    ))
                    .child(
                        div()
                            .flex_none()
                            .max_w(metrics.scale(JUMP_NAME_MAX_WIDTH))
                            .truncate()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(host.name().to_owned())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(host.target())),
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.pick_jump(id, window, cx);
                    })),
            );
        }
        let none = self.jump_picker_note(cx).map(|note| {
            div()
                .debug_selector(move || target.selector("none"))
                .px(metrics.scale(spacing::TIGHT + 2.0))
                .py(metrics.scale(spacing::TIGHT))
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(note)
        });
        // Reveal the picker on opening. A short dialog still shows the search box.
        let reveal = picker.reveal.clone();
        let body = self.host_body_scroll.clone();
        let shell = cx.entity_id();
        // The card's edge and a little room stay in view as well.
        let margin = metrics.scale(spacing::HAIRLINE);
        let reveal = canvas(
            move |bounds, _window, cx| {
                if !reveal.replace(false) {
                    return;
                }
                let view = body.bounds();
                let below = bounds.bottom() + margin - view.bottom();
                let shift = below.min(bounds.top() - margin - view.top());
                if shift > px(0.0) {
                    let mut offset = body.offset();
                    offset.y -= shift;
                    body.set_offset(offset);
                    // The new offset is drawn by the next frame.
                    cx.defer(move |cx| cx.notify(shell));
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .inset_0();
        Some(
            components::menu_card(
                match target {
                    JumpTarget::Host => "hosts.jump.picker",
                    JumpTarget::Telnet => "connection.telnet.jump.picker",
                },
                metrics,
            )
            .relative()
            .w_full()
            .min_w_0()
            .child(reveal)
            .gap(metrics.scale(spacing::HAIRLINE))
            // The keys the picker answers are taken before the field sees them:
            // the field would read Enter as a submit of its own.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.jump_picker_key(event, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || target.selector("search"))
                    .child(picker.search.clone()),
            )
            .children(none)
            .when(!candidates.is_empty(), |card| card.child(list)),
        )
    }

    /// Saves the host and, when it was saved, connects to it at once.
    fn save_and_connect(&mut self, cx: &mut Context<Self>) {
        let Some((id, ephemeral)) = self.save_host_for_connect(cx) else {
            return;
        };
        if let Some(host) = self.book.host(id).cloned() {
            self.open_remote_with_ephemeral(&host, ephemeral, cx);
        }
    }

    /// Saves the non-SSH connection and, when it was saved, connects to it at once.
    fn save_and_connect_connection(&mut self, cx: &mut Context<Self>) {
        let Some((id, ephemeral)) = self.save_connection_for_connect(cx) else {
            return;
        };
        let Some(protocol) = self.book.connection(id).map(|record| record.protocol()) else {
            return;
        };
        match protocol {
            ProtocolKind::Rdp | ProtocolKind::Vnc => {
                self.open_desktop_connection_with_ephemeral(id, ephemeral, cx);
            }
            ProtocolKind::Serial => {
                self.open_serial_connection(id, cx);
            }
            ProtocolKind::Ssh => {
                self.connect_saved_host(id, cx);
            }
            ProtocolKind::Telnet => self.open_telnet_connection(id, cx),
        }
    }

    /// One labelled field of the dialog.
    fn dialog_field(
        &self,
        fields: &HostFields,
        field: HostField,
        label: Option<&'static str>,
        grow: f32,
    ) -> Div {
        self.dialog_field_with(fields, field, label, grow, None)
    }

    /// A field of the host form with something that floats under its input - the
    /// group field's dropdown.
    fn dialog_field_with(
        &self,
        fields: &HostFields,
        field: HostField,
        label: Option<&'static str>,
        grow: f32,
        attached: Option<gpui::AnyElement>,
    ) -> Div {
        let metrics = self.metrics();
        let label = label.unwrap_or_else(|| field.label(self.strings()));
        // The port, a short field beside wide ones, keeps a short floor; Name/Group/Tags
        // share a three-column row without overflowing the 640px modal; the others keep
        // the form's floor, so a narrow dialog stacks them instead of squeezing.
        let floor = if matches!(field, HostField::Port) {
            components::FORM_SHORT_FIELD_MIN_WIDTH
        } else if matches!(
            field,
            HostField::User | HostField::Name | HostField::Group | HostField::Tags
        ) {
            TRIPLE_FIELD_MIN_WIDTH
        } else {
            components::FORM_FIELD_MIN_WIDTH
        };
        let mut cell = components::form_cell(grow, floor, metrics)
            .child(
                components::form_label(label, metrics)
                    .debug_selector(move || format!("{}.label", field.debug_selector())),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || field.debug_selector().to_owned())
                    .child(self.host_field_anchor(fields.get(field)))
                    .child(fields.get(field).clone())
                    .children(attached),
            );
        let problem = self
            .hosts
            .message()
            .filter(|message| message.failed())
            .and_then(|_| self.hosts.draft())
            .and_then(|draft| {
                let saved = draft.editing().and_then(|id| self.book.host(id));
                draft.first_problem_with_groups(saved, &self.groups)
            })
            .and_then(|(which, reason)| match which {
                Ok(problem_field) if problem_field == field => Some(reason),
                _ => None,
            });
        if let Some(reason) = problem {
            cell = cell.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(move || format!("{}.problem", field.debug_selector()))
                    .child(SharedString::from(reason)),
            );
        } else if let Some(draft) = self.hosts.draft()
            && draft.text(field).trim().is_empty()
            && let Some(eff) = self.inherited_group_defaults(draft)
        {
            let inherited_note = match field {
                HostField::User => eff
                    .user
                    .as_deref()
                    .zip(
                        eff.user_source
                            .as_ref()
                            .and_then(|src| self.inherited_group_label(src)),
                    )
                    .map(|(value, src)| format!("{value} · {src}")),
                HostField::IdentityFile => eff
                    .identity_file
                    .as_deref()
                    .zip(
                        eff.identity_file_source
                            .as_ref()
                            .and_then(|src| self.inherited_group_label(src)),
                    )
                    .map(|(value, src)| format!("{value} · {src}")),
                HostField::ProxyCommand => eff
                    .proxy_command
                    .as_deref()
                    .zip(
                        eff.proxy_command_source
                            .as_ref()
                            .and_then(|src| self.inherited_group_label(src)),
                    )
                    .map(|(value, src)| format!("{value} · {src}")),
                _ => None,
            };
            if let Some(note) = inherited_note {
                cell = cell.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(move || format!("{}.inherited", field.debug_selector()))
                        .child(SharedString::from(note)),
                );
            }
        }
        cell
    }

    /// The host's accent colour choice in the General page (R1).
    ///
    /// The choices are the same closed set tabs use, so a coloured host and a
    /// coloured tab read the same way in both themes; "None" and a random pick sit
    /// beside them.
    fn host_color_field(&self, draft: &HostDraft, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let chosen = draft.color();
        let mut choices =
            components::segmented_lines(metrics).debug_selector(|| "hosts.color".to_owned());
        choices = choices.child(
            components::segment(ux.host_color_none, chosen.is_none(), metrics)
                .id("hosts.color.none")
                .debug_selector(|| "hosts.color.none".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.choose_host_color(None, cx);
                })),
        );
        for accent in TabAccent::ALL {
            let chosen = chosen == Some(accent);
            let selector = format!("hosts.color.{}", host_color_selector(accent));
            let label = copy::tab_accent_label(accent, locale);
            choices = choices.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.choose_host_color(Some(accent), cx);
                    })),
            );
        }
        choices = choices.child(
            components::compact_button(ux.host_color_random, Variant::Ghost, metrics)
                .id("hosts.color.random")
                .debug_selector(|| "hosts.color.random".to_owned())
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.choose_random_host_color(cx);
                })),
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HALF))
            .debug_selector(|| "hosts.field.color".to_owned())
            .child(
                components::form_label(ux.host_color_label, metrics)
                    .debug_selector(|| "hosts.field.color.label".to_owned()),
            )
            .child(choices)
    }

    /// This form can store a credential. The connection prompt's one-time
    /// password hint is only accurate when the user turned remembering off.
    pub(super) fn host_auth_hint(&self, draft: &HostDraft, method: MethodChoice) -> &'static str {
        let strings = self.strings();
        match method {
            MethodChoice::Password if draft.credential_id().is_some() => {
                copy::security_for(self.workspace.locale()).host_credential_pick
            }
            MethodChoice::Password | MethodChoice::EncryptedKeyFile if draft.remember() => {
                strings.host_remember_note
            }
            _ => method.hint(strings),
        }
    }

    /// A passphrase is an option on the key-file method.
    fn sign_in_fields(
        &self,
        fields: &HostFields,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let auth = draft.auth();
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE));
        let keyboard = &self.host_editor_controls;
        let (secret_label, remember_label) = if auth.needs_passphrase() {
            (
                strings.host_secret_passphrase,
                strings.host_remember_passphrase,
            )
        } else if auth == AuthMethodKind::Auto {
            (ux.host_password_optional, strings.host_remember_password)
        } else {
            (strings.auth_password, strings.host_remember_password)
        };
        // What the method asks for stands beside the choice; a method that asks for
        // nothing leaves the place empty, so the choice keeps its width.
        let needs_key = auth.needs_key_path();
        let beside = if needs_key {
            self.dialog_field(fields, HostField::IdentityFile, None, 1.0)
        } else if draft.needs_secret() {
            self.dialog_field(fields, HostField::Secret, Some(secret_label), 1.0)
        } else {
            components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
        };
        let inherited = self.inherited_group_defaults(draft);
        let inherited_auth = inherited.as_ref().and_then(|eff| {
            let kind = eff.auth?;
            let src = eff
                .auth_source
                .as_ref()
                .and_then(|source| self.inherited_group_label(source))?;
            Some((kind, src))
        });
        let deploy_host_id = draft.editing();
        let deploy_key_id = draft
            .managed_key_id()
            .or_else(|| inherited.as_ref().and_then(|eff| eff.managed_key_id));
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        if self.host_draft_inherits_group_auth(draft)
            && let Some((kind, source)) = inherited_auth
        {
            let method_name = MethodChoice::from_kind(kind).label(strings);
            let mut detail_parts = vec![method_name.to_owned()];
            if let Some(eff) = inherited.as_ref() {
                if let Some(key_id) = eff.managed_key_id
                    && let Some(name) = self
                        .security
                        .content()
                        .and_then(|v| v.key(key_id))
                        .map(|k| k.meta().name().to_owned())
                {
                    detail_parts.push(name);
                } else if let Some(cred_id) = eff.credential_id
                    && let Some(name) = self
                        .security
                        .content()
                        .and_then(|v| v.credential(cred_id))
                        .map(|c| c.meta().name().to_owned())
                {
                    detail_parts.push(name);
                } else if let Some(identity) = eff.identity_file.as_deref() {
                    detail_parts.push(identity.to_owned());
                }
            }
            detail_parts.push(source);
            let summary = detail_parts.join(" · ");
            return column.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .px(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::TIGHT))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::OVERLAY))
                    .debug_selector(|| "hosts.auth.inherited".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(summary)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .when_some(deploy_host_id, |row, host_id| {
                                row.child(
                                    components::icon_label_button(
                                        Icon::Upload,
                                        minimal.deploy_key_action,
                                        Variant::Ghost,
                                        metrics,
                                    )
                                    .h(metrics.compact_control_height())
                                    .id("hosts.auth.deploy_key")
                                    .debug_selector(|| "hosts.auth.deploy_key".to_owned())
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            this.open_deploy_key_modal(
                                                deploy_key_id,
                                                vec![host_id],
                                                cx,
                                            );
                                        },
                                    )),
                                )
                            })
                            .child(
                                components::compact_button(
                                    strings.host_edit,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id("hosts.auth.inherit.toggle")
                                .debug_selector(|| "hosts.auth.inherit.toggle".to_owned())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.host_auth_touched = true;
                                        if let Some(draft) = this.hosts.draft_mut()
                                            && draft.set_inherit_auth(false)
                                        {
                                            this.mark_host_draft_dirty();
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    ),
            );
        }
        column = column.child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::NARROW))
                .child(
                    components::form_row(metrics)
                        .child(
                            self.method_cell(MethodForm::Host, MethodChoice::from_kind(auth), cx)
                                .relative()
                                .child(self.host_control_anchor("methods", &keyboard.methods)),
                        )
                        .child(beside),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "hosts.auth.hint".to_owned())
                                .child(self.host_auth_hint(draft, MethodChoice::from_kind(auth))),
                        )
                        .when_some(deploy_host_id, |row, host_id| {
                            row.child(
                                components::icon_label_button(
                                    Icon::Upload,
                                    minimal.deploy_key_action,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .h(metrics.compact_control_height())
                                .id("hosts.auth.deploy_key")
                                .debug_selector(|| "hosts.auth.deploy_key".to_owned())
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.open_deploy_key_modal(
                                            deploy_key_id,
                                            vec![host_id],
                                            cx,
                                        );
                                    },
                                )),
                            )
                        }),
                )
                .when_some(inherited_auth, |col, (_kind, source)| {
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(metrics.space(spacing::TIGHT))
                            .debug_selector(|| "hosts.auth.inherited".to_owned())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(source)),
                            )
                            .child(
                                components::compact_button(
                                    minimal.inherited_use_default,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id("hosts.auth.inherit.toggle")
                                .debug_selector(|| "hosts.auth.inherit.toggle".to_owned())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.host_auth_touched = true;
                                        if let Some(draft) = this.hosts.draft_mut()
                                            && draft.set_inherit_auth(true)
                                        {
                                            this.mark_host_draft_dirty();
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    )
                }),
        );

        // The vault's method names the key the host signs in with: a picker of
        // the keys the vault holds, each with the fingerprint a person checks
        // (R1, ADR-7). An empty vault says so, instead of a chooser with
        // nothing in it.
        if auth == AuthMethodKind::ManagedKey {
            let security = copy::security_for(self.workspace.locale());
            let chosen = draft.managed_key_id();
            let mut picker = div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "hosts.auth.managed.picker".to_owned())
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(security.host_key_pick),
                );
            if self.vault_locked() {
                let locked_note = if chosen.is_some() {
                    security.host_vault_locked_bound_key
                } else {
                    security.host_vault_locked_key
                };
                picker = picker.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "hosts.auth.vault.locked".to_owned())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(locked_note),
                        )
                        .child(
                            components::compact_button(
                                if self.security_verifying() {
                                    security.lock_state_verifying
                                } else {
                                    security.lock_unlock
                                },
                                components::Variant::Secondary,
                                metrics,
                            )
                            .id("hosts.auth.vault.unlock")
                            .debug_selector(|| "hosts.auth.vault.unlock".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.security_begin(Vec::new(), cx);
                                },
                            )),
                        ),
                );
            } else {
                if chosen.is_some_and(|id| self.security_vault_key_missing(id)) {
                    picker = picker.child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "hosts.auth.managed.missing".to_owned())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(security.vault_key_missing_tip),
                    );
                }
                let mut keys = self
                    .security
                    .content()
                    .map(|vault| {
                        vault
                            .keys()
                            .filter(|record| record.meta().is_live())
                            .map(|record| record.meta().clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                keys.sort_by(|a, b| a.name().cmp(b.name()));
                if keys.is_empty() {
                    picker = picker.child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .debug_selector(|| "hosts.auth.managed.none".to_owned())
                            .child(security.method_none),
                    );
                } else {
                    let ux = copy::ux();
                    let query = self.host_key_search.read(cx).text().trim().to_lowercase();
                    picker = picker.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .debug_selector(|| "hosts.auth.managed.search".to_owned())
                            .child(self.host_key_search.clone()),
                    );
                    let filtered: Vec<_> = keys
                        .iter()
                        .filter(|meta| {
                            query.is_empty()
                                || meta.name().to_lowercase().contains(&query)
                                || meta.fingerprint().to_lowercase().contains(&query)
                        })
                        .collect();
                    if filtered.is_empty() {
                        picker = picker.child(components::empty_state_with_cta(
                            Icon::Search,
                            ux.picker_no_match,
                            None,
                            "hosts.auth.managed.clear_filter",
                            ux.clear_filter,
                            Variant::Secondary,
                            cx.listener(|this, _event, _window, cx| {
                                this.host_key_search
                                    .update(cx, |f, cx| f.set_text(String::new(), cx));
                                cx.notify();
                            }),
                            metrics,
                        ));
                    } else {
                        let hover = theme::swatch(palette::SURFACE_HOVER);
                        let mut list = div()
                            .id("hosts.auth.managed.list")
                            .debug_selector(|| "hosts.auth.managed.list".to_owned())
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .w_full()
                            .p(metrics.scale(spacing::HAIRLINE))
                            .rounded(px(radius::MEDIUM))
                            .bg(theme::swatch(palette::CANVAS))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .max_h(metrics.scale(Self::PICKER_LIST_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .track_scroll(&self.host_key_scroll);
                        for (index, meta) in filtered.iter().enumerate() {
                            let id = meta.id();
                            let selected = chosen == Some(id);
                            let name = meta.name().to_owned();
                            let detail = format!("{} · {}", meta.algorithm(), meta.fingerprint());
                            let selector = format!("hosts.auth.managed.key.{index}");
                            list = list.child(
                                div()
                                    .id(SharedString::from(selector.clone()))
                                    .debug_selector({
                                        let selector = selector.clone();
                                        move || selector.clone()
                                    })
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(metrics.scale(spacing::TIGHT))
                                    .min_h(metrics.compact_control_height())
                                    .px(metrics.scale(spacing::TIGHT))
                                    .py(metrics.scale(spacing::HAIRLINE))
                                    .rounded(px(radius::SMALL))
                                    .cursor_pointer()
                                    .when(selected, |row| {
                                        row.bg(theme::swatch(palette::SURFACE_SELECTED))
                                    })
                                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                                    .child(icons::icon(
                                        Icon::Key,
                                        metrics.small_icon_size(),
                                        theme::swatch(if selected {
                                            palette::ACCENT
                                        } else {
                                            palette::TEXT_MUTED
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(metrics.label_size())
                                                    .text_color(theme::swatch(
                                                        palette::TEXT_PRIMARY,
                                                    ))
                                                    .child(SharedString::from(name)),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_family(
                                                        crate::app::terminal::monospace_family(),
                                                    )
                                                    .text_size(metrics.caption_size())
                                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                                    .child(SharedString::from(detail)),
                                            ),
                                    )
                                    .when(selected, |row| {
                                        row.child(icons::icon(
                                            Icon::Check,
                                            metrics.small_icon_size(),
                                            theme::swatch(palette::ACCENT),
                                        ))
                                    })
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.host_auth_touched = true;
                                        if let Some(draft) = this.hosts.draft_mut() {
                                            let cleared_inherit = draft.set_inherit_auth(false);
                                            if draft.set_managed_key(Some(id)) || cleared_inherit {
                                                this.host_draft_dirty = true;
                                                this.host_confirm_discard = false;
                                                this.clear_resolved_host_validation(cx);
                                            }
                                        }
                                        cx.notify();
                                    })),
                            );
                        }
                        picker = picker.child(div().relative().w_full().child(list).child(
                            crate::app::scrollbar::bar(
                                "hosts.auth.managed.scrollbar",
                                self.host_key_scroll.clone(),
                            ),
                        ));
                    }
                }
                let inline_actions = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::compact_button(
                            security.generate_key,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .id("hosts.auth.managed.generate")
                        .debug_selector(|| "hosts.auth.managed.generate".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_open_inline(
                                    super::security::SecurityAction::Generate,
                                    super::security::PendingVaultBind::SshManagedKey,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        components::compact_button(
                            security.import_key,
                            components::Variant::Ghost,
                            metrics,
                        )
                        .id("hosts.auth.managed.import")
                        .debug_selector(|| "hosts.auth.managed.import".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_open_inline(
                                    super::security::SecurityAction::Import,
                                    super::security::PendingVaultBind::SshManagedKey,
                                    cx,
                                );
                            },
                        )),
                    );
                picker = picker.child(inline_actions);
            }
            column = column.child(picker);
        }

        // A password sign-in may name a shared credential of the vault instead
        // of a password of its own: the record's password is the one every host
        // that names it uses, and it is edited in one place (R1).
        let mut new_password = None;
        if auth == AuthMethodKind::Password {
            let security = copy::security_for(self.workspace.locale());
            let chosen = draft.credential_id();
            let mut show_picker = self.vault_locked() || chosen.is_some();
            let mut picker = div()
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(|| "hosts.auth.credential.picker".to_owned());
            if self.vault_locked() {
                let locked_note = if chosen.is_some() {
                    security.host_vault_locked_bound_credential
                } else {
                    security.host_vault_locked_credential
                };
                picker = picker.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "hosts.auth.vault.locked".to_owned())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(locked_note),
                        )
                        .child(
                            components::compact_button(
                                if self.security_verifying() {
                                    security.lock_state_verifying
                                } else {
                                    security.lock_unlock
                                },
                                components::Variant::Secondary,
                                metrics,
                            )
                            .id("hosts.auth.vault.unlock")
                            .debug_selector(|| "hosts.auth.vault.unlock".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.security_begin(Vec::new(), cx);
                                },
                            )),
                        ),
                );
            } else {
                if chosen.is_some_and(|id| self.security_vault_credential_missing(id)) {
                    picker = picker.child(
                        components::banner(Tone::Warning, metrics)
                            .debug_selector(|| "hosts.auth.credential.missing".to_owned())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(security.vault_credential_missing_tip),
                    );
                }
                let mut shared = self
                    .security
                    .content()
                    .map(|vault| {
                        vault
                            .credentials()
                            .filter(|record| record.meta().is_live())
                            .map(|record| record.meta().clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                shared.sort_by(|a, b| a.name().cmp(b.name()));
                if !shared.is_empty() {
                    show_picker = true;
                    let ux = copy::ux();
                    let query = self.host_cred_search.read(cx).text().trim().to_lowercase();
                    picker = picker
                        .child(
                            div()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(security.host_credential_pick),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .debug_selector(|| "hosts.auth.credential.search".to_owned())
                                .child(self.host_cred_search.clone()),
                        );
                    let filtered: Vec<_> = shared
                        .iter()
                        .filter(|meta| {
                            query.is_empty()
                                || meta.name().to_lowercase().contains(&query)
                                || meta
                                    .user()
                                    .is_some_and(|u| u.to_lowercase().contains(&query))
                        })
                        .collect();
                    if filtered.is_empty() {
                        picker = picker.child(components::empty_state_with_cta(
                            Icon::Search,
                            ux.picker_no_match,
                            None,
                            "hosts.auth.credential.clear_filter",
                            ux.clear_filter,
                            Variant::Secondary,
                            cx.listener(|this, _event, _window, cx| {
                                this.host_cred_search
                                    .update(cx, |f, cx| f.set_text(String::new(), cx));
                                cx.notify();
                            }),
                            metrics,
                        ));
                    } else {
                        let hover = theme::swatch(palette::SURFACE_HOVER);
                        let mut list = div()
                            .id("hosts.auth.credential.list")
                            .debug_selector(|| "hosts.auth.credential.list".to_owned())
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .w_full()
                            .p(metrics.scale(spacing::HAIRLINE))
                            .rounded(px(radius::MEDIUM))
                            .bg(theme::swatch(palette::CANVAS))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .max_h(metrics.scale(Self::PICKER_LIST_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .track_scroll(&self.host_cred_scroll);
                        for (index, meta) in filtered.iter().enumerate() {
                            let id = meta.id();
                            let selected = chosen == Some(id);
                            let name = meta.name().to_owned();
                            let user = meta.user().map(str::to_owned);
                            let selector = format!("hosts.auth.credential.{index}");
                            list = list.child(
                                div()
                                    .id(SharedString::from(selector.clone()))
                                    .debug_selector({
                                        let selector = selector.clone();
                                        move || selector.clone()
                                    })
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(metrics.scale(spacing::TIGHT))
                                    .min_h(metrics.compact_control_height())
                                    .px(metrics.scale(spacing::TIGHT))
                                    .py(metrics.scale(spacing::HAIRLINE))
                                    .rounded(px(radius::SMALL))
                                    .cursor_pointer()
                                    .when(selected, |row| {
                                        row.bg(theme::swatch(palette::SURFACE_SELECTED))
                                    })
                                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                                    .child(icons::icon(
                                        Icon::Lock,
                                        metrics.small_icon_size(),
                                        theme::swatch(if selected {
                                            palette::ACCENT
                                        } else {
                                            palette::TEXT_MUTED
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(metrics.label_size())
                                                    .text_color(theme::swatch(
                                                        palette::TEXT_PRIMARY,
                                                    ))
                                                    .child(SharedString::from(name)),
                                            )
                                            .when_some(user, |col, user| {
                                                col.child(
                                                    div()
                                                        .truncate()
                                                        .text_size(metrics.caption_size())
                                                        .text_color(theme::swatch(
                                                            palette::TEXT_MUTED,
                                                        ))
                                                        .child(SharedString::from(user)),
                                                )
                                            }),
                                    )
                                    .when(selected, |row| {
                                        row.child(icons::icon(
                                            Icon::Check,
                                            metrics.small_icon_size(),
                                            theme::swatch(palette::ACCENT),
                                        ))
                                    })
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.host_auth_touched = true;
                                        if let Some(draft) = this.hosts.draft_mut() {
                                            let cleared_inherit = draft.set_inherit_auth(false);
                                            // Choosing a record again goes back to a typed
                                            // password, which is the other way this method
                                            // signs in.
                                            let next =
                                                (draft.credential_id() != Some(id)).then_some(id);
                                            if draft.set_credential(next) || cleared_inherit {
                                                this.host_draft_dirty = true;
                                                this.host_confirm_discard = false;
                                                this.clear_resolved_host_validation(cx);
                                            }
                                        }
                                        cx.notify();
                                    })),
                            );
                        }
                        picker = picker.child(div().relative().w_full().child(list).child(
                            crate::app::scrollbar::bar(
                                "hosts.auth.credential.scrollbar",
                                self.host_cred_scroll.clone(),
                            ),
                        ));
                    }
                }
                let create =
                    components::compact_button(security.new_password, Variant::Ghost, metrics)
                        .mr(-components::button_inset(
                            components::ButtonSize::Compact,
                            metrics,
                        ))
                        .id("hosts.auth.credential.new")
                        .debug_selector(|| "hosts.auth.credential.new".to_owned())
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.security_open_inline(
                                super::security::SecurityAction::NewCredential,
                                super::security::PendingVaultBind::SshSharedCredential,
                                cx,
                            );
                        }));
                if chosen.is_some() {
                    picker = picker.child(div().flex().child(create));
                } else {
                    new_password = Some(create);
                }
            }
            if chosen.is_some() {
                picker = picker.child(
                    components::compact_button(
                        security.host_credential_clear,
                        components::Variant::Ghost,
                        metrics,
                    )
                    .id("hosts.auth.credential.clear")
                    .debug_selector(|| "hosts.auth.credential.clear".to_owned())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if let Some(draft) = this.hosts.draft_mut()
                            && draft.set_credential(None)
                        {
                            this.mark_host_draft_dirty();
                            this.clear_resolved_host_validation(cx);
                        }
                        cx.notify();
                    })),
                );
            }
            if show_picker {
                column = column.child(picker);
            }
        }

        if needs_key {
            let has_passphrase = auth.needs_passphrase();
            let identity_path = draft.text(HostField::IdentityFile).trim();
            let missing_key = !identity_path.is_empty() && self.key_presence.missing(identity_path);
            column = column
                .when(missing_key, |col| {
                    let backup = copy::backup_for(self.workspace.locale());
                    let tip = copy::fill(backup.host_key_missing_tip, &[("path", identity_path)]);
                    col.child(
                        div()
                            .mt(metrics.scale(-(spacing::HAIRLINE)))
                            .text_size(metrics.caption_size())
                            .text_color(Tone::Warning.text())
                            .debug_selector(|| "hosts.identity.missing".to_owned())
                            .child(SharedString::from(tip)),
                    )
                })
                .child(
                    div()
                        .mt(metrics.scale(-(spacing::HAIRLINE)))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.host_identity_note),
                )
                // A path is this device's alone; the vault is how the key
                // reaches the others (R1). Offered while the vault is open.
                .when(
                    !identity_path.is_empty() && !missing_key && !self.vault_locked(),
                    |col| {
                        let security = copy::security_for(self.workspace.locale());
                        let path = identity_path.to_owned();
                        let passphrase =
                            has_passphrase.then(|| draft.text(HostField::Secret).to_owned());
                        col.child(
                            components::banner(Tone::Info, metrics)
                                .debug_selector(|| "hosts.identity.vault".to_owned())
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(security.host_key_to_vault_hint),
                                )
                                .child(
                                    components::compact_button(
                                        security.host_key_to_vault,
                                        Variant::Secondary,
                                        metrics,
                                    )
                                    .id("hosts.identity.vault.move")
                                    .debug_selector(|| "hosts.identity.vault.move".to_owned())
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            this.security_import_key_file_for_draft(
                                                &path,
                                                passphrase.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        )
                    },
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .child(
                            checkbox(
                                "hosts.key.passphrase",
                                ux.host_key_has_passphrase,
                                has_passphrase,
                                metrics,
                            )
                            .track_focus(&keyboard.passphrase)
                            .when(keyboard.passphrase.is_focused(window), |control| {
                                control.text_color(theme::swatch(palette::ACCENT))
                            })
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    window.focus(&this.host_editor_controls.passphrase);
                                    this.toggle_key_passphrase(cx)
                                },
                            )),
                        )
                        .when(!self.vault_locked(), |row| {
                            let security = copy::security_for(self.workspace.locale());
                            row.child(
                                components::compact_button(
                                    security.generate_key,
                                    Variant::Ghost,
                                    metrics,
                                )
                                .mr(-components::button_inset(
                                    components::ButtonSize::Compact,
                                    metrics,
                                ))
                                .id("hosts.key.generate")
                                .debug_selector(|| "hosts.key.generate".to_owned())
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        this.security_open_inline(
                                            super::security::SecurityAction::Generate,
                                            super::security::PendingVaultBind::SshManagedKey,
                                            cx,
                                        );
                                    },
                                )),
                            )
                        }),
                );
        }
        if draft.needs_secret() {
            column = column
                .when(needs_key, |column| {
                    column.child(self.dialog_field(
                        fields,
                        HostField::Secret,
                        Some(secret_label),
                        1.0,
                    ))
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .child(
                            checkbox("hosts.remember", remember_label, draft.remember(), metrics)
                                .relative()
                                .child(self.host_control_anchor("remember", &keyboard.remember))
                                .track_focus(&keyboard.remember)
                                .when(keyboard.remember.is_focused(window), |control| {
                                    control.text_color(theme::swatch(palette::ACCENT))
                                })
                                .tooltip(components::tooltip(strings.host_remember_note))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    window.focus(&this.host_editor_controls.remember);
                                    this.toggle_remember(cx);
                                })),
                        )
                        .children(new_password),
                );
        }
        column
    }

    // -----------------------------------------------------------------------
    // Interactive Tag Chips + Autocomplete (shared across all 5 protocols, R3)
    // -----------------------------------------------------------------------

    /// Current parsed tags on the open SSH or non-SSH draft.
    fn current_draft_tags(&self, for_ssh: bool) -> Vec<String> {
        let raw = if for_ssh {
            self.hosts
                .draft()
                .map(|draft| draft.text(HostField::Tags))
                .unwrap_or("")
        } else {
            self.hosts
                .protocol_draft()
                .map(|draft| draft.text(ConnectionFormField::Tags))
                .unwrap_or("")
        };
        parse_host_tags_input(raw)
    }

    /// Writes normalized tag list back to the active draft without touching the
    /// tag input field.
    fn set_draft_tags(&mut self, for_ssh: bool, tags: &[String], cx: &mut Context<Self>) {
        let joined = tags.join(", ");
        let changed = if for_ssh {
            self.hosts
                .draft_mut()
                .is_some_and(|draft| draft.set_text(HostField::Tags, joined))
        } else {
            self.hosts
                .protocol_draft_mut()
                .is_some_and(|draft| draft.set_text(ConnectionFormField::Tags, joined))
        };
        if changed {
            self.host_draft_dirty = true;
            self.host_confirm_discard = false;
            if for_ssh {
                self.set_host_field_invalid(Ok(HostField::Tags), false, cx);
                self.clear_stale_host_validation(Ok(HostField::Tags), false, cx);
            } else {
                self.set_protocol_field_invalid(ConnectionFormField::Tags, false, cx);
                self.clear_resolved_protocol_validation(cx);
            }
        }
    }

    /// Commits tags parsed from `typed` into the active draft without reading or
    /// updating the `TextField` entity (safe to call from inside `TextField::on_submit`).
    pub(super) fn commit_tag_chip_text(
        &mut self,
        for_ssh: bool,
        typed: &str,
        cx: &mut Context<Self>,
    ) {
        let incoming = parse_host_tags_input(typed);
        if incoming.is_empty() {
            return;
        }
        let mut tags = self.current_draft_tags(for_ssh);
        for candidate in incoming {
            if !tags
                .iter()
                .any(|existing| existing.to_lowercase() == candidate.to_lowercase())
            {
                tags.push(candidate);
            }
        }
        self.set_draft_tags(for_ssh, &tags, cx);
        cx.notify();
    }

    /// Commits any typed tags in the tag input field into the active draft as chips,
    /// de-duplicating case-insensitively and clearing the input box.
    pub(super) fn commit_tag_chip_input(&mut self, for_ssh: bool, cx: &mut Context<Self>) {
        let entity = if for_ssh {
            self.host_fields.as_ref().map(|fields| fields.tags.clone())
        } else {
            self.protocol_fields
                .as_ref()
                .map(|fields| fields.tags.clone())
        };
        let Some(entity) = entity else {
            return;
        };
        let typed = entity.read(cx).text().to_owned();
        if typed.is_empty() {
            return;
        }
        self.commit_tag_chip_text(for_ssh, &typed, cx);
        entity.update(cx, |field, cx| field.set_text(String::new(), cx));
        cx.notify();
    }

    /// Adds one autocomplete tag chip directly into the active draft and clears the input.
    fn add_tag_chip(&mut self, for_ssh: bool, tag: String, cx: &mut Context<Self>) {
        let mut tags = self.current_draft_tags(for_ssh);
        if !tags
            .iter()
            .any(|existing| existing.to_lowercase() == tag.to_lowercase())
        {
            tags.push(tag);
            self.set_draft_tags(for_ssh, &tags, cx);
        }
        let entity = if for_ssh {
            self.host_fields.as_ref().map(|fields| fields.tags.clone())
        } else {
            self.protocol_fields
                .as_ref()
                .map(|fields| fields.tags.clone())
        };
        if let Some(entity) = entity {
            entity.update(cx, |field, cx| field.set_text(String::new(), cx));
        }
        cx.notify();
    }

    /// Removes the tag chip at `index` from the active draft.
    fn remove_tag_chip(&mut self, for_ssh: bool, index: usize, cx: &mut Context<Self>) {
        let mut tags = self.current_draft_tags(for_ssh);
        if index < tags.len() {
            tags.remove(index);
            self.set_draft_tags(for_ssh, &tags, cx);
            cx.notify();
        }
    }

    /// Backspace on an empty, focused tag input pops the last tag chip.
    fn handle_tag_chip_backspace(
        &mut self,
        for_ssh: bool,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "backspace"
            || event.keystroke.modifiers.number_of_modifiers() != 0
        {
            return false;
        }
        let entity = if for_ssh {
            self.host_fields.as_ref().map(|fields| fields.tags.clone())
        } else {
            self.protocol_fields
                .as_ref()
                .map(|fields| fields.tags.clone())
        };
        let Some(entity) = entity else {
            return false;
        };
        let focused = entity.read(cx).focus_handle().is_focused(window);
        let empty = entity.read(cx).text().is_empty();
        if !focused || !empty {
            return false;
        }
        let tags = self.current_draft_tags(for_ssh);
        if let Some(last) = tags.len().checked_sub(1) {
            self.remove_tag_chip(for_ssh, last, cx);
            return true;
        }
        false
    }

    /// Shared interactive Tag Chips + Autocomplete field for SSH and all non-SSH protocols (R3).
    #[allow(clippy::too_many_arguments)]
    fn tag_chips_editor(
        &self,
        prefix: &'static str,
        for_ssh: bool,
        entity: Entity<TextField>,
        invalid: bool,
        problem: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let ops = copy::terminal_ops_ux::terminal_ops_ux_for(locale);
        let current_tags = self.current_draft_tags(for_ssh);
        let typed = entity.read(cx).text().trim().to_lowercase();
        let focused = entity.read(cx).focus_handle().is_focused(window);

        let suggestions: Vec<String> = all_host_tags(&self.book)
            .into_iter()
            .filter(|candidate| {
                !current_tags
                    .iter()
                    .any(|existing| existing.to_lowercase() == candidate.to_lowercase())
            })
            .filter(|candidate| typed.is_empty() || candidate.to_lowercase().contains(&typed))
            .take(TAG_SUGGESTION_LIMIT)
            .collect();

        let show_suggestions = !suggestions.is_empty() && (focused || !typed.is_empty());

        let mut chips_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .w_full();
        for (idx, tag) in current_tags.iter().enumerate() {
            let tag_label = SharedString::from(format!("#{tag}"));
            let remove_selector = format!("{prefix}.tags.chip.remove.{idx}");
            let chip_selector = format!("{prefix}.tags.chip.{idx}");
            chips_row = chips_row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .min_h(metrics.hit_target())
                    .pl(metrics.space(spacing::TIGHT))
                    .pr(metrics.space(spacing::HALF))
                    .rounded(metrics.radius_small())
                    .max_w_full()
                    .bg(theme::swatch(palette::SURFACE_HOVER))
                    .debug_selector(move || chip_selector.clone())
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .min_w_0()
                            .truncate()
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(tag_label),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .id(SharedString::from(remove_selector.clone()))
                            .debug_selector(move || remove_selector.clone())
                            .size(metrics.hit_target())
                            .tooltip(components::tooltip(wb.tag_chips_remove_tip))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                cx.stop_propagation();
                                this.remove_tag_chip(for_ssh, idx, cx);
                            })),
                    ),
            );
        }

        let input_selector = if for_ssh {
            HostField::Tags.debug_selector()
        } else {
            ConnectionFormField::Tags.debug_selector()
        };
        let mut container = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .w_full()
            .debug_selector(move || format!("{prefix}.tags.editor"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(ops.host_tags_label),
                    )
                    .when(focused || problem.is_some(), |row| {
                        row.child(components::form_hint(ops.host_tags_hint, metrics))
                    }),
            )
            .when(!current_tags.is_empty(), |col| col.child(chips_row))
            .child(
                div()
                    .w_full()
                    .debug_selector(move || input_selector.to_owned())
                    .relative()
                    .child(self.host_field_anchor(&entity))
                    .when(invalid, |wrap| {
                        wrap.rounded(metrics.radius_small())
                            .border_1()
                            .border_color(theme::swatch(palette::DANGER))
                    })
                    .child(entity),
            );

        if show_suggestions {
            let mut suggest_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .w_full()
                .pt(metrics.space(spacing::HALF))
                .debug_selector(move || format!("{prefix}.tags.suggestions"))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(wb.tag_chips_suggestions),
                );
            for (idx, suggestion) in suggestions.into_iter().enumerate() {
                let chip_text = SharedString::from(format!("+{suggestion}"));
                let sel = format!("{prefix}.tags.suggest.{idx}");
                let value = suggestion;
                suggest_row = suggest_row.child(
                    components::compact_button(chip_text, Variant::Ghost, metrics)
                        .id(SharedString::from(sel.clone()))
                        .debug_selector(move || sel.clone())
                        .min_h(metrics.hit_target())
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.add_tag_chip(for_ssh, value.clone(), cx);
                        })),
                );
            }
            container = container.child(suggest_row);
        }

        if let Some(reason) = problem {
            let problem_sel = format!("{input_selector}.problem");
            container = container.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(move || problem_sel.clone())
                    .child(SharedString::from(reason)),
            );
        }
        container
    }

    // -----------------------------------------------------------------------
    // Non-Destructive Cancellable Test Connection (all 5 protocols, R3, R10)
    // -----------------------------------------------------------------------

    /// Cancels any active Test Connection probe and clears its background task.
    pub(super) fn cancel_host_connection_test(&mut self) {
        if let Some(mut state) = self.host_test_state.take() {
            state.cancel.store(true, Ordering::Relaxed);
            state.task = None;
        }
    }

    /// Cancels the in-flight Test Connection and marks the diagnostic panel Cancelled.
    fn cancel_host_connection_test_with_status(&mut self, cx: &mut Context<Self>) {
        let wb = workbench_ux_for(self.workspace.locale());
        if let Some(state) = self.host_test_state.as_mut() {
            state.cancel.store(true, Ordering::Relaxed);
            state.task = None;
            state.outcome = HostTestOutcome::Cancelled;
            state.summary = wb.host_test_cancelled.to_owned();
            for stage in &mut state.stages {
                if stage.status == HostTestStageStatus::Running {
                    stage.status = HostTestStageStatus::Skipped;
                }
            }
            cx.notify();
        }
    }

    /// Starts a cancellable, non-destructive Test Connection against the unsaved draft.
    ///
    /// Never mutates `HostBook`, `recents`, or `TrustStore`; never opens a tab/PTY or
    /// executes startup commands, auto-forwards, or login scripts (R3, R10).
    pub(super) fn start_host_connection_test(&mut self, for_ssh: bool, cx: &mut Context<Self>) {
        self.cancel_host_connection_test();
        self.commit_tag_chip_input(for_ssh, cx);

        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);

        if for_ssh {
            if self.hosts.draft_mut().is_some_and(HostDraft::split_address) {
                self.refill_host_fields(
                    &[HostField::Address, HostField::User, HostField::Port],
                    cx,
                );
            }
            let Some(draft) = self.hosts.draft().cloned() else {
                return;
            };
            let saved = draft.editing().and_then(|id| self.book.host(id)).cloned();
            let edit = match draft.build_with_groups(saved.as_ref(), &self.groups) {
                Ok(edit) => edit,
                Err(reason) => {
                    self.show_host_refusal(&draft, saved.as_ref(), reason, cx);
                    return;
                }
            };
            self.hosts.clear_message();
            let host = edit.host().clone();
            let typed_secret = draft.typed_secret().map(SecretString::new);
            self.start_ssh_connection_test(host, typed_secret, cx);
            return;
        }

        if self
            .hosts
            .protocol_draft_mut()
            .is_some_and(crate::app::hosts::ProtocolDraft::split_address)
        {
            self.refill_protocol_fields(
                &[
                    ConnectionFormField::Address,
                    ConnectionFormField::User,
                    ConnectionFormField::Port,
                ],
                cx,
            );
        }
        let Some(draft) = self.hosts.protocol_draft().cloned() else {
            return;
        };
        let edit = match draft.build() {
            Ok(edit) => edit,
            Err(problem) => {
                self.show_protocol_refusal(&draft, &problem, cx);
                return;
            }
        };
        self.hosts.clear_message();
        let typed_secret = draft.typed_secret().map(SecretString::new);
        match edit.record().clone() {
            ConnectionRecord::Rdp(config) => {
                self.start_desktop_connection_test(
                    ProtocolKind::Rdp,
                    config.id(),
                    config.address().to_owned(),
                    config.port().get(),
                    config.user().map(str::to_owned),
                    config.domain().map(str::to_owned),
                    typed_secret,
                    config.credential_id(),
                    config.remembers_secret(),
                    config.certificate() == RdpCertificatePolicy::Reject,
                    VncSecurity::Automatic,
                    config.proxy().cloned(),
                    cx,
                );
            }
            ConnectionRecord::Vnc(config) => {
                self.start_desktop_connection_test(
                    ProtocolKind::Vnc,
                    config.id(),
                    config.address().to_owned(),
                    config.port().get(),
                    config.user().map(str::to_owned),
                    None,
                    typed_secret,
                    config.credential_id(),
                    config.remembers_secret(),
                    false,
                    config.security(),
                    config.proxy().cloned(),
                    cx,
                );
            }
            ConnectionRecord::Serial(config) => {
                self.start_serial_connection_test(config, cx);
            }
            ConnectionRecord::Telnet(config) => {
                self.start_telnet_connection_test(config, cx);
            }
            ConnectionRecord::Ssh(host) => {
                let _ = wb;
                self.start_ssh_connection_test(host, typed_secret, cx);
            }
        }
    }

    /// Runs a non-destructive SSH probe (`without_shell()`, read-only TrustStore check).
    fn start_ssh_connection_test(
        &mut self,
        target: HostConfig,
        typed_secret: Option<SecretString>,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let test_id = self.next_host_test_id;
        self.next_host_test_id = self.next_host_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = HostTestState::new(test_id, wb, Arc::clone(&cancel));

        // Assemble a non-mutating ChainDraft including the unsaved target host.
        let mut saved: Vec<HostConfig> = self
            .book
            .hosts()
            .iter()
            .filter(|h| h.id() != target.id())
            .cloned()
            .collect();
        saved.push(target.clone());
        let mut chain = ChainDraft::prepare_with_groups(&saved, &target, &self.groups)
            .with_connection_defaults(self.connection_defaults())
            .with_security_profile(self.ssh_security_profile());

        if let Some(fault) = chain.fault() {
            state.outcome = HostTestOutcome::Failed;
            state.stages[0].status = HostTestStageStatus::Failed;
            state.stages[0].detail = Some(fault.to_owned());
            state.summary = wb.host_test_failed.to_owned();
            self.host_test_state = Some(state);
            cx.notify();
            return;
        }

        let trust = self.effective_trust();
        for hop_id in chain.order().to_vec() {
            let Some(hop_host) = chain.host(hop_id).cloned() else {
                state.outcome = HostTestOutcome::Failed;
                state.stages[0].status = HostTestStageStatus::Failed;
                state.stages[0].detail = Some(wb.host_test_failed.to_owned());
                state.summary = wb.host_test_failed.to_owned();
                self.host_test_state = Some(state);
                cx.notify();
                return;
            };
            let secret = if hop_id == target.id() {
                if let Some(typed) = typed_secret.clone() {
                    Some(typed)
                } else if hop_host.remembers_secret() {
                    self.saved_secret(&hop_host, cx).ok().flatten()
                } else {
                    None
                }
            } else if hop_host.remembers_secret() {
                self.saved_secret(&hop_host, cx).ok().flatten()
            } else {
                None
            };
            let auth = match remote::stored_auth_with_groups(
                &hop_host,
                &self.groups,
                secret.as_ref(),
                self.security.content(),
            ) {
                Some(auth) => auth,
                None => match hop_host.auth() {
                    None => {
                        let preferred = hop_host
                            .identity_file()
                            .map(str::trim)
                            .filter(|p| !p.is_empty())
                            .map(|p| vec![p.to_owned()])
                            .unwrap_or_default();
                        remote::automatic_auth_with(preferred, Vec::new(), None)
                    }
                    Some(kind) => {
                        let reason =
                            self.missing_ssh_test_auth_diagnostic(&hop_host, kind, secret.as_ref());
                        let detail = if hop_id == target.id() {
                            reason
                        } else {
                            copy::fill(
                                wb.host_test_auth_jump_hop,
                                &[("name", hop_host.name()), ("reason", reason.as_str())],
                            )
                        };
                        state.outcome = HostTestOutcome::Failed;
                        state.stages[0].status = HostTestStageStatus::Skipped;
                        state.stages[1].status = HostTestStageStatus::Skipped;
                        state.stages[2].status = HostTestStageStatus::Failed;
                        state.stages[2].detail = Some(detail);
                        state.summary = wb.host_test_failed.to_owned();
                        self.host_test_state = Some(state);
                        cx.notify();
                        return;
                    }
                },
            };
            let known = remote::known_host_key(&trust, &hop_host);
            let known_keys = remote::known_host_keys(&trust, &hop_host);
            let profile = hop_host.effective_security_profile(self.ssh_security_profile());
            chain.push_auth(
                shellune_ssh::HopAuth::new(hop_id, auth, known)
                    .with_known_keys(known_keys)
                    .with_security_profile(profile),
            );
        }

        if let Some(cred_id) = chain.proxy_credential() {
            match self
                .security
                .content()
                .and_then(|v| v.credential(cred_id))
                .and_then(|r| r.secret())
                .cloned()
            {
                Some(secret) => chain.set_proxy_secret(secret),
                None => {
                    let msg = copy::proxy_for(locale).credential_unavailable.to_owned();
                    state.outcome = HostTestOutcome::Failed;
                    state.stages[0].status = HostTestStageStatus::Failed;
                    state.stages[0].detail = Some(msg);
                    state.stages[1].status = HostTestStageStatus::Skipped;
                    state.stages[2].status = HostTestStageStatus::Skipped;
                    state.summary = wb.host_test_failed.to_owned();
                    self.host_test_state = Some(state);
                    cx.notify();
                    return;
                }
            }
        }

        let Some(request) = chain.into_request(shellune_ssh::PtySize::new(80, 24)) else {
            state.outcome = HostTestOutcome::Failed;
            state.stages[0].status = HostTestStageStatus::Failed;
            state.stages[0].detail = Some(wb.host_test_failed.to_owned());
            state.summary = wb.host_test_failed.to_owned();
            self.host_test_state = Some(state);
            cx.notify();
            return;
        };

        // Strictly non-destructive: no shell/PTY, no startup command, no forwards, no platform probe.
        let request = request.without_shell();
        let mut session = shellune_ssh::ChainSession::connect(request);
        let cancel_loop = Arc::clone(&cancel);
        let deadline = Instant::now() + HOST_TEST_TIMEOUT;

        let task = cx.spawn(async move |this, cx| {
            loop {
                if cancel_loop.load(Ordering::Relaxed) {
                    drop(session);
                    return;
                }
                if Instant::now() >= deadline {
                    drop(session);
                    let _ = this.update(cx, |view, cx| {
                        view.finish_host_test_timeout(test_id, cx);
                    });
                    return;
                }
                let mut done = false;
                while let Some(event) = session.try_event() {
                    match event {
                        shellune_ssh::ChainEvent::HopStarted(_) => {
                            let _ = this.update(cx, |view, cx| {
                                if let Some(s) = view.host_test_state.as_mut()
                                    && s.id == test_id
                                {
                                    s.stages[0].status = HostTestStageStatus::Running;
                                    cx.notify();
                                }
                            });
                        }
                        shellune_ssh::ChainEvent::HostKeyPrompt { hop, prompt } => {
                            // Strictly non-destructive: never trust an unverified key or mutate TrustStore.
                            let _ = session.answer_host_key(hop.host_id, false);
                            let fp = prompt.fingerprint().to_owned();
                            let _ = this.update(cx, |view, cx| {
                                if let Some(s) = view.host_test_state.as_mut()
                                    && s.id == test_id
                                {
                                    let wb = workbench_ux_for(view.workspace.locale());
                                    s.stages[0].status = HostTestStageStatus::Passed;
                                    s.stages[1].status = HostTestStageStatus::Warning;
                                    s.stages[1].detail = Some(copy::fill(
                                        wb.host_test_host_key_new,
                                        &[("fingerprint", fp.as_str())],
                                    ));
                                    s.stages[2].status = HostTestStageStatus::Skipped;
                                    s.outcome = HostTestOutcome::Failed;
                                    s.summary = wb.host_test_failed.to_owned();
                                    s.task = None;
                                    cx.notify();
                                }
                            });
                            done = true;
                            break;
                        }
                        shellune_ssh::ChainEvent::ProxyConfirmation { hop, command } => {
                            let _ = session.confirm_proxy(hop.host_id, false);
                            let _ = this.update(cx, |view, cx| {
                                if let Some(s) = view.host_test_state.as_mut()
                                    && s.id == test_id
                                {
                                    let wb = workbench_ux_for(view.workspace.locale());
                                    s.stages[0].status = HostTestStageStatus::Warning;
                                    s.stages[0].detail = Some(copy::fill(
                                        wb.host_test_proxy_command_skipped,
                                        &[("command", command.as_str())],
                                    ));
                                    s.stages[1].status = HostTestStageStatus::Skipped;
                                    s.stages[2].status = HostTestStageStatus::Skipped;
                                    s.outcome = HostTestOutcome::Failed;
                                    s.summary = wb.host_test_failed.to_owned();
                                    s.task = None;
                                    cx.notify();
                                }
                            });
                            done = true;
                            break;
                        }
                        shellune_ssh::ChainEvent::AuthChallenge { hop, .. } => {
                            let _ = session.answer_auth_challenge(hop.host_id, None);
                        }
                        shellune_ssh::ChainEvent::HopReady(_) => {
                            let _ = this.update(cx, |view, cx| {
                                if let Some(s) = view.host_test_state.as_mut()
                                    && s.id == test_id
                                {
                                    s.stages[0].status = HostTestStageStatus::Passed;
                                    s.stages[1].status = HostTestStageStatus::Passed;
                                    s.stages[2].status = HostTestStageStatus::Running;
                                    cx.notify();
                                }
                            });
                        }
                        shellune_ssh::ChainEvent::Connected { .. } => {
                            let _ = this.update(cx, |view, cx| {
                                if let Some(s) = view.host_test_state.as_mut()
                                    && s.id == test_id
                                {
                                    let wb = workbench_ux_for(view.workspace.locale());
                                    s.stages[0].status = HostTestStageStatus::Passed;
                                    s.stages[1].status = HostTestStageStatus::Passed;
                                    s.stages[2].status = HostTestStageStatus::Passed;
                                    s.outcome = HostTestOutcome::Passed;
                                    s.summary = wb.host_test_passed.to_owned();
                                    s.task = None;
                                    cx.notify();
                                }
                            });
                            done = true;
                            break;
                        }
                        shellune_ssh::ChainEvent::Failed(failure) => {
                            let _ = this.update(cx, |view, cx| {
                                view.finish_ssh_host_test_failure(test_id, &failure, cx);
                            });
                            done = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if done {
                    drop(session);
                    return;
                }
                cx.background_executor()
                    .timer(HOST_TEST_POLL_INTERVAL)
                    .await;
            }
        });
        state.task = Some(task);
        self.host_test_state = Some(state);
        cx.notify();
    }

    fn missing_ssh_test_auth_diagnostic(
        &self,
        host: &HostConfig,
        kind: shellune_core::AuthMethodKind,
        secret: Option<&SecretString>,
    ) -> String {
        let wb = workbench_ux_for(self.workspace.locale());
        let vault_unlocked = self.security.content().is_some();
        let reason = match kind {
            shellune_core::AuthMethodKind::Password => {
                if host.credential_id().is_some() {
                    if vault_unlocked {
                        wb.host_test_auth_vault_missing
                    } else {
                        wb.host_test_auth_vault_locked
                    }
                } else {
                    wb.host_test_auth_missing_password
                }
            }
            shellune_core::AuthMethodKind::KeyFile => wb.host_test_auth_missing_key_file,
            shellune_core::AuthMethodKind::EncryptedKeyFile => {
                let has_path = host
                    .identity_file()
                    .map(str::trim)
                    .is_some_and(|p| !p.is_empty());
                let has_secret = secret.is_some_and(|s| !s.expose().is_empty());
                if !has_path {
                    wb.host_test_auth_missing_key_file
                } else if !has_secret {
                    wb.host_test_auth_missing_passphrase
                } else {
                    wb.host_test_auth_missing_key_file
                }
            }
            shellune_core::AuthMethodKind::ManagedKey => {
                if host.managed_key_id().is_none() {
                    wb.host_test_auth_missing_managed_key
                } else if vault_unlocked {
                    wb.host_test_auth_vault_missing
                } else {
                    wb.host_test_auth_vault_locked
                }
            }
            shellune_core::AuthMethodKind::Auto | shellune_core::AuthMethodKind::Agent => {
                wb.host_test_failed
            }
        };
        reason.to_owned()
    }

    fn finish_ssh_host_test_failure(
        &mut self,
        test_id: u64,
        failure: &shellune_ssh::ChainFailure,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.host_test_state.as_mut() else {
            return;
        };
        if state.id != test_id {
            return;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        use shellune_ssh::ConnectError;
        match failure.connect_error() {
            Some(ConnectError::HostKeyChanged { presented, .. }) => {
                state.stages[0].status = HostTestStageStatus::Passed;
                state.stages[1].status = HostTestStageStatus::Failed;
                state.stages[1].detail = Some(copy::fill(
                    wb.host_test_host_key_changed,
                    &[("fingerprint", presented.fingerprint.as_str())],
                ));
                state.stages[2].status = HostTestStageStatus::Skipped;
            }
            Some(
                ConnectError::HostKeyRejected { presented }
                | ConnectError::HostKeyUndecided { presented },
            ) => {
                state.stages[0].status = HostTestStageStatus::Passed;
                state.stages[1].status = HostTestStageStatus::Warning;
                state.stages[1].detail = Some(copy::fill(
                    wb.host_test_host_key_new,
                    &[("fingerprint", presented.fingerprint.as_str())],
                ));
                state.stages[2].status = HostTestStageStatus::Skipped;
            }
            Some(
                ConnectError::HostKeyUnsupported { .. }
                | ConnectError::StrictPostQuantumRequired { .. },
            ) => {
                state.stages[0].status = HostTestStageStatus::Passed;
                state.stages[1].status = HostTestStageStatus::Failed;
                state.stages[1].detail = Some(failure.to_string());
                state.stages[2].status = HostTestStageStatus::Skipped;
            }
            Some(
                ConnectError::AuthRejected
                | ConnectError::PostQuantumKeyRejected { .. }
                | ConnectError::AuthChallengeCancelled
                | ConnectError::AuthChallengeTimedOut
                | ConnectError::KeyUnreadable { .. }
                | ConnectError::KeyEncrypted { .. }
                | ConnectError::KeyDecryptFailed { .. }
                | ConnectError::KeyInvalid { .. }
                | ConnectError::AgentUnavailable { .. }
                | ConnectError::AgentHasNoIdentity { .. }
                | ConnectError::AgentSignFailed { .. },
            ) => {
                state.stages[0].status = HostTestStageStatus::Passed;
                state.stages[1].status = HostTestStageStatus::Passed;
                state.stages[2].status = HostTestStageStatus::Failed;
                state.stages[2].detail = Some(failure.to_string());
            }
            _ => {
                state.stages[0].status = HostTestStageStatus::Failed;
                state.stages[0].detail = Some(failure.to_string());
                state.stages[1].status = HostTestStageStatus::Skipped;
                state.stages[2].status = HostTestStageStatus::Skipped;
            }
        }
        state.outcome = HostTestOutcome::Failed;
        state.summary = wb.host_test_failed.to_owned();
        state.task = None;
        cx.notify();
    }

    /// Runs a non-destructive RDP or VNC probe via `shellune_desktop::probe`.
    #[allow(clippy::too_many_arguments)]
    fn start_desktop_connection_test(
        &mut self,
        protocol: ProtocolKind,
        id: HostId,
        address: String,
        port: u16,
        user: Option<String>,
        domain: Option<String>,
        typed_secret: Option<SecretString>,
        credential_id: Option<shellune_core::CredentialId>,
        remembers_secret: bool,
        reject_untrusted: bool,
        vnc_security: VncSecurity,
        proxy: Option<shellune_core::ProxyConfig>,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let test_id = self.next_host_test_id;
        self.next_host_test_id = self.next_host_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = HostTestState::new(test_id, wb, Arc::clone(&cancel));

        // Resolve password read-only (typed draft > vault credential > saved secret).
        let password: Option<String> = if let Some(secret) = typed_secret {
            Some(secret.expose().to_owned())
        } else if let Some(cred_id) = credential_id {
            self.security
                .content()
                .and_then(|v| v.credential(cred_id))
                .and_then(|r| r.secret())
                .map(|s| s.expose().to_owned())
        } else if remembers_secret {
            self.remembered_secret(id, true, cx)
                .ok()
                .flatten()
                .map(|s| s.expose().to_owned())
        } else {
            None
        };

        // Read-only pin check from TrustStore.
        let saved_pin = self
            .trust
            .desktop_certificate(protocol.label(), &address, port)
            .ok()
            .flatten();
        let allowed_pin = if reject_untrusted {
            None
        } else {
            saved_pin.clone()
        };

        // Optional proxy bridge (dropped automatically when test finishes/cancels).
        let proxy_bridge = if let Some(proxy_cfg) = proxy {
            let proxy_secret = if let Some(cid) = proxy_cfg.credential_id() {
                match self
                    .security
                    .content()
                    .and_then(|v| v.credential(cid))
                    .and_then(|r| r.secret())
                    .cloned()
                {
                    Some(secret) => Some(secret),
                    None => {
                        let msg = copy::proxy_for(locale).credential_unavailable.to_owned();
                        state.outcome = HostTestOutcome::Failed;
                        state.stages[0].status = HostTestStageStatus::Failed;
                        state.stages[0].detail = Some(msg);
                        state.stages[1].status = HostTestStageStatus::Skipped;
                        state.stages[2].status = HostTestStageStatus::Skipped;
                        state.summary = wb.host_test_failed.to_owned();
                        self.host_test_state = Some(state);
                        cx.notify();
                        return;
                    }
                }
            } else {
                None
            };
            match crate::app::proxy_bridge::ProxyBridge::open(
                crate::app::proxy_bridge::BridgeRoute {
                    proxy: proxy_cfg,
                    secret: proxy_secret,
                    target_host: address.clone(),
                    target_port: port,
                    timeout: HOST_TEST_TIMEOUT,
                    dials: 1,
                },
            ) {
                Ok(bridge) => Some(bridge),
                Err(error) => {
                    state.outcome = HostTestOutcome::Failed;
                    state.stages[0].status = HostTestStageStatus::Failed;
                    state.stages[0].detail = Some(error.to_string());
                    state.stages[1].status = HostTestStageStatus::Skipped;
                    state.stages[2].status = HostTestStageStatus::Skipped;
                    state.summary = wb.host_test_failed.to_owned();
                    self.host_test_state = Some(state);
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };

        let desktop_proto = match protocol {
            ProtocolKind::Rdp => shellune_desktop::Protocol::Rdp,
            _ => shellune_desktop::Protocol::Vnc,
        };
        let had_pin = allowed_pin.is_some();
        let mut req = shellune_desktop::ProbeRequest::new(desktop_proto, address, port);
        req.dial_override = proxy_bridge
            .as_ref()
            .map(crate::app::proxy_bridge::ProxyBridge::address);
        req.user = user;
        req.password = password;
        req.domain = domain;
        req.certificate_pin = allowed_pin;
        req.vnc_security = match vnc_security {
            VncSecurity::Automatic => shellune_desktop::VncSecurity::DEFAULT,
            VncSecurity::EncryptedOnly => {
                shellune_desktop::VncSecurity::TLS.with(shellune_desktop::VncSecurity::VENCRYPT)
            }
        };
        req.timeout = HOST_TEST_TIMEOUT;

        let mut handle = shellune_desktop::probe(req);
        let cancel_loop = Arc::clone(&cancel);

        let task = cx.spawn(async move |this, cx| {
            let bridge = proxy_bridge;
            loop {
                if cancel_loop.load(Ordering::Relaxed) {
                    handle.cancel();
                    drop(bridge);
                    return;
                }
                if let Some(outcome) = handle.try_recv() {
                    let proxy_err = bridge
                        .as_ref()
                        .and_then(crate::app::proxy_bridge::ProxyBridge::failure)
                        .map(|err| err.to_string());
                    drop(bridge);
                    let _ = this.update(cx, |view, cx| {
                        view.finish_desktop_host_test(test_id, outcome, proxy_err, had_pin, cx);
                    });
                    return;
                }
                cx.background_executor()
                    .timer(HOST_TEST_POLL_INTERVAL)
                    .await;
            }
        });
        state.task = Some(task);
        self.host_test_state = Some(state);
        cx.notify();
    }

    fn finish_desktop_host_test(
        &mut self,
        test_id: u64,
        outcome: shellune_desktop::ProbeOutcome,
        proxy_err: Option<String>,
        had_pin: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.host_test_state.as_mut() else {
            return;
        };
        if state.id != test_id {
            return;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        if outcome.succeeded() {
            state.stages[0].status = HostTestStageStatus::Passed;
            state.stages[1].status = HostTestStageStatus::Passed;
            if !outcome.security_summary.is_empty() {
                state.stages[1].detail = Some(outcome.security_summary);
            }
            state.stages[2].status = HostTestStageStatus::Passed;
            state.outcome = HostTestOutcome::Passed;
            state.summary = wb.host_test_passed.to_owned();
        } else if outcome.failure == shellune_desktop::Failure::Cancelled {
            state.outcome = HostTestOutcome::Cancelled;
            state.summary = wb.host_test_cancelled.to_owned();
        } else {
            match outcome.reached {
                shellune_desktop::ProbeStage::Network => {
                    state.stages[0].status = HostTestStageStatus::Failed;
                    state.stages[0].detail = Some(proxy_err.unwrap_or(outcome.reason));
                    state.stages[1].status = HostTestStageStatus::Skipped;
                    state.stages[2].status = HostTestStageStatus::Skipped;
                }
                shellune_desktop::ProbeStage::Handshake => {
                    state.stages[0].status = HostTestStageStatus::Passed;
                    if outcome.failure == shellune_desktop::Failure::CertificateRejected {
                        let fp = outcome
                            .untrusted_certificate
                            .as_ref()
                            .map(|c| c.fingerprint.as_str())
                            .unwrap_or(wb.host_test_fingerprint_unknown);
                        state.stages[1].status = if had_pin {
                            HostTestStageStatus::Failed
                        } else {
                            HostTestStageStatus::Warning
                        };
                        state.stages[1].detail = Some(copy::fill(
                            if had_pin {
                                wb.host_test_cert_changed
                            } else {
                                wb.host_test_cert_untrusted
                            },
                            &[("fingerprint", fp)],
                        ));
                    } else {
                        state.stages[1].status = HostTestStageStatus::Failed;
                        state.stages[1].detail = Some(outcome.reason);
                    }
                    state.stages[2].status = HostTestStageStatus::Skipped;
                }
                shellune_desktop::ProbeStage::Authentication
                | shellune_desktop::ProbeStage::Complete => {
                    state.stages[0].status = HostTestStageStatus::Passed;
                    state.stages[1].status = HostTestStageStatus::Passed;
                    if !outcome.security_summary.is_empty() {
                        state.stages[1].detail = Some(outcome.security_summary);
                    }
                    state.stages[2].status = HostTestStageStatus::Failed;
                    state.stages[2].detail = Some(outcome.reason);
                }
            }
            state.outcome = HostTestOutcome::Failed;
            state.summary = wb.host_test_failed.to_owned();
        }
        state.task = None;
        cx.notify();
    }

    /// Runs a non-destructive Serial probe: lists ports and briefly opens/closes the device.
    fn start_serial_connection_test(
        &mut self,
        config: shellune_core::SerialConfig,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let test_id = self.next_host_test_id;
        self.next_host_test_id = self.next_host_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = HostTestState::new(test_id, wb, Arc::clone(&cancel));
        state.stages[2].status = HostTestStageStatus::Skipped;

        let cancel_loop = Arc::clone(&cancel);
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if cancel_loop.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                    let _ports = shellune_serial::list_ports();
                    let record = ConnectionRecord::Serial(config);
                    let Some(target) = crate::app::serial::SerialTarget::of_record(&record) else {
                        return Err(wb.host_test_invalid_serial_target.to_owned());
                    };
                    match crate::app::serial::SerialLink::open_for(&target, locale) {
                        Ok(link) => {
                            // Close immediately; never open a terminal or run login scripts.
                            drop(link);
                            Ok(true)
                        }
                        Err(err) => Err(err),
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(state) = view.host_test_state.as_mut() else {
                    return;
                };
                if state.id != test_id {
                    return;
                }
                let wb = workbench_ux_for(view.workspace.locale());
                match result {
                    Ok(false) => {
                        state.outcome = HostTestOutcome::Cancelled;
                        state.summary = wb.host_test_cancelled.to_owned();
                    }
                    Ok(true) => {
                        state.stages[0].status = HostTestStageStatus::Passed;
                        state.stages[1].status = HostTestStageStatus::Passed;
                        state.stages[2].status = HostTestStageStatus::Skipped;
                        state.outcome = HostTestOutcome::Passed;
                        state.summary = wb.host_test_passed.to_owned();
                    }
                    Err(err) => {
                        state.stages[0].status = HostTestStageStatus::Failed;
                        state.stages[0].detail = Some(err);
                        state.stages[1].status = HostTestStageStatus::Skipped;
                        state.stages[2].status = HostTestStageStatus::Skipped;
                        state.outcome = HostTestOutcome::Failed;
                        state.summary = wb.host_test_failed.to_owned();
                    }
                }
                state.task = None;
                cx.notify();
            });
        });
        state.task = Some(task);
        self.host_test_state = Some(state);
        cx.notify();
    }

    /// Runs a non-destructive Telnet probe (direct or through jump chain), closing
    /// immediately on connect without running any login script or triggers.
    fn start_telnet_connection_test(
        &mut self,
        config: shellune_core::TelnetConfig,
        cx: &mut Context<Self>,
    ) {
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let test_id = self.next_host_test_id;
        self.next_host_test_id = self.next_host_test_id.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = HostTestState::new(test_id, wb, Arc::clone(&cancel));
        state.stages[2].status = HostTestStageStatus::Skipped;

        let mut request = shellune_telnet::ConnectRequest::new(
            config.address().to_owned(),
            config.port().get(),
            shellune_telnet::PtySize::new(80, 24),
        );
        if let Some(proxy) = config.proxy() {
            let secret = if let Some(cid) = proxy.credential_id() {
                match self
                    .security
                    .content()
                    .and_then(|v| v.credential(cid))
                    .and_then(|r| r.secret())
                    .cloned()
                {
                    Some(secret) => Some(secret),
                    None => {
                        let msg = copy::proxy_for(locale).credential_unavailable.to_owned();
                        state.outcome = HostTestOutcome::Failed;
                        state.stages[0].status = HostTestStageStatus::Failed;
                        state.stages[0].detail = Some(msg);
                        state.stages[1].status = HostTestStageStatus::Skipped;
                        state.stages[2].status = HostTestStageStatus::Skipped;
                        state.summary = wb.host_test_failed.to_owned();
                        self.host_test_state = Some(state);
                        cx.notify();
                        return;
                    }
                }
            } else {
                None
            };
            request = request.with_proxy(proxy.clone(), secret);
        }

        let mut attempt = if config.jumps().is_empty() {
            crate::app::telnet::TelnetAttempt::direct(&config, request, locale)
        } else {
            let Some((hops, target_id)) =
                crate::app::telnet::jump_chain(&config, self.book.hosts())
            else {
                state.outcome = HostTestOutcome::Failed;
                state.stages[0].status = HostTestStageStatus::Failed;
                state.stages[0].detail = Some(copy::telnet_for(locale).jump_missing.to_owned());
                state.stages[1].status = HostTestStageStatus::Skipped;
                state.summary = wb.host_test_failed.to_owned();
                self.host_test_state = Some(state);
                cx.notify();
                return;
            };
            let Some(target_host) = hops.iter().find(|h| h.id() == target_id).cloned() else {
                state.outcome = HostTestOutcome::Failed;
                state.stages[0].status = HostTestStageStatus::Failed;
                state.stages[0].detail = Some(copy::telnet_for(locale).jump_missing.to_owned());
                state.stages[1].status = HostTestStageStatus::Skipped;
                state.summary = wb.host_test_failed.to_owned();
                self.host_test_state = Some(state);
                cx.notify();
                return;
            };
            let chain_draft = ChainDraft::prepare_with_groups(&hops, &target_host, &self.groups)
                .with_connection_defaults(self.connection_defaults())
                .with_security_profile(self.ssh_security_profile());
            match self.start_telnet_jump_chain_for_test(chain_draft, cx) {
                Ok(chain) => crate::app::telnet::TelnetAttempt::through_chain(
                    &config,
                    chain,
                    &hops,
                    shellune_telnet::PtySize::new(80, 24),
                    locale,
                ),
                Err(reason) => {
                    state.outcome = HostTestOutcome::Failed;
                    state.stages[0].status = HostTestStageStatus::Failed;
                    state.stages[0].detail = Some(reason);
                    state.stages[1].status = HostTestStageStatus::Skipped;
                    state.summary = wb.host_test_failed.to_owned();
                    self.host_test_state = Some(state);
                    cx.notify();
                    return;
                }
            }
        };

        let cancel_loop = Arc::clone(&cancel);
        let deadline = Instant::now() + HOST_TEST_TIMEOUT;
        let task = cx.spawn(async move |this, cx| {
            loop {
                if cancel_loop.load(Ordering::Relaxed) {
                    drop(attempt);
                    return;
                }
                if Instant::now() >= deadline {
                    drop(attempt);
                    let _ = this.update(cx, |view, cx| {
                        view.finish_host_test_timeout(test_id, cx);
                    });
                    return;
                }
                match attempt.poll() {
                    crate::app::telnet::AttemptOutcome::Pending => {}
                    crate::app::telnet::AttemptOutcome::Connected(link, _) => {
                        // Drop immediately; never open a tab or run login scripts.
                        drop(link);
                        let _ = this.update(cx, |view, cx| {
                            if let Some(s) = view.host_test_state.as_mut()
                                && s.id == test_id
                            {
                                let wb = workbench_ux_for(view.workspace.locale());
                                s.stages[0].status = HostTestStageStatus::Passed;
                                s.stages[1].status = HostTestStageStatus::Passed;
                                s.stages[2].status = HostTestStageStatus::Skipped;
                                s.outcome = HostTestOutcome::Passed;
                                s.summary = wb.host_test_passed.to_owned();
                                s.task = None;
                                cx.notify();
                            }
                        });
                        return;
                    }
                    crate::app::telnet::AttemptOutcome::Failed(reason) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(s) = view.host_test_state.as_mut()
                                && s.id == test_id
                            {
                                let wb = workbench_ux_for(view.workspace.locale());
                                s.stages[0].status = HostTestStageStatus::Failed;
                                s.stages[0].detail = Some(reason);
                                s.stages[1].status = HostTestStageStatus::Skipped;
                                s.stages[2].status = HostTestStageStatus::Skipped;
                                s.outcome = HostTestOutcome::Failed;
                                s.summary = wb.host_test_failed.to_owned();
                                s.task = None;
                                cx.notify();
                            }
                        });
                        return;
                    }
                }
                cx.background_executor()
                    .timer(HOST_TEST_POLL_INTERVAL)
                    .await;
            }
        });
        state.task = Some(task);
        self.host_test_state = Some(state);
        cx.notify();
    }

    fn start_telnet_jump_chain_for_test(
        &mut self,
        mut draft: ChainDraft,
        cx: &mut Context<Self>,
    ) -> Result<shellune_ssh::ChainSession, String> {
        let strings = copy::telnet_for(self.workspace.locale());
        if let Some(fault) = draft.fault() {
            return Err(fault.to_owned());
        }
        let trust = self.effective_trust();
        for id in draft.order().to_vec() {
            let Some(host) = draft.host(id).cloned() else {
                return Err(strings.jump_missing.to_owned());
            };
            let secret = self.saved_secret(&host, cx)?;
            let Some(auth) = remote::stored_auth_with_groups(
                &host,
                &self.groups,
                secret.as_ref(),
                self.security.content(),
            ) else {
                return Err(strings.jump_needs_sign_in.replace("{name}", host.name()));
            };
            let known = remote::known_host_key(&trust, &host);
            if matches!(known, shellune_ssh::KnownHostKey::Unknown) {
                return Err(strings.jump_untrusted.replace("{name}", host.name()));
            }
            let profile = host.effective_security_profile(self.ssh_security_profile());
            draft.push_auth(
                shellune_ssh::HopAuth::new(id, auth, known)
                    .with_known_keys(remote::known_host_keys(&trust, &host))
                    .with_security_profile(profile),
            );
        }
        if let Some(credential) = draft.proxy_credential() {
            let secret = self
                .security
                .content()
                .and_then(|vault| vault.credential(credential))
                .and_then(|record| record.secret())
                .cloned();
            match secret {
                Some(secret) => draft.set_proxy_secret(secret),
                None => {
                    return Err(copy::proxy_for(self.workspace.locale())
                        .credential_unavailable
                        .to_owned());
                }
            }
        }
        let Some(request) = draft.into_request(shellune_ssh::PtySize::new(80, 24)) else {
            return Err(strings.jump_missing.to_owned());
        };
        Ok(shellune_ssh::ChainSession::connect(request.without_shell()))
    }

    fn finish_host_test_timeout(&mut self, test_id: u64, cx: &mut Context<Self>) {
        let Some(state) = self.host_test_state.as_mut() else {
            return;
        };
        if state.id != test_id {
            return;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        for stage in &mut state.stages {
            if stage.status == HostTestStageStatus::Running {
                stage.status = HostTestStageStatus::Failed;
                stage.detail = Some(wb.host_test_timed_out.to_owned());
            } else if stage.status == HostTestStageStatus::Pending {
                stage.status = HostTestStageStatus::Skipped;
            }
        }
        state.outcome = HostTestOutcome::Failed;
        state.summary = wb.host_test_failed.to_owned();
        state.task = None;
        cx.notify();
    }

    /// Renders the staged Test Connection diagnostics card above the modal footer (R3).
    fn host_test_result_card(&self, prefix: &'static str, cx: &mut Context<Self>) -> Option<Div> {
        let state = self.host_test_state.as_ref()?;
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let tone = match state.outcome {
            HostTestOutcome::Running => Tone::Accent,
            HostTestOutcome::Passed => Tone::Positive,
            HostTestOutcome::Failed => Tone::Danger,
            HostTestOutcome::Cancelled => Tone::Neutral,
        };
        let mut card = components::banner(tone, metrics)
            .w_full()
            .flex_col()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(move || format!("{prefix}.editor.test.result"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(state.summary.clone())),
                    )
                    .when(state.outcome == HostTestOutcome::Running, |row| {
                        row.child(
                            components::compact_button(
                                wb.host_test_cancel,
                                Variant::Ghost,
                                metrics,
                            )
                            .id(SharedString::from(format!("{prefix}.editor.test.cancel")))
                            .debug_selector(move || format!("{prefix}.editor.test.cancel"))
                            .min_h(metrics.hit_target())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.cancel_host_connection_test_with_status(cx);
                                },
                            )),
                        )
                    }),
            );

        for (idx, stage) in state.stages.iter().enumerate() {
            let (status_label, status_tone) = match stage.status {
                HostTestStageStatus::Pending => (wb.host_test_status_pending, Tone::Neutral),
                HostTestStageStatus::Running => (wb.host_test_status_running, Tone::Accent),
                HostTestStageStatus::Passed => (wb.host_test_status_ok, Tone::Positive),
                HostTestStageStatus::Warning => (wb.host_test_status_warn, Tone::Warning),
                HostTestStageStatus::Failed => (wb.host_test_status_failed, Tone::Danger),
                HostTestStageStatus::Skipped => (wb.host_test_status_skipped, Tone::Neutral),
            };
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HALF))
                    .debug_selector(move || format!("{prefix}.editor.test.stage.{idx}"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(metrics.space(spacing::HAIRLINE))
                                    .child(components::status_dot(status_tone, metrics))
                                    .child(
                                        div()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(stage.label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(status_tone.text())
                                    .child(status_label),
                            ),
                    )
                    .when_some(stage.detail.clone(), |col, detail| {
                        col.child(
                            div()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .child(SharedString::from(detail)),
                        )
                    }),
            );
        }

        card = card.child(
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(wb.host_test_non_destructive_note),
        );
        Some(card)
    }

    /// Footer Test Connection / Cancel Test button shared across SSH and non-SSH editors (R3).
    fn host_test_footer_button(
        &self,
        prefix: &'static str,
        for_ssh: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = self.metrics();
        let wb = workbench_ux_for(self.workspace.locale());
        let running = self
            .host_test_state
            .as_ref()
            .is_some_and(|s| s.outcome == HostTestOutcome::Running);
        let selector = format!("{prefix}.editor.test");
        components::icon_label_button(
            if running { Icon::Close } else { Icon::Plug },
            if running {
                wb.host_test_cancel
            } else {
                wb.host_test_button
            },
            Variant::Ghost,
            metrics,
        )
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .h(metrics.control_height())
        .min_h(metrics.hit_target())
        .tooltip(components::tooltip(wb.host_test_non_destructive_note))
        .on_click(cx.listener(move |this, _, _, cx| this.host_editor_action(for_ssh, 0, cx)))
    }

    /// The choice of the protocol this host's transfers start with (R10).
    ///
    /// SFTP stays the default; SCP is the explicit alternative for a server without an
    /// SFTP subsystem. The switch changes this host's record only - a transfer started
    /// from it may still choose the other protocol for that one task.
    fn copy_protocol_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        strings: &'static crate::app::copy::Strings,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let chosen = draft.protocol();
        let row = self.host_switch(
            HostSwitch::Transfer,
            chosen,
            [
                (
                    TransferProtocol::Sftp,
                    "sftp",
                    strings.transfers_protocol_sftp,
                ),
                (TransferProtocol::Scp, "scp", strings.transfers_protocol_scp),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.protocol() != value
                {
                    draft.set_protocol(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(
            copy::ux_for(self.workspace.locale()).host_group_transfer,
            row,
        )
        .debug_selector(|| "hosts.group.transfer".to_owned())
        .child(
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(strings.transfers_protocol_note),
        )
    }

    /// The terminal encoding and key mapping of a host (R2).
    ///
    /// Every default is stored as no choice at all, so an untouched host keeps the
    /// byte behaviour it always had; only a deliberate non-default is written.
    /// The optional remote folder the SFTP file view starts in (R4).
    fn sftp_start_dir_section(
        &self,
        fields: &HostFields,
        strings: &'static crate::app::copy::Strings,
    ) -> Div {
        let metrics = self.metrics();
        let field = fields.get(HostField::SftpRemoteDir);
        self.host_section(strings.host_sftp_dir_label)
            .debug_selector(|| "hosts.group.sftp_dir".to_owned())
            .child(
                div()
                    .flex()
                    .w_full()
                    .debug_selector(|| HostField::SftpRemoteDir.debug_selector().to_owned())
                    .relative()
                    .child(self.host_field_anchor(field))
                    .child(field.clone()),
            )
            .child(components::form_hint(strings.host_sftp_dir_note, metrics))
    }

    fn terminal_input_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = copy::ux();
        let chars = draft.charset();
        let charset_row = self.host_switch(
            HostSwitch::Charset,
            chars,
            [
                (TerminalCharset::Utf8, "utf8", chars.label()),
                (
                    TerminalCharset::Gb18030,
                    "gb18030",
                    TerminalCharset::Gb18030.label(),
                ),
                (TerminalCharset::Gbk, "gbk", TerminalCharset::Gbk.label()),
                (TerminalCharset::Big5, "big5", TerminalCharset::Big5.label()),
                (
                    TerminalCharset::ShiftJis,
                    "shift_jis",
                    TerminalCharset::ShiftJis.label(),
                ),
                (
                    TerminalCharset::Latin1,
                    "latin1",
                    TerminalCharset::Latin1.label(),
                ),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.charset() != value
                {
                    draft.set_charset(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        let backspace = draft.backspace_mode();
        let backspace_row = self.host_switch(
            HostSwitch::Backspace,
            backspace,
            [
                (BackspaceMode::Del, "del", BackspaceMode::Del.label()),
                (BackspaceMode::Bs, "bs", BackspaceMode::Bs.label()),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.backspace_mode() != value
                {
                    draft.set_backspace_mode(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        let delete = draft.delete_mode();
        let delete_row = self.host_switch(
            HostSwitch::Delete,
            delete,
            [
                (
                    DeleteMode::Sequence,
                    "default",
                    DeleteMode::Sequence.label(),
                ),
                (DeleteMode::Del, "del", DeleteMode::Del.label()),
                (DeleteMode::Bs, "bs", DeleteMode::Bs.label()),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.delete_mode() != value
                {
                    draft.set_delete_mode(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        let enter = draft.enter_mode();
        let enter_row = self.host_switch(
            HostSwitch::Enter,
            enter,
            [
                (EnterMode::Cr, "cr", EnterMode::Cr.label()),
                (EnterMode::CrLf, "crlf", EnterMode::CrLf.label()),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.enter_mode() != value
                {
                    draft.set_enter_mode(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_section(ux.host_terminal_group)
            .debug_selector(|| "hosts.group.terminal".to_owned())
            .child(self.host_switch_section(ux.host_charset_label, charset_row))
            .child(self.host_switch_section(ux.host_backspace_label, backspace_row))
            .child(self.host_switch_section(ux.host_delete_label, delete_row))
            .child(self.host_switch_section(ux.host_enter_label, enter_row))
    }

    /// The host's default X11 forwarding mode (R11).
    ///
    /// Off stays the default: asking a server for a display channel is a decision with
    /// consequences for this desktop, so it is made here, saved with the host, and can
    /// still be changed for one connection in the connection form. The trusted mode is
    /// not treated as an ordinary preference: its risk sentence is drawn beside it, and
    /// the connection form asks again before every attempt that would use it.
    fn x11_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        strings: &'static crate::app::copy::Strings,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let chosen = draft.x11();
        let row = self.host_switch(
            HostSwitch::X11,
            chosen,
            [
                (X11Forwarding::Off, "off", strings.x11_off_label),
                (
                    X11Forwarding::Restricted,
                    "restricted",
                    strings.x11_restricted_label,
                ),
                (X11Forwarding::Trusted, "trusted", strings.x11_trusted_label),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.x11() != value
                {
                    draft.set_x11(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(strings.x11_label, row)
            .debug_selector(|| "hosts.group.x11".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.x11_note),
            )
            .when(chosen.needs_risk_confirmation(), |section| {
                section.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .debug_selector(|| "hosts.editor.x11.warning".to_owned())
                        .child(strings.x11_trusted_body),
                )
            })
    }

    /// Explicit per-host SSH agent forwarding toggle with an inline risk warning (R1).
    fn agent_forward_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        strings: &'static crate::app::copy::Strings,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let enabled = draft.forward_agent();
        let row = self.host_switch(
            HostSwitch::Agent,
            enabled,
            [
                (false, "off", strings.agent_forward_off_label),
                (true, "on", strings.agent_forward_on_label),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.forward_agent() != value
                {
                    draft.set_forward_agent(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(strings.agent_forward_label, row)
            .debug_selector(|| "hosts.group.agent_forward".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.agent_forward_note),
            )
            .when(enabled, |section| {
                section.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .debug_selector(|| "hosts.editor.agent_forward.warning".to_owned())
                        .child(strings.agent_forward_warning),
                )
            })
    }

    /// Per-host remote shell integration switch with what it does on the server (R1).
    fn shell_integration_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::terminal_linkage_ux::terminal_linkage_for(self.workspace.locale());
        let enabled = draft.shell_integration();
        let row = self.host_switch(
            HostSwitch::Integration,
            enabled,
            [
                (false, "off", strings.host_shell_integration_off),
                (true, "on", strings.host_shell_integration_on),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.shell_integration() != value
                {
                    draft.set_shell_integration(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(strings.host_shell_integration_label, row)
            .debug_selector(|| "hosts.group.shell_integration".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.host_shell_integration_note),
            )
    }

    /// Per-host MCP/AI agent authorization switch, off by default (R6).
    fn host_mcp_access_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        let enabled = draft.allow_mcp();
        let row = self.host_switch(
            HostSwitch::Mcp,
            enabled,
            [
                (false, "off", ux.host_mcp_access_off),
                (true, "on", ux.host_mcp_access_on),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.allow_mcp() != value
                {
                    draft.set_allow_mcp(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(ux.host_mcp_access_label, row)
            .debug_selector(|| "hosts.group.mcp_access".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.host_mcp_access_note),
            )
    }

    /// Per-host MCP/AI agent authorization switch on a non-SSH connection form (R6).
    fn protocol_mcp_access_section(
        &self,
        draft: &crate::app::hosts::ProtocolDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
        let enabled = draft.allow_mcp();
        let row = self.host_switch(
            HostSwitch::Mcp,
            enabled,
            [
                (false, "off", ux.host_mcp_access_off),
                (true, "on", ux.host_mcp_access_on),
            ],
            window,
            cx,
            |view, value, _| {
                if let Some(draft) = view.hosts.protocol_draft_mut()
                    && draft.allow_mcp() != value
                {
                    draft.set_allow_mcp(value);
                    view.mark_host_draft_dirty();
                }
            },
        );
        self.host_switch_section(ux.host_mcp_access_label, row)
            .debug_selector(|| "connection.group.mcp_access".to_owned())
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.host_mcp_access_note),
            )
    }

    /// Per-host optional automatic reconnect override (R10).
    fn ssh_auto_reconnect_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let zh = self.workspace.locale() == copy::Locale::Chinese;
        let global = self.auto_reconnect_config();
        let inherited = self.inherited_group_defaults(draft);
        let group_reconnect = inherited.as_ref().and_then(|eff| {
            self.inherited_group_label(&eff.auto_reconnect_source)
                .map(|src| (eff.auto_reconnect, src))
        });
        let current = draft.auto_reconnect();
        let current_mode = match current {
            None => 0usize,
            Some(cfg) if cfg.enabled => 1,
            Some(_) => 2,
        };
        let inherit_label = if let Some((cfg, ref src)) = group_reconnect {
            let state = if cfg.enabled {
                if zh { "开启" } else { "On" }
            } else if zh {
                "关闭"
            } else {
                "Off"
            };
            format!("{src} ({state})")
        } else if zh {
            if global.enabled {
                format!("跟随全局（开启，最多 {} 次）", global.max_attempts)
            } else {
                "跟随全局（关闭）".to_owned()
            }
        } else if global.enabled {
            format!("Global (On, {} tries)", global.max_attempts)
        } else {
            "Global (Off)".to_owned()
        };
        let choices = [
            (0usize, "inherit", inherit_label),
            (1, "enabled", if zh { "开启" } else { "Enabled" }.to_owned()),
            (
                2,
                "disabled",
                if zh { "关闭" } else { "Disabled" }.to_owned(),
            ),
        ];
        let row = self.host_switch(
            HostSwitch::Reconnect,
            current_mode,
            choices,
            window,
            cx,
            move |view, idx, _| {
                let next = (idx != 0).then_some(shellune_core::AutoReconnectConfig {
                    enabled: idx == 1,
                    ..global
                });
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.set_auto_reconnect(next)
                {
                    view.mark_host_draft_dirty();
                }
            },
        );
        let hint = if zh {
            "网络闪断时按指数退避自动重连；主机密钥变更、认证拒绝或 Vault 锁定时绝不重试。"
        } else {
            "Automatically reconnects with exponential backoff on network drops; never retries on host key change, auth rejection, or locked vault."
        };
        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(components::form_label(
                if zh {
                    "断线自动重连"
                } else {
                    "Auto-reconnect on drop"
                },
                metrics,
            ))
            .child(div().flex().child(row))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .whitespace_normal()
                    .child(hint),
            )
    }

    /// Per-host SSH transport security profile override (R2).
    fn ssh_security_profile_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let sec_strings = self.security_strings();
        let global = self.ssh_security_profile();
        let inherited = self.inherited_group_defaults(draft);
        let group_profile = inherited.as_ref().and_then(|eff| {
            self.inherited_group_label(&eff.security_profile_source)
                .map(|src| (eff.security_profile, src))
        });
        let profile_label = |profile: shellune_core::SshSecurityProfile| match profile {
            shellune_core::SshSecurityProfile::Modern => sec_strings.ssh_profile_modern,
            shellune_core::SshSecurityProfile::StrictPostQuantum => {
                sec_strings.ssh_profile_strict_pq
            }
            shellune_core::SshSecurityProfile::LegacyCompat => sec_strings.ssh_profile_legacy,
        };
        let inherit_label = match group_profile {
            Some((profile, ref src)) => format!("{src} ({})", profile_label(profile)),
            None => copy::fill(
                sec_strings.ssh_profile_global,
                &[("profile", profile_label(global))],
            ),
        };
        let current = draft.security_profile();
        let choices: [(
            Option<shellune_core::SshSecurityProfile>,
            &'static str,
            String,
        ); 4] = [
            (None, "inherit", inherit_label),
            (
                Some(shellune_core::SshSecurityProfile::Modern),
                "modern",
                sec_strings.ssh_profile_modern.to_owned(),
            ),
            (
                Some(shellune_core::SshSecurityProfile::StrictPostQuantum),
                "strict_pq",
                sec_strings.ssh_profile_strict_pq.to_owned(),
            ),
            (
                Some(shellune_core::SshSecurityProfile::LegacyCompat),
                "legacy",
                sec_strings.ssh_profile_legacy.to_owned(),
            ),
        ];
        let row = self.host_switch(
            HostSwitch::Profile,
            current,
            choices,
            window,
            cx,
            |view, candidate, _| {
                if let Some(draft) = view.hosts.draft_mut()
                    && draft.set_security_profile(candidate)
                {
                    view.mark_host_draft_dirty();
                }
            },
        );
        let effective = current
            .or_else(|| group_profile.map(|(profile, _)| profile))
            .unwrap_or(global);
        let note = match effective {
            shellune_core::SshSecurityProfile::Modern => sec_strings.ssh_profile_modern_hint,
            shellune_core::SshSecurityProfile::StrictPostQuantum => {
                sec_strings.ssh_profile_strict_pq_hint
            }
            shellune_core::SshSecurityProfile::LegacyCompat => sec_strings.ssh_profile_legacy_hint,
        };
        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .child(div().flex().child(row))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(note),
            )
    }

    /// The host's own keepalive choice: inherit the global default, switch the probe off,
    /// or state its own numbers (R20).
    ///
    /// The three states are not two: "inherit" follows a default that can change later,
    /// "off" keeps that default from applying to this host at all, and an override states
    /// what it does. The note under the switch says which of the three is in force, and
    /// how long a silent connection would take to be noticed.
    fn connection_section(
        &self,
        draft: &HostDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux();
        let connection = draft.connection();
        let choice = connection.choice();
        let defaults = self.connection_defaults();
        let inherited_eff = self.inherited_group_defaults(draft);
        let group_conn_source = inherited_eff
            .as_ref()
            .and_then(|eff| self.inherited_group_label(&eff.connection_source));
        let eff_policy = inherited_eff
            .as_ref()
            .map(|eff| eff.connection_policy)
            .unwrap_or_else(|| defaults.policy());
        let row = self.host_switch(
            HostSwitch::Keepalive,
            choice,
            ConnectionChoice::ALL.map(|mode| (mode, mode.id(), mode.label(ux))),
            window,
            cx,
            Self::set_host_connection_choice,
        );
        let eff_interval_secs = eff_policy.keepalive_interval().map_or(0, |d| d.as_secs());
        let eff_misses = eff_policy.keepalive_max();
        let eff_timeout_secs = eff_policy.connect_timeout().as_secs();
        let inherited = copy::fill(
            ux.connection_summary,
            &[
                ("interval", &eff_interval_secs.to_string()),
                ("misses", &eff_misses.to_string()),
                ("timeout", &eff_timeout_secs.to_string()),
            ],
        );
        let note = match choice {
            // With keepalive off everywhere there is no "probes every 0s" to promise;
            // the sentence names the timeout that still applies (R20).
            ConnectionChoice::Inherit if eff_interval_secs == 0 => {
                let base = copy::fill(
                    ux.host_connection_inherits_off,
                    &[("timeout", &eff_timeout_secs.to_string())],
                );
                match group_conn_source {
                    Some(src) => format!("{base} · {src}"),
                    None => base,
                }
            }
            ConnectionChoice::Inherit => {
                let base = copy::fill(ux.host_connection_inherits, &[("summary", &inherited)]);
                match group_conn_source {
                    Some(src) => format!("{base} · {src}"),
                    None => base,
                }
            }
            ConnectionChoice::Off => ux.host_connection_off_note.to_owned(),
            ConnectionChoice::Override => ux.host_connection_override_note.to_owned(),
        };
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .child(div().flex().child(row))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "hosts.connection.note".to_owned())
                    .child(SharedString::from(note)),
            );
        if choice == ConnectionChoice::Override {
            column = column.child(
                div()
                    .flex()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::SNUG))
                    .child(self.host_connection_field(
                        draft,
                        ConnectionField::KeepaliveInterval,
                        metrics,
                    ))
                    .child(self.host_connection_field(
                        draft,
                        ConnectionField::KeepaliveMisses,
                        metrics,
                    ))
                    .child(self.host_connection_field(
                        draft,
                        ConnectionField::ConnectTimeout,
                        metrics,
                    )),
            );
        }
        // The sentence a person needs is about time, not probe counts: how long the
        // connection may go without a reply before it is treated as lost. Inheriting shows
        // the window the defaults add up to, so the three states are comparable at a
        // glance (R20).
        let window = match choice {
            ConnectionChoice::Off => None,
            ConnectionChoice::Inherit => {
                if defaults.keepalive_interval_secs() == 0 {
                    None
                } else {
                    Some(crate::app::hosts::detection_window_secs(
                        defaults.keepalive_interval_secs(),
                        defaults.keepalive_max_misses(),
                    ))
                }
            }
            ConnectionChoice::Override => connection.detection_window_secs(),
        };
        let window = match window {
            Some(seconds) => copy::fill(ux.connection_window, &[("seconds", &seconds.to_string())]),
            None => ux.connection_window_off.to_owned(),
        };
        column.child(
            div()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .debug_selector(|| "hosts.connection.window".to_owned())
                .child(SharedString::from(window)),
        )
    }

    /// One override number of the host form, with the reason it was refused.
    fn host_connection_field(
        &self,
        draft: &HostDraft,
        field: ConnectionField,
        metrics: Metrics,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = copy::ux();
        let Some(fields) = self.host_connection_fields.as_ref() else {
            return div();
        };
        let mut column = div()
            .flex()
            .flex_col()
            .flex_grow()
            .flex_basis(gpui::relative(0.33))
            .min_w(metrics.scale(CONNECTION_FIELD_MIN_WIDTH))
            .gap(metrics.scale(spacing::NARROW))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(field.label(ux)),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || format!("hosts.connection.{}", field.id()))
                    .relative()
                    .child(self.host_field_anchor(fields.get(field)))
                    .child(fields.get(field).clone()),
            );
        if let Some((refused, problem)) = draft.connection().error()
            && refused == field
        {
            column = column.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .debug_selector(move || format!("hosts.connection.error.{}", field.id()))
                    .child(SharedString::from(connection_problem_text(problem, locale))),
            );
        }
        column
    }

    /// Opens the group dropdown again after it was put away.
    pub(super) fn reopen_group_picker(&mut self) {
        self.group_picker_closed = false;
        self.group_picker_reveal.set(true);
        self.group_picker_highlight = 0;
        self.group_picker_scroll.scroll_to_item(0);
    }

    /// Whether the group dropdown is on screen in either form.
    pub(super) fn group_picker_shown(&self, window: &Window, cx: &App) -> bool {
        !self.group_picker_closed
            && [true, false].into_iter().any(|for_ssh| {
                self.group_field_focused(for_ssh, window, cx)
                    && !self
                        .group_choices(&self.group_field_text(for_ssh))
                        .is_empty()
            })
    }

    /// Whether the open form's Group field holds the keyboard.
    fn group_field_focused(&self, for_ssh: bool, window: &Window, cx: &App) -> bool {
        if for_ssh {
            self.host_fields
                .as_ref()
                .is_some_and(|f| f.group.read(cx).focus_handle().is_focused(window))
        } else {
            self.protocol_fields
                .as_ref()
                .and_then(|f| f.get(ConnectionFormField::Group))
                .is_some_and(|f| f.read(cx).focus_handle().is_focused(window))
        }
    }

    /// The text of the open form's Group field.
    fn group_field_text(&self, for_ssh: bool) -> String {
        if for_ssh {
            self.hosts
                .draft()
                .map(|d| d.text(HostField::Group).to_owned())
                .unwrap_or_default()
        } else {
            self.hosts
                .protocol_draft()
                .map(|d| d.text(ConnectionFormField::Group).to_owned())
                .unwrap_or_default()
        }
    }

    /// What the group dropdown offers for what was typed (R12).
    fn group_choices(&self, current: &str) -> Vec<GroupChoice> {
        let typed = current.trim();
        let paths = crate::app::hosts::filtered_group_paths(&self.book, &self.groups, typed);
        let exact = paths
            .iter()
            .any(|path| path.to_canonical().eq_ignore_ascii_case(typed));
        let mut choices: Vec<GroupChoice> = paths.into_iter().map(GroupChoice::Saved).collect();
        // A path nobody saved yet is still a valid answer: the save creates it. The
        // row says so, instead of a list that only ever shows what already exists.
        if !typed.is_empty() && !exact && GroupPath::parse(typed).is_ok() {
            choices.push(GroupChoice::New(typed.to_owned()));
        }
        choices
    }

    /// The group dropdown under the form's Group field, while that field is focused
    /// (R12).
    ///
    /// It is a combo box, not a list beside the form: it opens under the field being
    /// typed in, floats over what follows instead of pushing it down, narrows and
    /// ranks the saved groups by every word typed, marks why each one matched, counts
    /// what each group holds, and offers the typed path as a new group when none has
    /// it. Up and Down move, Enter picks, Escape puts it away; a click picks too.
    fn group_dropdown(
        &self,
        prefix: &'static str,
        for_ssh: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.group_picker_closed || !self.group_field_focused(for_ssh, window, cx) {
            return None;
        }
        let current = self.group_field_text(for_ssh);
        let choices = self.group_choices(&current);
        if choices.is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let ux = copy::ux();
        let typed = current.trim().to_owned();
        let row_height = metrics.compact_control_height();
        let highlighted = self.group_picker_highlight.min(choices.len() - 1);
        let hover = theme::swatch(palette::SURFACE_HOVER);

        let mut list = div()
            .id(SharedString::from(format!(
                "{prefix}.group.suggestions.scroll"
            )))
            .flex()
            .flex_col()
            .gap(px(components::HAIRLINE_WIDTH))
            .w_full()
            .p(metrics.scale(spacing::HAIRLINE))
            .max_h(
                row_height * GROUP_PICKER_ROWS
                    + px(components::HAIRLINE_WIDTH) * (GROUP_PICKER_ROWS - 1.0)
                    + metrics.scale(spacing::HAIRLINE) * 2.0,
            )
            .overflow_y_scroll()
            .track_scroll(&self.group_picker_scroll);

        for (index, choice) in choices.into_iter().enumerate() {
            let active = index == highlighted;
            let id = format!("{prefix}.group.pick.{index}");
            let selector = id.clone();
            let (icon, label, count, chosen, value) = match &choice {
                GroupChoice::Saved(path) => {
                    let text = path.to_canonical();
                    let chosen = text == typed;
                    (
                        Icon::Folder,
                        text.clone(),
                        Some(crate::app::hosts::records_under(&self.book, path)),
                        chosen,
                        text,
                    )
                }
                GroupChoice::New(text) => (
                    Icon::Plus,
                    copy::fill(ux.hosts_group_picker_create, &[("name", text)]),
                    None,
                    false,
                    text.clone(),
                ),
            };
            let marks = match &choice {
                GroupChoice::Saved(_) if !typed.is_empty() => {
                    crate::app::palette::highlights(&label, &typed)
                }
                _ => Vec::new(),
            };
            let ink = if matches!(choice, GroupChoice::New(_)) {
                palette::ACCENT
            } else {
                palette::TEXT_PRIMARY
            };
            list = list.child(
                div()
                    .id(SharedString::from(id))
                    .debug_selector(move || selector.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .h(row_height)
                    .px(metrics.scale(spacing::TIGHT))
                    .rounded(px(radius::SMALL))
                    .cursor_pointer()
                    .when(active, |row| {
                        row.bg(theme::swatch(palette::SURFACE_SELECTED))
                    })
                    .when(!active, |row| row.hover(move |style| style.bg(hover)))
                    .child(icons::icon(
                        icon,
                        metrics.small_icon_size(),
                        theme::swatch(if chosen || matches!(choice, GroupChoice::New(_)) {
                            palette::ACCENT
                        } else {
                            palette::TEXT_MUTED
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(ink))
                            .child(components::highlighted_text(label, marks)),
                    )
                    .children(count.map(|count| {
                        div()
                            .flex_none()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(SharedString::from(count.to_string()))
                    }))
                    .when(chosen, |row| {
                        row.child(icons::icon(
                            Icon::Check,
                            metrics.small_icon_size(),
                            theme::swatch(palette::ACCENT),
                        ))
                    })
                    // The press is taken before the field loses the keyboard, so the
                    // pick lands and the caret stays where the person was typing.
                    .on_mouse_down(gpui::MouseButton::Left, |_event, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.pick_dialog_group(for_ssh, value.clone(), cx);
                    })),
            );
        }

        let reveal = self.group_picker_reveal.clone();
        let body = self.host_body_scroll.clone();
        let shell = cx.entity_id();
        let margin = metrics.scale(spacing::HAIRLINE);
        let reveal_canvas = canvas(
            move |bounds, window, cx| {
                if !reveal.replace(false) {
                    return;
                }
                let view = body.bounds();
                let limit = view.bottom().min(window.viewport_size().height);
                let below = bounds.bottom() + margin - limit;
                let shift = below.min((bounds.top() - margin - view.top()).max(px(0.0)));
                if shift > px(0.0) {
                    let mut offset = body.offset();
                    offset.y -= shift;
                    body.set_offset(offset);
                    cx.defer(move |cx| cx.notify(shell));
                }
            },
            |_bounds, (), _window, _cx| {},
        )
        .absolute()
        .inset_0();
        let panel = components::popover_surface()
            .relative()
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .overflow_hidden()
            .debug_selector(move || format!("{prefix}.group.suggestions"))
            .child(reveal_canvas)
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(list)
                    .child(crate::app::scrollbar::bar(
                        SharedString::from(format!("{prefix}.group.suggestions.bar")),
                        self.group_picker_scroll.clone(),
                    )),
            );
        Some(
            gpui::deferred(
                div()
                    .absolute()
                    .top_full()
                    .left_0()
                    .right_0()
                    .mt(metrics.scale(spacing::HALF))
                    .child(panel),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Puts a picked group into the field and closes the dropdown.
    fn pick_dialog_group(&mut self, for_ssh: bool, value: String, cx: &mut Context<Self>) {
        self.apply_dialog_group_text(for_ssh, value, cx);
        self.group_picker_closed = true;
        cx.notify();
    }

    /// Writes `next` into the open SSH or non-SSH dialog's Group field and draft.
    fn apply_dialog_group_text(&mut self, for_ssh: bool, next: String, cx: &mut Context<Self>) {
        self.group_picker_highlight = 0;
        self.group_picker_scroll.scroll_to_item(0);
        if for_ssh {
            let changed = self
                .hosts
                .draft_mut()
                .is_some_and(|draft| draft.set_text(HostField::Group, next.clone()));
            if let Some(fields) = self.host_fields.as_ref() {
                let group_field = fields.group.clone();
                group_field.update(cx, |f, cx| f.set_text(next, cx));
            }
            if changed {
                self.sync_host_group_auth_inheritance();
                self.mark_host_draft_dirty();
                self.set_host_field_invalid(Ok(HostField::Group), false, cx);
                self.clear_stale_host_validation(Ok(HostField::Group), false, cx);
            }
        } else {
            let changed = self
                .hosts
                .protocol_draft_mut()
                .is_some_and(|draft| draft.set_text(ConnectionFormField::Group, next.clone()));
            if let Some(fields) = self.protocol_fields.as_ref()
                && let Some(group_field) = fields.get(ConnectionFormField::Group).cloned()
            {
                group_field.update(cx, |f, cx| f.set_text(next, cx));
            }
            if changed {
                self.mark_host_draft_dirty();
                self.set_protocol_field_invalid(ConnectionFormField::Group, false, cx);
                self.clear_stale_protocol_validation(ConnectionFormField::Group, false, cx);
            }
        }
        cx.notify();
    }

    /// Handles Up/Down/Enter while the dialog's Group field is focused (R12).
    fn handle_group_picker_key(
        &mut self,
        for_ssh: bool,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers.number_of_modifiers() != 0
            || !self.group_field_focused(for_ssh, window, cx)
        {
            return false;
        }
        let current = self.group_field_text(for_ssh);
        let choices = self.group_choices(&current);
        if choices.is_empty() {
            return false;
        }
        let last = choices.len() - 1;
        let open = !self.group_picker_closed;
        match event.keystroke.key.as_str() {
            "down" if !open => {
                self.reopen_group_picker();
                cx.notify();
                true
            }
            "down" => {
                self.group_picker_highlight = (self.group_picker_highlight + 1).min(last);
                self.group_picker_scroll
                    .scroll_to_item(self.group_picker_highlight);
                cx.notify();
                true
            }
            "up" if open => {
                self.group_picker_highlight =
                    self.group_picker_highlight.saturating_sub(1).min(last);
                self.group_picker_scroll
                    .scroll_to_item(self.group_picker_highlight);
                cx.notify();
                true
            }
            // Enter on an open dropdown picks; on a closed one it is the form's own
            // Enter, which saves.
            "enter" if open => {
                let value = match &choices[self.group_picker_highlight.min(last)] {
                    GroupChoice::Saved(path) => path.to_canonical(),
                    GroupChoice::New(text) => text.clone(),
                };
                self.pick_dialog_group(for_ssh, value, cx);
                true
            }
            _ => false,
        }
    }

    /// The dialog over a dimmed window, while a host is being created or edited.
    ///
    /// # Keepalive
    ///
    /// The keepalive choice sits beside the X11 mode: both are facts about how this host
    /// is reached, and both apply to the next connection rather than to a live one. The
    /// numbers are the same three the settings page shows, resolved against the defaults
    /// in force, so an override never starts from a number nobody chose.
    ///
    /// # The copy protocol
    ///
    /// The protocol a host's transfers start with is part of the host, not of a single
    /// transfer: a server that offers no SFTP subsystem is asked for SCP once and keeps
    /// it. It is a preference with a consequence, so the note beside the switch says what
    /// choosing SCP changes - no directory listing and no resume.
    pub(super) fn host_dialog_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let fields = self.host_fields.as_ref()?;
        let draft = self.hosts.draft()?.clone();
        let metrics = self.metrics();
        let strings = self.strings();
        let editing = draft.editing().is_some();

        let ux = copy::ux();
        let wb = workbench_ux_for(self.workspace.locale());
        let group = |title: &'static str| self.host_section(title);

        // Count configured non-default options per tab to show subtle badge counts.
        let general_count = usize::from(!draft.text(HostField::Group).trim().is_empty())
            + self.current_draft_tags(true).len()
            + usize::from(!draft.text(HostField::Notes).trim().is_empty())
            + usize::from(draft.color().is_some());
        let auth_count = usize::from(draft.security_profile().is_some())
            + usize::from(draft.forward_agent())
            + usize::from(draft.x11() != X11Forwarding::Off)
            + usize::from(draft.allow_mcp());
        let network_count = draft.jumps().len()
            + usize::from(draft.proxy().is_set())
            + usize::from(!draft.text(HostField::ProxyCommand).trim().is_empty())
            + usize::from(draft.connection().choice() != ConnectionChoice::Inherit)
            + usize::from(draft.auto_reconnect().is_some())
            + usize::from(draft.protocol() != TransferProtocol::Sftp)
            + usize::from(draft.charset() != TerminalCharset::default())
            + usize::from(draft.backspace_mode() != BackspaceMode::default())
            + usize::from(draft.delete_mode() != DeleteMode::default())
            + usize::from(draft.enter_mode() != EnterMode::default());
        let automation_count =
            usize::from(!draft.text(HostField::StartupCommand).trim().is_empty())
                + usize::from(draft.shell_integration())
                + draft.login_script().len()
                + draft.triggers().len();

        let pages = HostEditorTab::ALL
            .into_iter()
            .map(|tab| {
                let count = match tab {
                    HostEditorTab::General => general_count,
                    HostEditorTab::AuthSecurity => auth_count,
                    HostEditorTab::NetworkJump => network_count,
                    HostEditorTab::Automation => automation_count,
                };
                (tab, tab.selector(), tab.label(wb), count)
            })
            .collect();

        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.roomy(spacing::BASE, spacing::WIDE))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.handle_tag_chip_backspace(true, event, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.handle_group_picker_key(true, event, window, cx) {
                    cx.stop_propagation();
                }
            }));

        let tags_invalid = self.invalid_host_fields.contains(&Ok(HostField::Tags));
        let tags_problem = (self.last_invalid_host_field == Some(Ok(HostField::Tags)))
            .then(|| {
                self.hosts
                    .message()
                    .filter(|m| m.failed())
                    .map(|m| m.text().to_owned())
            })
            .flatten();

        body = body
            .child(
                self.host_basic_fields()
                    .debug_selector(|| "hosts.group.basic".to_owned())
                    .child(
                        components::form_row(metrics)
                            .child(self.dialog_field(fields, HostField::Address, None, 1.0))
                            .child(self.account_cell(
                                self.dialog_field(fields, HostField::Port, None, 0.36),
                                self.dialog_field(fields, HostField::User, None, 0.64),
                            )),
                    ),
            )
            .child(
                self.sign_in_fields(fields, &draft, window, cx)
                    .debug_selector(|| "hosts.group.auth".to_owned()),
            )
            .child(self.dialog_field(fields, HostField::Name, Some(ux.host_name_optional), 1.0));

        let page = self.host_basic_fields().gap(metrics.space(spacing::BASE));
        let page = match self.host_editor_tab {
            HostEditorTab::General => page
                .child(self.dialog_field_with(
                    fields,
                    HostField::Group,
                    Some(ux.host_group_optional),
                    1.0,
                    self.group_dropdown("hosts", true, window, cx),
                ))
                .child(self.tag_chips_editor(
                    "hosts",
                    true,
                    fields.tags.clone(),
                    tags_invalid,
                    tags_problem,
                    window,
                    cx,
                ))
                .child(self.dialog_field(fields, HostField::Notes, None, 1.0))
                .child(self.host_color_field(&draft, cx)),
            HostEditorTab::AuthSecurity => page
                .child(
                    group(self.security_strings().ssh_profile_title)
                        .debug_selector(|| "hosts.group.security_profile".to_owned())
                        .child(self.ssh_security_profile_section(&draft, window, cx)),
                )
                .child(self.host_rule())
                .child(self.agent_forward_section(&draft, window, strings, cx))
                .child(self.host_rule())
                .child(self.x11_section(&draft, window, strings, cx))
                .child(self.host_rule())
                .child(self.host_mcp_access_section(&draft, window, cx)),
            HostEditorTab::NetworkJump => page
                .child(
                    group(ux.host_group_route)
                        .debug_selector(|| "hosts.group.route".to_owned())
                        .child(self.jump_section(fields, &draft, window, cx)),
                )
                .child(self.host_rule())
                .child(
                    group(ux.host_connection_title)
                        .debug_selector(|| "hosts.group.keepalive".to_owned())
                        .child(self.connection_section(&draft, window, cx))
                        .child(self.ssh_auto_reconnect_section(&draft, window, cx)),
                )
                .child(self.host_rule())
                .child(self.copy_protocol_section(&draft, window, strings, cx))
                .child(self.host_rule())
                .child(self.sftp_start_dir_section(fields, strings))
                .child(self.host_rule())
                .child(self.terminal_input_section(&draft, window, cx)),
            HostEditorTab::Automation => page
                .child(
                    group(strings.host_startup_label)
                        .debug_selector(|| "hosts.group.startup".to_owned())
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .debug_selector(|| {
                                    HostField::StartupCommand.debug_selector().to_owned()
                                })
                                .relative()
                                .child(self.host_field_anchor(&fields.startup))
                                .child(fields.startup.clone()),
                        )
                        .child(components::form_hint(strings.host_startup_note, metrics)),
                )
                .child(self.host_rule())
                .child(self.shell_integration_section(&draft, window, cx))
                .child(self.host_rule())
                .child(
                    self.login_script_section(super::automation::Scope::Host, cx)
                        .relative()
                        .child(self.host_reveal(&self.host_editor_controls.reveal_script)),
                )
                .child(self.host_rule())
                .child(
                    self.triggers_section(super::automation::Scope::Host, cx)
                        .relative()
                        .child(self.host_reveal(&self.host_editor_controls.reveal_triggers)),
                ),
        };
        let advanced = self.host_advanced(
            "hosts",
            pages,
            self.host_editor_tab,
            Self::choose_host_section,
            page,
            window,
            cx,
        );
        let body = body.child(advanced);

        Some(self.host_form_dialog(window, ProtocolKind::Ssh, editing, body, cx))
    }

    // -----------------------------------------------------------------------
    // The form of a connection that is not an SSH host (R2, R18)
    // -----------------------------------------------------------------------

    /// The SSH jump hosts of a Telnet connection, in the order they are visited, and
    /// the button that opens the picker of the saved SSH hosts that can be added (R6).
    ///
    /// The list and the picker are the SSH host form's: numbered hops that move up and
    /// down, and one button however many hosts are saved, so a long book does not
    /// fill the form.
    fn telnet_jump_section(
        &self,
        draft: &crate::app::hosts::ProtocolDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::telnet_for(self.workspace.locale());
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::NARROW))
            .mt(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "connection.telnet.jumps".to_owned())
            .child(components::form_label(strings.jumps_title, metrics));
        if draft.jumps().is_empty() {
            column = column.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "connection.telnet.jumps.empty".to_owned())
                    .child(strings.jumps_empty),
            );
        } else if draft.proxy().is_set() {
            column = column.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "connection.telnet.proxy_with_jumps".to_owned())
                    .child(strings.proxy_with_jumps),
            );
        }
        column = self.jump_rows(JumpTarget::Telnet, draft.jumps(), column, window, cx);
        column
            .child(self.jump_adder(JumpTarget::Telnet, window, cx))
            .child(components::form_hint(strings.jumps_note, metrics))
    }

    /// One typed field of the protocol form.
    fn protocol_field(&self, field: ConnectionFormField) -> Div {
        self.protocol_field_sized(field, 0.5, None)
    }

    /// One typed field of the protocol form, taking the share of the row it is given
    /// with unified short-field floor and optional label support (R12).
    fn protocol_field_sized(
        &self,
        field: ConnectionFormField,
        grow: f32,
        label: Option<&'static str>,
    ) -> Div {
        self.protocol_field_with(field, grow, label, None)
    }

    /// A field of a protocol form with something that floats under its input.
    fn protocol_field_with(
        &self,
        field: ConnectionFormField,
        grow: f32,
        label: Option<&'static str>,
        attached: Option<gpui::AnyElement>,
    ) -> Div {
        let metrics = self.metrics();
        let label = label.unwrap_or_else(|| field.label(self.strings()));
        let entity = self
            .protocol_fields
            .as_ref()
            .and_then(|fields| fields.get(field))
            .cloned();
        let floor = if matches!(
            field,
            ConnectionFormField::Port | ConnectionFormField::Baud | ConnectionFormField::DataBits
        ) {
            components::FORM_SHORT_FIELD_MIN_WIDTH
        } else if field == ConnectionFormField::User {
            TRIPLE_FIELD_MIN_WIDTH
        } else {
            components::FORM_FIELD_MIN_WIDTH
        };
        let mut cell = components::form_cell(grow, floor, metrics)
            .child(components::form_label(label, metrics));
        if let Some(entity) = entity {
            cell = cell.child(
                div()
                    .relative()
                    .flex()
                    .w_full()
                    .min_w_0()
                    .debug_selector(move || field.debug_selector().to_owned())
                    .child(self.host_field_anchor(&entity))
                    .child(entity)
                    .children(attached),
            );
        }
        // A refusal is shown under the field that produced it, and only once the form
        // has really been asked to save: a form still being filled is not an error.
        let problem = self
            .hosts
            .message()
            .filter(|message| message.failed())
            .and_then(|_| {
                self.hosts
                    .protocol_draft()
                    .and_then(|draft| draft.build().err())
            })
            .filter(|problem| problem.field() == field);
        if let Some(problem) = problem {
            cell = cell.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::DANGER))
                    .debug_selector(move || format!("{}.problem", field.debug_selector()))
                    .child(SharedString::from(problem.reason().to_owned())),
            );
        }
        cell
    }

    /// The form of a saved desktop or serial connection.
    pub(super) fn connection_dialog_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let draft = self.hosts.protocol_draft()?.clone();
        let metrics = self.metrics();
        let strings = self.strings();
        let editing = draft.editing().is_some();

        let wb = workbench_ux_for(self.workspace.locale());
        let protocol = draft.protocol();
        let available_tabs = ConnectionEditorTab::for_protocol(protocol);
        let active_tab = if available_tabs.contains(&self.connection_editor_tab) {
            self.connection_editor_tab
        } else {
            ConnectionEditorTab::General
        };
        let options_count = match protocol {
            ProtocolKind::Rdp => {
                usize::from(draft.certificate() != RdpCertificatePolicy::default())
                    + usize::from(!draft.clipboard())
                    + usize::from(draft.audio())
                    + usize::from(draft.allow_mcp())
                    + usize::from(
                        !draft
                            .text(ConnectionFormField::DriveFolder)
                            .trim()
                            .is_empty(),
                    )
            }
            ProtocolKind::Vnc => {
                usize::from(draft.security() != VncSecurity::default())
                    + usize::from(!draft.clipboard())
                    + usize::from(draft.audio())
                    + usize::from(draft.allow_mcp())
            }
            ProtocolKind::Serial => {
                usize::from(draft.parity() != SerialParity::default())
                    + usize::from(draft.stop_bits() != SerialStopBits::default())
                    + usize::from(draft.flow() != SerialFlow::default())
                    + usize::from(draft.local_echo())
                    + usize::from(draft.receive_lf_as_crlf())
                    + usize::from(draft.allow_mcp())
            }
            _ => usize::from(draft.allow_mcp()),
        };
        let general_count = usize::from(!draft.text(ConnectionFormField::Group).trim().is_empty())
            + self.current_draft_tags(false).len();
        let network_count = usize::from(draft.proxy().is_set())
            + draft.jumps().len()
            + usize::from(protocol == ProtocolKind::Telnet && draft.allow_mcp());
        let automation_count = draft.login_script().len() + draft.triggers().len();

        let pages = available_tabs
            .iter()
            .copied()
            .map(|tab| {
                let count = match tab {
                    ConnectionEditorTab::General => general_count,
                    ConnectionEditorTab::Options => options_count,
                    ConnectionEditorTab::Network => network_count,
                    ConnectionEditorTab::Automation => automation_count,
                };
                (tab, tab.selector(), tab.label(protocol, wb), count)
            })
            .collect();

        // Two fields side by side that stack when the dialog is too narrow (ADR-7).
        let line = |left: Div, right: Div| components::form_row(metrics).child(left).child(right);
        // The dialog's own body scrolls; this column only lays the form out.
        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.roomy(spacing::SNUG, spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.roomy(spacing::BASE, spacing::WIDE))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.handle_tag_chip_backspace(false, event, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.handle_group_picker_key(false, event, window, cx) {
                    cx.stop_propagation();
                }
            }));

        // Telnet says what it is before anything is typed into it: everything a
        // session sends crosses the network as plain text (R6).
        if draft.protocol() == ProtocolKind::Telnet {
            body = body.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "connection.telnet.warning".to_owned())
                    .child(
                        div()
                            .whitespace_normal()
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(copy::telnet_for(self.workspace.locale()).plaintext_warning),
                    ),
            );
        }

        // Where and who come first; what this protocol lets the user choose is under
        // Advanced (R9). Only the fields this protocol has: no identity file, no secret, no jump chain
        // and no forwarding appears for a connection that cannot use them.
        let ux = copy::ux();
        let mut basic = self
            .host_basic_fields()
            .debug_selector(|| "connection.group.basic".to_owned());
        let mut options = self
            .host_section(ux.host_group_options)
            .debug_selector(|| "connection.group.options".to_owned());
        let mut organize = self.host_basic_fields();
        let mut has_options = false;
        let mut proxy_group: Option<Div> = None;
        let has_domain = draft.fields().contains(&ConnectionFormField::Domain);
        for field in draft.fields() {
            let field = *field;
            match field {
                ConnectionFormField::Address
                    if draft.fields().contains(&ConnectionFormField::User) =>
                {
                    // Only some VNC servers ask for a user name.
                    let label = (!has_domain).then_some(ux.host_user_optional);
                    basic = basic.child(line(
                        self.protocol_field_sized(ConnectionFormField::Address, 1.0, None),
                        self.account_cell(
                            self.protocol_field_sized(ConnectionFormField::Port, 0.36, None),
                            self.protocol_field_sized(ConnectionFormField::User, 0.64, label),
                        ),
                    ));
                }
                ConnectionFormField::Address => {
                    basic = basic.child(line(
                        self.protocol_field_sized(ConnectionFormField::Address, 0.72, None),
                        self.protocol_field_sized(ConnectionFormField::Port, 0.28, None),
                    ));
                }
                ConnectionFormField::Port => {}
                // Beside the port, and beside the password.
                ConnectionFormField::User | ConnectionFormField::Domain => {}
                ConnectionFormField::Secret => {
                    // A desktop sign-in is a password. The user may type one, or name
                    // a shared credential of the vault the way the host form's
                    // password method does: the record keeps the reference, and every
                    // connection that names it shares the one password (R1). A chosen
                    // credential takes the typed field and its box away - the vault
                    // holds the password, so there is nothing to type and nothing to
                    // keep in the system store.
                    let security = copy::security_for(self.workspace.locale());
                    let chosen = draft.credential_id();
                    let mut picker = div()
                        .flex()
                        .flex_col()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .debug_selector(|| "connection.auth.credential.picker".to_owned());
                    let mut remember = None;
                    if draft.needs_secret() {
                        // The password a RDP or VNC server asks for, typed here
                        // because the record has nowhere to keep it and the attempt
                        // starts after the form closes. The box decides whether it is
                        // kept in the store.
                        let remembered = draft.remember();
                        remember = Some(
                            checkbox(
                                "connection.field.remember",
                                strings.host_remember_password,
                                remembered,
                                metrics,
                            )
                            .relative()
                            .child(self.host_control_anchor(
                                "remember",
                                &self.host_editor_controls.remember,
                            ))
                            .track_focus(&self.host_editor_controls.remember)
                            .when(
                                self.host_editor_controls.remember.is_focused(window),
                                |control| control.text_color(theme::swatch(palette::ACCENT)),
                            )
                            .tooltip(components::tooltip(strings.host_remember_note))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    window.focus(&this.host_editor_controls.remember);
                                    this.toggle_connection_remember(cx)
                                },
                            )),
                        );
                    }
                    let mut new_password = None;
                    let mut show_picker = chosen.is_some() || self.vault_locked();
                    if self.vault_locked() {
                        let locked_note = if chosen.is_some() {
                            security.host_vault_locked_bound_credential
                        } else {
                            security.host_vault_locked_credential
                        };
                        picker = picker.child(
                            components::banner(Tone::Warning, metrics)
                                .debug_selector(|| "connection.auth.vault.locked".to_owned())
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(locked_note),
                                )
                                .child(
                                    components::compact_button(
                                        if self.security_verifying() {
                                            security.lock_state_verifying
                                        } else {
                                            security.lock_unlock
                                        },
                                        components::Variant::Secondary,
                                        metrics,
                                    )
                                    .id("connection.auth.vault.unlock")
                                    .debug_selector(|| "connection.auth.vault.unlock".to_owned())
                                    .on_click(cx.listener(
                                        |this, _event, _window, cx| {
                                            this.security_begin(Vec::new(), cx);
                                        },
                                    )),
                                ),
                        );
                    } else {
                        if chosen.is_some_and(|id| self.security_vault_credential_missing(id)) {
                            picker = picker.child(
                                components::banner(Tone::Warning, metrics)
                                    .debug_selector(|| {
                                        "connection.auth.credential.missing".to_owned()
                                    })
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(security.vault_credential_missing_tip),
                            );
                        }
                        let mut shared = self
                            .security
                            .content()
                            .map(|vault| {
                                vault
                                    .credentials()
                                    .filter(|record| record.meta().is_live())
                                    .map(|record| record.meta().clone())
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        shared.sort_by(|a, b| a.name().cmp(b.name()));
                        show_picker |= !shared.is_empty();
                        if !shared.is_empty() {
                            let ux = copy::ux();
                            let query = self.host_cred_search.read(cx).text().trim().to_lowercase();
                            picker = picker
                                .child(
                                    div()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(security.host_credential_pick),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .debug_selector(|| {
                                            "connection.auth.credential.search".to_owned()
                                        })
                                        .child(self.host_cred_search.clone()),
                                );
                            let filtered: Vec<_> = shared
                                .iter()
                                .filter(|meta| {
                                    query.is_empty()
                                        || meta.name().to_lowercase().contains(&query)
                                        || meta
                                            .user()
                                            .is_some_and(|u| u.to_lowercase().contains(&query))
                                })
                                .collect();
                            if filtered.is_empty() {
                                picker = picker.child(components::empty_state_with_cta(
                                    Icon::Search,
                                    ux.picker_no_match,
                                    None,
                                    "connection.auth.credential.clear_filter",
                                    ux.clear_filter,
                                    Variant::Secondary,
                                    cx.listener(|this, _event, _window, cx| {
                                        this.host_cred_search
                                            .update(cx, |f, cx| f.set_text(String::new(), cx));
                                        cx.notify();
                                    }),
                                    metrics,
                                ));
                            } else {
                                let hover = theme::swatch(palette::SURFACE_HOVER);
                                let mut list = div()
                                    .id("connection.auth.credential.list")
                                    .debug_selector(|| "connection.auth.credential.list".to_owned())
                                    .flex()
                                    .flex_col()
                                    .gap(metrics.scale(spacing::HAIRLINE))
                                    .w_full()
                                    .p(metrics.scale(spacing::HAIRLINE))
                                    .rounded(px(radius::MEDIUM))
                                    .bg(theme::swatch(palette::CANVAS))
                                    .border_1()
                                    .border_color(theme::swatch(palette::BORDER))
                                    .max_h(metrics.scale(Self::PICKER_LIST_MAX_HEIGHT))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.host_cred_scroll);
                                for (index, meta) in filtered.iter().enumerate() {
                                    let id = meta.id();
                                    let selected = chosen == Some(id);
                                    let name = meta.name().to_owned();
                                    let user = meta.user().map(str::to_owned);
                                    let selector = format!("connection.auth.credential.{index}");
                                    list = list.child(
                                        div()
                                            .id(SharedString::from(selector.clone()))
                                            .debug_selector({
                                                let selector = selector.clone();
                                                move || selector.clone()
                                            })
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .gap(metrics.scale(spacing::TIGHT))
                                            .min_h(metrics.compact_control_height())
                                            .px(metrics.scale(spacing::TIGHT))
                                            .py(metrics.scale(spacing::HAIRLINE))
                                            .rounded(px(radius::SMALL))
                                            .cursor_pointer()
                                            .when(selected, |row| {
                                                row.bg(theme::swatch(palette::SURFACE_SELECTED))
                                            })
                                            .when(!selected, |row| {
                                                row.hover(move |style| style.bg(hover))
                                            })
                                            .child(icons::icon(
                                                Icon::Lock,
                                                metrics.small_icon_size(),
                                                theme::swatch(if selected {
                                                    palette::ACCENT
                                                } else {
                                                    palette::TEXT_MUTED
                                                }),
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(metrics.label_size())
                                                            .text_color(theme::swatch(
                                                                palette::TEXT_PRIMARY,
                                                            ))
                                                            .child(SharedString::from(name)),
                                                    )
                                                    .when_some(user, |col, user| {
                                                        col.child(
                                                            div()
                                                                .truncate()
                                                                .text_size(metrics.caption_size())
                                                                .text_color(theme::swatch(
                                                                    palette::TEXT_MUTED,
                                                                ))
                                                                .child(SharedString::from(user)),
                                                        )
                                                    }),
                                            )
                                            .when(selected, |row| {
                                                row.child(icons::icon(
                                                    Icon::Check,
                                                    metrics.small_icon_size(),
                                                    theme::swatch(palette::ACCENT),
                                                ))
                                            })
                                            .on_click(cx.listener(
                                                move |this, _event, _window, cx| {
                                                    if let Some(draft) =
                                                        this.hosts.protocol_draft_mut()
                                                    {
                                                        // Choosing a record again goes back to a
                                                        // typed password, which is the other way a
                                                        // desktop connection signs in.
                                                        let next = (draft.credential_id()
                                                            != Some(id))
                                                        .then_some(id);
                                                        if draft.set_credential(next) {
                                                            this.host_draft_dirty = true;
                                                            this.host_confirm_discard = false;
                                                            this.clear_resolved_protocol_validation(
                                                                cx,
                                                            );
                                                        }
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    );
                                }
                                picker = picker.child(div().relative().w_full().child(list).child(
                                    crate::app::scrollbar::bar(
                                        "connection.auth.credential.scrollbar",
                                        self.host_cred_scroll.clone(),
                                    ),
                                ));
                            }
                        }
                        let create = components::compact_button(
                            security.new_password,
                            Variant::Ghost,
                            metrics,
                        )
                        .mr(-components::button_inset(
                            components::ButtonSize::Compact,
                            metrics,
                        ))
                        .id("connection.auth.credential.new")
                        .debug_selector(|| "connection.auth.credential.new".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.security_open_inline(
                                    super::security::SecurityAction::NewCredential,
                                    super::security::PendingVaultBind::DesktopSharedCredential,
                                    cx,
                                );
                            },
                        ));
                        if remember.is_some() {
                            new_password = Some(create);
                        } else {
                            show_picker = true;
                            picker = picker.child(div().flex().child(create));
                        }
                    }
                    if chosen.is_some() {
                        picker = picker.child(
                            components::compact_button(
                                security.host_credential_clear,
                                components::Variant::Ghost,
                                metrics,
                            )
                            .id("connection.auth.credential.clear")
                            .debug_selector(|| "connection.auth.credential.clear".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.set_credential(None)
                                    {
                                        this.mark_host_draft_dirty();
                                        this.clear_resolved_protocol_validation(cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    if let Some(remember) = remember {
                        basic = basic.child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .min_w_0()
                                .gap(metrics.space(spacing::TIGHT))
                                .child(
                                    components::form_row(metrics)
                                        .when(has_domain, |row| {
                                            row.child(self.protocol_field_sized(
                                                ConnectionFormField::Domain,
                                                1.0,
                                                None,
                                            ))
                                        })
                                        .child(self.protocol_field_sized(
                                            ConnectionFormField::Secret,
                                            1.0,
                                            None,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .w_full()
                                        .child(remember)
                                        .children(new_password),
                                ),
                        );
                    } else if has_domain {
                        basic = basic.child(self.protocol_field_sized(
                            ConnectionFormField::Domain,
                            1.0,
                            None,
                        ));
                    }
                    if show_picker {
                        basic = basic.child(picker);
                    }
                }
                ConnectionFormField::Certificate => {
                    let mut choices = components::segmented_lines(metrics);
                    for policy in RdpCertificatePolicy::ALL {
                        choices = choices.child(
                            components::segment(
                                certificate_words(policy, self.workspace.locale()),
                                draft.certificate() == policy,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "connection.certificate.{}",
                                certificate_id(policy)
                            )))
                            .debug_selector(move || {
                                format!("connection.certificate.{}", certificate_id(policy))
                            })
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.certificate() != policy
                                    {
                                        draft.set_certificate(policy);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    has_options = true;
                    options = options.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::NARROW))
                            .debug_selector(|| "connection.field.certificate".to_owned())
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(strings.connection_field_certificate),
                            )
                            .child(choices),
                    );
                }
                ConnectionFormField::Security => {
                    let mut choices = components::segmented_lines(metrics);
                    for security in VncSecurity::ALL {
                        choices = choices.child(
                            components::segment(
                                security_words(security, self.workspace.locale()),
                                draft.security() == security,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "connection.security.{}",
                                security_id(security)
                            )))
                            .debug_selector(move || {
                                format!("connection.security.{}", security_id(security))
                            })
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.security() != security
                                    {
                                        draft.set_security(security);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    has_options = true;
                    options = options.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::NARROW))
                            .debug_selector(|| "connection.field.security".to_owned())
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(strings.connection_field_security),
                            )
                            .child(choices),
                    );
                }
                ConnectionFormField::Clipboard => {
                    // On unless the user turns it off: copy and paste between this
                    // computer and the remote desktop is what a session is expected
                    // to do (R6).
                    has_options = true;
                    options = options.child(
                        checkbox(
                            "connection.clipboard",
                            strings.connection_field_clipboard,
                            draft.clipboard(),
                            metrics,
                        )
                        .debug_selector(|| "connection.field.clipboard".to_owned())
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                let next = this
                                    .hosts
                                    .protocol_draft()
                                    .is_some_and(|draft| !draft.clipboard());
                                if let Some(draft) = this.hosts.protocol_draft_mut() {
                                    draft.set_clipboard(next);
                                    this.mark_host_draft_dirty();
                                }
                                cx.notify();
                            },
                        )),
                    );
                }
                ConnectionFormField::Audio => {
                    let monitor_ux =
                        crate::app::copy::monitor_ux::monitor_ux_for(self.workspace.locale());
                    has_options = true;
                    options = options.child(
                        checkbox(
                            "connection.audio",
                            monitor_ux.desktop_audio_field,
                            draft.audio(),
                            metrics,
                        )
                        .debug_selector(|| "connection.field.audio".to_owned())
                        .tooltip(components::tooltip(monitor_ux.desktop_audio_hint))
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                let next = this
                                    .hosts
                                    .protocol_draft()
                                    .is_some_and(|draft| !draft.audio());
                                if let Some(draft) = this.hosts.protocol_draft_mut() {
                                    draft.set_audio(next);
                                    this.mark_host_draft_dirty();
                                }
                                cx.notify();
                            },
                        )),
                    );
                }
                ConnectionFormField::DriveFolder => {
                    // A blank folder is the mapping turned off, so the field is the
                    // switch and the choice at once; the note says what the remote
                    // side gets and that it gets nothing more (R5).
                    has_options = true;
                    options = options.child(
                        self.protocol_field(ConnectionFormField::DriveFolder).child(
                            div()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "connection.drive_folder.note".to_owned())
                                .child(strings.connection_drive_folder_note),
                        ),
                    );
                }
                ConnectionFormField::Parity => {
                    let mut choices = components::segmented_lines(metrics);
                    for parity in SerialParity::ALL {
                        choices = choices.child(
                            components::segment(
                                parity_words(parity, self.workspace.locale()),
                                draft.parity() == parity,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "connection.parity.{}",
                                parity_id(parity)
                            )))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.parity() != parity
                                    {
                                        draft.set_parity(parity);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    has_options = true;
                    options = options.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::NARROW))
                            .debug_selector(|| "connection.field.parity".to_owned())
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(strings.connection_field_parity),
                            )
                            .child(choices),
                    );
                }
                ConnectionFormField::StopBits => {
                    let mut choices = components::segmented_lines(metrics);
                    for stop_bits in SerialStopBits::ALL {
                        choices = choices.child(
                            components::segment(
                                stop_bits.label(),
                                draft.stop_bits() == stop_bits,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "connection.stop_bits.{}",
                                stop_bits.label()
                            )))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.stop_bits() != stop_bits
                                    {
                                        draft.set_stop_bits(stop_bits);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    has_options = true;
                    options = options.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::NARROW))
                            .debug_selector(|| "connection.field.stop_bits".to_owned())
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(strings.connection_field_stop_bits),
                            )
                            .child(choices),
                    );
                }
                ConnectionFormField::Flow => {
                    let mut choices = components::segmented_lines(metrics);
                    for flow in SerialFlow::ALL {
                        choices = choices.child(
                            components::segment(
                                flow_words(flow, self.workspace.locale()),
                                draft.flow() == flow,
                                metrics,
                            )
                            .id(SharedString::from(format!(
                                "connection.flow.{}",
                                flow_id(flow)
                            )))
                            .on_click(cx.listener(
                                move |this, _event, _window, cx| {
                                    if let Some(draft) = this.hosts.protocol_draft_mut()
                                        && draft.flow() != flow
                                    {
                                        draft.set_flow(flow);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    has_options = true;
                    options = options.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::NARROW))
                            .debug_selector(|| "connection.field.flow".to_owned())
                            .child(
                                div()
                                    .text_size(metrics.caption_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(strings.connection_field_flow),
                            )
                            .child(choices),
                    );
                }
                ConnectionFormField::LocalEcho => {
                    let echo = draft.local_echo();
                    let receive_lf = draft.receive_lf_as_crlf();
                    has_options = true;
                    options = options
                        .child(
                            checkbox(
                                "connection.local_echo",
                                strings.connection_field_local_echo,
                                echo,
                                metrics,
                            )
                            .debug_selector(|| "connection.field.local_echo".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    let next = this
                                        .hosts
                                        .protocol_draft()
                                        .is_some_and(|draft| !draft.local_echo());
                                    if let Some(draft) = this.hosts.protocol_draft_mut() {
                                        draft.set_local_echo(next);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            checkbox(
                                "connection.receive_lf",
                                copy::ux_for(self.workspace.locale()).host_serial_receive_lf,
                                receive_lf,
                                metrics,
                            )
                            .debug_selector(|| "connection.field.receive_lf".to_owned())
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    let next = this
                                        .hosts
                                        .protocol_draft()
                                        .is_some_and(|draft| !draft.receive_lf_as_crlf());
                                    if let Some(draft) = this.hosts.protocol_draft_mut() {
                                        draft.set_receive_lf_as_crlf(next);
                                        this.mark_host_draft_dirty();
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                }
                ConnectionFormField::Device => {
                    basic = basic.child(line(
                        self.protocol_field_sized(ConnectionFormField::Device, 0.68, None),
                        self.protocol_field_sized(ConnectionFormField::Baud, 0.32, None),
                    ));
                }
                ConnectionFormField::Baud => {}
                ConnectionFormField::DataBits => {
                    has_options = true;
                    options = options.child(self.protocol_field_sized(
                        ConnectionFormField::DataBits,
                        0.32,
                        None,
                    ));
                }
                ConnectionFormField::Name => {
                    basic = basic.child(self.protocol_field_sized(
                        ConnectionFormField::Name,
                        1.0,
                        Some(ux.host_name_optional),
                    ));
                }
                ConnectionFormField::Group => {
                    organize = organize.child(self.protocol_field_with(
                        ConnectionFormField::Group,
                        1.0,
                        Some(ux.host_group_optional),
                        self.group_dropdown("connection", false, window, cx),
                    ));
                }
                ConnectionFormField::Tags => {
                    if let Some(tags_entity) = self
                        .protocol_fields
                        .as_ref()
                        .map(|fields| fields.tags.clone())
                    {
                        let invalid = self
                            .invalid_protocol_fields
                            .contains(&ConnectionFormField::Tags);
                        let problem = (self.last_invalid_protocol_field
                            == Some(ConnectionFormField::Tags))
                        .then(|| {
                            self.hosts
                                .message()
                                .filter(|m| m.failed())
                                .map(|m| m.text().to_owned())
                        })
                        .flatten();
                        organize = organize.child(self.tag_chips_editor(
                            "connection",
                            false,
                            tags_entity,
                            invalid,
                            problem,
                            window,
                            cx,
                        ));
                    }
                }
                // Where a desktop connection leaves this computer is a group of its
                // own, after the protocol's options (R5).
                ConnectionFormField::ProxyHost => {
                    proxy_group = Some(
                        self.host_section(copy::proxy_for(self.workspace.locale()).section)
                            .debug_selector(|| "connection.group.proxy".to_owned())
                            .child(self.proxy_section(
                                ProxyForm::Connection,
                                false,
                                [
                                    self.protocol_field_sized(
                                        ConnectionFormField::ProxyHost,
                                        0.72,
                                        None,
                                    ),
                                    self.protocol_field_sized(
                                        ConnectionFormField::ProxyPort,
                                        0.28,
                                        None,
                                    ),
                                    self.protocol_field_sized(
                                        ConnectionFormField::ProxyUser,
                                        1.0,
                                        None,
                                    ),
                                ],
                                window,
                                cx,
                            )),
                    );
                }
                ConnectionFormField::ProxyPort | ConnectionFormField::ProxyUser => {}
            }
        }
        let mut page = self.host_basic_fields().gap(metrics.space(spacing::BASE));
        match active_tab {
            ConnectionEditorTab::General => page = organize,
            ConnectionEditorTab::Options => {
                if has_options {
                    page = options;
                }
                page = page
                    .child(self.host_rule())
                    .child(self.protocol_mcp_access_section(&draft, window, cx));
            }
            ConnectionEditorTab::Network => {
                if let Some(mut proxy_group) = proxy_group {
                    if draft.protocol() == ProtocolKind::Telnet {
                        proxy_group =
                            proxy_group.child(self.telnet_jump_section(&draft, window, cx));
                    }
                    page = proxy_group;
                }
                if draft.protocol() == ProtocolKind::Telnet {
                    page = page
                        .child(self.host_rule())
                        .child(self.protocol_mcp_access_section(&draft, window, cx));
                }
            }
            ConnectionEditorTab::Automation => {
                if draft.has_automation() {
                    page = page
                        .child(
                            self.login_script_section(super::automation::Scope::Connection, cx)
                                .relative()
                                .child(self.host_reveal(&self.host_editor_controls.reveal_script)),
                        )
                        .child(self.host_rule())
                        .child(
                            self.triggers_section(super::automation::Scope::Connection, cx)
                                .relative()
                                .child(
                                    self.host_reveal(&self.host_editor_controls.reveal_triggers),
                                ),
                        );
                }
            }
        }
        let advanced = self.host_advanced(
            "connection",
            pages,
            active_tab,
            Self::choose_connection_section,
            page,
            window,
            cx,
        );
        let body = body.child(basic).child(advanced);

        Some(self.host_form_dialog(window, protocol, editing, body, cx))
    }
}

/// What a certificate policy is called in the form.
fn certificate_words(policy: RdpCertificatePolicy, locale: copy::Locale) -> &'static str {
    let words = copy::workbench_ux::workbench_ux_for(locale);
    match policy {
        RdpCertificatePolicy::Ask => words.rdp_certificate_ask,
        RdpCertificatePolicy::Reject => words.rdp_certificate_reject,
    }
}

/// What a choice of VNC security is called in the form.
fn security_words(security: VncSecurity, locale: copy::Locale) -> &'static str {
    let words = copy::workbench_ux::workbench_ux_for(locale);
    match security {
        VncSecurity::Automatic => words.vnc_security_automatic,
        VncSecurity::EncryptedOnly => words.vnc_security_encrypted,
    }
}

/// What a parity is called in the form.
fn parity_words(parity: SerialParity, locale: copy::Locale) -> &'static str {
    let words = copy::workbench_ux::workbench_ux_for(locale);
    match parity {
        SerialParity::None => words.serial_parity_none,
        SerialParity::Even => words.serial_parity_even,
        SerialParity::Odd => words.serial_parity_odd,
        SerialParity::Mark => words.serial_parity_mark,
        SerialParity::Space => words.serial_parity_space,
    }
}

/// What a flow control is called in the form. The two that name lines or characters of the
/// protocol read the same in every language.
fn flow_words(flow: SerialFlow, locale: copy::Locale) -> &'static str {
    match flow {
        SerialFlow::None => copy::workbench_ux::workbench_ux_for(locale).serial_flow_none,
        SerialFlow::Software | SerialFlow::Hardware => flow.label(),
    }
}

/// Stable identifier of a certificate policy, for a debug selector.
fn certificate_id(policy: RdpCertificatePolicy) -> &'static str {
    match policy {
        RdpCertificatePolicy::Ask => "ask",
        RdpCertificatePolicy::Reject => "reject",
    }
}

/// Stable identifier of a VNC security choice, for a debug selector.
fn security_id(security: VncSecurity) -> &'static str {
    match security {
        VncSecurity::Automatic => "automatic",
        VncSecurity::EncryptedOnly => "encrypted",
    }
}

/// Stable identifier of a parity choice, for a debug selector.
fn parity_id(parity: SerialParity) -> &'static str {
    match parity {
        SerialParity::None => "none",
        SerialParity::Even => "even",
        SerialParity::Odd => "odd",
        SerialParity::Mark => "mark",
        SerialParity::Space => "space",
    }
}

/// Stable identifier of a flow-control choice, for a debug selector.
fn flow_id(flow: SerialFlow) -> &'static str {
    match flow {
        SerialFlow::None => "none",
        SerialFlow::Software => "software",
        SerialFlow::Hardware => "hardware",
    }
}
