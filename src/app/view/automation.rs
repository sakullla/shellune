//! The window's side of login scripts and triggers (R3).
//!
//! Two halves live here. The first runs them: it gives every terminal its record's
//! login script and the triggers it watches (the global ones, then the record's own),
//! starts the script once the session is live - after the vault is unlocked when a
//! step sends one of its passwords, and not at all when that unlock is cancelled -
//! hands a password over at the moment a step sends it, counts what fired and raises
//! a trigger's notification.
//!
//! The second edits them: the "Login script" and "Triggers" groups of the host and
//! connection dialogs, and the global trigger list of Settings. A list shows what is
//! saved, one row each, with its buttons walked by the arrow keys; one form at a time
//! edits a step or a trigger and refuses what the record would refuse, next to the
//! field it is about.

use gpui::prelude::*;
use gpui::{
    Context, Div, Entity, FocusHandle, FontWeight, KeyDownEvent, SharedString, Window, div, px,
};
use shellune_core::{
    ConnectionRecord, CredentialId, LoginStep, SessionId, SessionKind, Trigger, TriggerAction,
    TriggerColor, TriggerId,
};

use super::ShelluneView;
use super::proxy_form::StopKey;
use super::security::SecurityPending;
use crate::app::automation::{
    ActionChoice, FormProblem, FormSpot, ScriptSkip, StepForm, TriggerForm,
};
use crate::app::components::{self, Variant};
use crate::app::copy::{self, AutomationStrings};
use crate::app::icons::{self, Icon};
use crate::app::terminal::TerminalPane;
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, Tone, palette, radius, spacing};

/// The edge of the colour swatch beside a highlight colour's name, in logical pixels
/// before zoom.
const SWATCH_SIZE: f32 = 8.0;

/// Which list a form edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The SSH host dialog.
    Host,
    /// The dialog of a Telnet or serial connection.
    Connection,
    /// The global triggers of Settings.
    Global,
}

impl Scope {
    /// The prefix of every selector of this scope.
    fn prefix(self) -> &'static str {
        match self {
            Self::Host => "hosts.automation",
            Self::Connection => "connection.automation",
            Self::Global => "settings.triggers",
        }
    }
}

/// One button of a list, in the order the arrow keys walk them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListAction {
    Toggle(usize),
    Edit(usize),
    Up(usize),
    Down(usize),
    Remove(usize),
    Add,
}

/// Which list holds the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Script,
    Triggers,
}

/// One choice of the open form that is not typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FormOption {
    Regex,
    SendText,
    SendVault,
    /// Unlocks the vault, so its passwords can be chosen.
    Unlock,
    Credential(usize),
    Action(ActionChoice),
    Color(TriggerColor),
    Enabled,
}

/// The step form while it is open.
struct StepEditor {
    scope: Scope,
    index: Option<usize>,
    expect: Entity<TextField>,
    text: Entity<TextField>,
    timeout: Entity<TextField>,
    regex: bool,
    vault: bool,
    credential: Option<CredentialId>,
    error: Option<(FormSpot, String)>,
}

/// The trigger form while it is open.
struct TriggerEditor {
    scope: Scope,
    index: Option<usize>,
    replaces: Option<TriggerId>,
    enabled: bool,
    name: Entity<TextField>,
    pattern: Entity<TextField>,
    text: Entity<TextField>,
    interval: Entity<TextField>,
    action: ActionChoice,
    color: TriggerColor,
    error: Option<(FormSpot, String)>,
}

/// The login script and trigger editors of the window (R3).
pub(crate) struct AutomationUi {
    step: Option<StepEditor>,
    trigger: Option<TriggerEditor>,
    /// The keyboard stop of a dialog's step list.
    script_focus: FocusHandle,
    /// The keyboard stop of a dialog's trigger list.
    triggers_focus: FocusHandle,
    /// The keyboard stop of the global trigger list in Settings.
    global_focus: FocusHandle,
    /// The keyboard stop of the open form's choices.
    options_focus: FocusHandle,
    /// The keyboard stop of the open form's Cancel and Save buttons.
    actions_focus: FocusHandle,
    /// The list and the button the arrow keys point at.
    list_cursor: Option<(Scope, ListKind, usize)>,
    options_cursor: Option<usize>,
    actions_cursor: Option<usize>,
    /// Why the global list could not be saved, last time.
    global_error: Option<String>,
}

impl AutomationUi {
    pub(crate) fn new(cx: &mut gpui::App) -> Self {
        Self {
            step: None,
            trigger: None,
            script_focus: cx.focus_handle().tab_stop(true),
            triggers_focus: cx.focus_handle().tab_stop(true),
            global_focus: cx.focus_handle().tab_stop(true),
            options_focus: cx.focus_handle().tab_stop(true),
            actions_focus: cx.focus_handle().tab_stop(true),
            list_cursor: None,
            options_cursor: None,
            actions_cursor: None,
            global_error: None,
        }
    }

    /// The keyboard stop of the global list, which Settings search lands on.
    pub(crate) fn global_focus(&self) -> FocusHandle {
        self.global_focus.clone()
    }

    /// The keyboard stops a dialog's Tab ring passes through: the step list and the
    /// trigger list.
    pub(crate) fn dialog_stops(&self) -> [TabStop; 2] {
        [
            TabStop::Control(self.script_focus.clone()),
            TabStop::Control(self.triggers_focus.clone()),
        ]
    }

    /// Closes the forms of a dialog that went away.
    pub(crate) fn close_dialog_forms(&mut self) {
        if self
            .step
            .as_ref()
            .is_some_and(|editor| editor.scope != Scope::Global)
        {
            self.step = None;
        }
        if self
            .trigger
            .as_ref()
            .is_some_and(|editor| editor.scope != Scope::Global)
        {
            self.trigger = None;
        }
    }
}

/// What a click on one of the open form's choices does.
fn option_click(
    option: FormOption,
    cx: &mut Context<ShelluneView>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |view, _event: &gpui::ClickEvent, window, cx| {
        window.focus(&view.automation_ui.options_focus);
        view.choose_form_option(option, cx);
    })
}

/// The name of a trigger colour.
fn color_name(color: TriggerColor, strings: &AutomationStrings) -> &'static str {
    match color {
        TriggerColor::Red => strings.color_red,
        TriggerColor::Yellow => strings.color_yellow,
        TriggerColor::Green => strings.color_green,
        TriggerColor::Blue => strings.color_blue,
        TriggerColor::Magenta => strings.color_magenta,
        TriggerColor::Cyan => strings.color_cyan,
    }
}

/// The selector suffix of a trigger colour.
fn color_id(color: TriggerColor) -> &'static str {
    match color {
        TriggerColor::Red => "red",
        TriggerColor::Yellow => "yellow",
        TriggerColor::Green => "green",
        TriggerColor::Blue => "blue",
        TriggerColor::Magenta => "magenta",
        TriggerColor::Cyan => "cyan",
    }
}

/// The name of a trigger action.
fn action_name(action: ActionChoice, strings: &AutomationStrings) -> &'static str {
    match action {
        ActionChoice::Highlight => strings.action_highlight,
        ActionChoice::Notify => strings.action_notify,
        ActionChoice::Send => strings.action_send,
    }
}

/// A form problem in the form's language.
///
/// The form edits one step, so a refusal of it is said without the step number the
/// domain counts from the start of a new list.
fn problem_text(problem: &FormProblem, locale: copy::Locale) -> String {
    use shellune_core::AutomationProblem as Problem;
    let strings = copy::automation_for(locale);
    match problem {
        FormProblem::NotANumber => strings.not_a_number.to_owned(),
        FormProblem::NoCredential => strings.step_no_credential.to_owned(),
        FormProblem::BadPattern(reason) => copy::fill(strings.bad_pattern, &[("reason", reason)]),
        FormProblem::Refused(FormSpot::Send, Problem::SendTooLong { max: 0 }) => {
            strings.send_empty.to_owned()
        }
        FormProblem::Refused(_, Problem::EmptyExpect { .. }) => {
            strings.form_expect_empty.to_owned()
        }
        FormProblem::Refused(_, Problem::ExpectTooLong { max, .. }) => {
            copy::fill(strings.form_expect_long, &[("max", &max.to_string())])
        }
        FormProblem::Refused(_, Problem::TimeoutOutOfRange { max, .. }) => {
            copy::fill(strings.form_timeout_range, &[("max", &max.to_string())])
        }
        FormProblem::Refused(_, problem) => copy::automation_problem_text(problem, locale),
    }
}

impl ShelluneView {
    // -----------------------------------------------------------------------
    // Running scripts and triggers
    // -----------------------------------------------------------------------

    /// The saved record a session was opened from, when it was one.
    fn session_record(&self, session: SessionId) -> Option<ConnectionRecord> {
        let host = match self.workspace.session(session)?.kind() {
            SessionKind::Remote { host }
            | SessionKind::Serial { host }
            | SessionKind::Telnet { host } => *host,
            _ => return None,
        };
        self.book.connection(host)
    }

    /// The triggers a session watches: the global ones first, then its record's own.
    fn triggers_for(&self, own: &[Trigger]) -> Vec<Trigger> {
        self.book
            .triggers()
            .iter()
            .chain(own.iter())
            .cloned()
            .collect()
    }

    /// Gives a terminal its login script and triggers, unless it already has them.
    /// `record` is the saved record of the session, or `None` to look it up.
    pub(super) fn install_pane_automation(
        &mut self,
        session: SessionId,
        pane: &Entity<TerminalPane>,
        script: Option<(Vec<LoginStep>, Vec<Trigger>)>,
        cx: &mut Context<Self>,
    ) {
        if pane.read(cx).automation_installed() {
            return;
        }
        let (steps, own) = script.unwrap_or_else(|| {
            self.session_record(session)
                .map(|record| (record.login_script().to_vec(), record.triggers().to_vec()))
                .unwrap_or_default()
        });
        let triggers = self.triggers_for(&own);
        pane.update(cx, |pane, cx| pane.install_automation(steps, &triggers, cx));
    }

    /// Starts a terminal's installed login script. A script that sends a vault
    /// password waits for the vault first; when the unlock cannot be asked or is
    /// cancelled the script is skipped and the session goes on without it.
    pub(super) fn start_pane_login_script(
        &mut self,
        session: SessionId,
        pane: &Entity<TerminalPane>,
        cx: &mut Context<Self>,
    ) {
        let (armed, reads_vault) = {
            let pane = pane.read(cx);
            (
                pane.login_script_armed(),
                !pane.login_script_credentials().is_empty(),
            )
        };
        if !armed {
            return;
        }
        if reads_vault && !self.vault_content_ready() {
            pane.update(cx, |pane, cx| pane.wait_login_script_for_vault(cx));
            let step = SecurityPending::LoginScript(session);
            if self.security_begin(vec![step.clone()], cx) {
                if !self.security_pending_contains(&step) {
                    // Another prompt holds the gate: the script cannot wait behind it.
                    pane.update(cx, |pane, cx| {
                        pane.skip_login_script(ScriptSkip::VaultLocked, cx);
                    });
                }
                return;
            }
        }
        pane.update(cx, TerminalPane::start_login_script);
    }

    /// Runs the record's login script again in a terminal whose session was reopened
    /// in place, the way a new terminal of an automatic reconnect does.
    pub(super) fn rerun_pane_login_script(
        &mut self,
        session: SessionId,
        pane: &Entity<TerminalPane>,
        cx: &mut Context<Self>,
    ) {
        if !pane.read(cx).automation_installed() {
            return;
        }
        let steps = self
            .session_record(session)
            .map(|record| record.login_script().to_vec())
            .unwrap_or_default();
        pane.update(cx, |pane, cx| pane.rearm_login_script(steps, cx));
        self.start_pane_login_script(session, pane, cx);
    }

    /// The vault the login script of `session` waited for is open: it runs now.
    pub(super) fn resume_login_script(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_for(session).cloned() {
            pane.update(cx, TerminalPane::start_login_script);
        }
    }

    /// The vault stayed locked: the login script of `session` does not run, and the
    /// session stays as it is.
    pub(super) fn skip_login_script_for(&mut self, session: SessionId, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane_for(session).cloned() {
            pane.update(cx, |pane, cx| {
                pane.skip_login_script(ScriptSkip::VaultLocked, cx);
            });
        }
    }

    /// Hands the password a login step sends to its terminal, read from the vault
    /// now. A vault that locked again while the script ran is unlocked first; `None`
    /// is handed over when the unlock cannot be asked or the record is gone.
    pub(super) fn answer_login_secret(
        &mut self,
        session: SessionId,
        pane: &Entity<TerminalPane>,
        step: usize,
        credential: CredentialId,
        cx: &mut Context<Self>,
    ) {
        if !self.vault_content_ready() {
            let pending = SecurityPending::LoginSecret {
                session,
                step,
                credential,
            };
            if self.security_begin(vec![pending.clone()], cx) {
                if !self.security_pending_contains(&pending) {
                    // Another prompt holds the gate: the step cannot wait behind it.
                    pane.update(cx, |pane, cx| pane.deliver_login_secret(step, None, cx));
                }
                return;
            }
        }
        self.deliver_vault_secret(pane, step, credential, cx);
    }

    /// The vault a waiting login step needed is open again: its password is sent.
    pub(super) fn resume_login_secret(
        &mut self,
        session: SessionId,
        step: usize,
        credential: CredentialId,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.pane_for(session).cloned() {
            self.deliver_vault_secret(&pane, step, credential, cx);
        }
    }

    /// The vault stayed locked under a waiting login step: the step fails, and the
    /// session stays as it is.
    pub(super) fn refuse_login_secret(
        &mut self,
        session: SessionId,
        step: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.pane_for(session).cloned() {
            pane.update(cx, |pane, cx| pane.deliver_login_secret(step, None, cx));
        }
    }

    /// Reads a step's password from the open vault and hands it to the terminal.
    fn deliver_vault_secret(
        &mut self,
        pane: &Entity<TerminalPane>,
        step: usize,
        credential: CredentialId,
        cx: &mut Context<Self>,
    ) {
        let secret = self
            .security
            .content()
            .and_then(|vault| vault.credential(credential))
            .and_then(|record| record.secret())
            .cloned();
        pane.update(cx, |pane, cx| pane.deliver_login_secret(step, secret, cx));
    }

    /// Counts triggers that fired, for the trigger lists.
    pub(super) fn count_triggers(&mut self, ids: &[TriggerId], cx: &mut Context<Self>) {
        for id in ids {
            *self.trigger_counts.entry(*id).or_insert(0) += 1;
        }
        cx.notify();
    }

    /// How often a trigger fired in this window.
    #[must_use]
    pub(crate) fn trigger_count(&self, id: TriggerId) -> u64 {
        self.trigger_counts.get(&id).copied().unwrap_or(0)
    }

    /// Gives every open terminal the triggers its records say now, after a change of
    /// the global list or of a record.
    pub(super) fn refresh_pane_triggers(&mut self, cx: &mut Context<Self>) {
        let panes: Vec<(SessionId, Entity<TerminalPane>)> = self
            .panes
            .iter()
            .filter_map(|open| {
                open.content
                    .terminal()
                    .map(|pane| (open.tag.session, pane.clone()))
            })
            .collect();
        for (session, pane) in panes {
            if !pane.read(cx).automation_installed() {
                continue;
            }
            let own = self
                .session_record(session)
                .map(|record| record.triggers().to_vec())
                .unwrap_or_default();
            let triggers = self.triggers_for(&own);
            pane.update(cx, |pane, cx| pane.set_triggers(&triggers, cx));
        }
    }

    // -----------------------------------------------------------------------
    // The lists the forms edit
    // -----------------------------------------------------------------------

    fn scope_steps(&self, scope: Scope) -> Vec<LoginStep> {
        match scope {
            Scope::Host => self
                .hosts
                .draft()
                .map(|draft| draft.login_script().to_vec())
                .unwrap_or_default(),
            Scope::Connection => self
                .hosts
                .protocol_draft()
                .map(|draft| draft.login_script().to_vec())
                .unwrap_or_default(),
            Scope::Global => Vec::new(),
        }
    }

    fn scope_triggers(&self, scope: Scope) -> Vec<Trigger> {
        match scope {
            Scope::Host => self
                .hosts
                .draft()
                .map(|draft| draft.triggers().to_vec())
                .unwrap_or_default(),
            Scope::Connection => self
                .hosts
                .protocol_draft()
                .map(|draft| draft.triggers().to_vec())
                .unwrap_or_default(),
            Scope::Global => self.book.triggers().to_vec(),
        }
    }

    fn store_steps(&mut self, scope: Scope, steps: Vec<LoginStep>, cx: &mut Context<Self>) {
        let changed = match scope {
            Scope::Host => self
                .hosts
                .draft_mut()
                .is_some_and(|draft| draft.set_login_script(steps)),
            Scope::Connection => self
                .hosts
                .protocol_draft_mut()
                .is_some_and(|draft| draft.set_login_script(steps)),
            Scope::Global => false,
        };
        if changed {
            self.mark_host_draft_dirty();
        }
        cx.notify();
    }

    /// Stores a trigger list. The global one is written at once; a dialog's waits for
    /// the dialog's save. Returns why the global one could not be written.
    fn store_triggers(
        &mut self,
        scope: Scope,
        triggers: Vec<Trigger>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let changed = match scope {
            Scope::Host => self
                .hosts
                .draft_mut()
                .is_some_and(|draft| draft.set_triggers(triggers)),
            Scope::Connection => self
                .hosts
                .protocol_draft_mut()
                .is_some_and(|draft| draft.set_triggers(triggers)),
            Scope::Global => {
                let strings = copy::automation_for(self.workspace.locale());
                if let Some(reason) = self.data_write_refusal() {
                    let reason = copy::fill(strings.triggers_save_failed, &[("reason", &reason)]);
                    self.automation_ui.global_error = Some(reason.clone());
                    cx.notify();
                    return Err(reason);
                }
                let mut next = self.book.clone();
                let locale = self.workspace.locale();
                let written = next
                    .set_triggers(triggers)
                    .map_err(|problem| copy::automation_problem_text(&problem, locale))
                    .and_then(|()| {
                        self.write_hosts_file(&next)
                            .map_err(|error| error.to_string())
                    });
                match written {
                    Ok(()) => {
                        self.automation_ui.global_error = None;
                        self.adopt_written_hosts(next, "", false, cx);
                    }
                    Err(reason) => {
                        let reason =
                            copy::fill(strings.triggers_save_failed, &[("reason", &reason)]);
                        self.automation_ui.global_error = Some(reason.clone());
                        cx.notify();
                        return Err(reason);
                    }
                }
                false
            }
        };
        if changed {
            self.mark_host_draft_dirty();
        }
        cx.notify();
        Ok(())
    }

    // -----------------------------------------------------------------------
    // The step form
    // -----------------------------------------------------------------------

    /// Puts the script step a save refused in its form with `reason`, or points at the
    /// list the refusal is about. Returns what should hold the keyboard.
    pub(super) fn reveal_automation_problem(
        &mut self,
        scope: Scope,
        problem: &shellune_core::AutomationProblem,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        use shellune_core::AutomationProblem as Problem;
        let (step, spot) = match problem {
            Problem::EmptyExpect { step } | Problem::ExpectTooLong { step, .. } => {
                (*step, FormSpot::Pattern)
            }
            Problem::TimeoutOutOfRange { step, .. } => (*step, FormSpot::Number),
            Problem::TooManySteps { .. } | Problem::SendTooLong { .. } => {
                return self.list_focus(scope, ListKind::Script);
            }
            _ => return self.list_focus(scope, ListKind::Triggers),
        };
        let first = self.fill_step_editor(scope, step.checked_sub(1), cx);
        let Some(editor) = self.automation_ui.step.as_mut() else {
            return first;
        };
        editor.error = Some((spot, reason.to_owned()));
        if spot == FormSpot::Number {
            editor.timeout.read(cx).focus_handle().clone()
        } else {
            first
        }
    }

    /// Opens the step form, empty for a new step or filled with step `index`.
    pub(super) fn open_step_editor(
        &mut self,
        scope: Scope,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.fill_step_editor(scope, index, cx);
        window.focus(&first);
    }

    /// Builds the step form and returns its first field's handle.
    fn fill_step_editor(
        &mut self,
        scope: Scope,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        let strings = copy::automation_for(self.workspace.locale());
        let form = index
            .and_then(|index| self.scope_steps(scope).get(index).map(StepForm::of))
            .unwrap_or_else(StepForm::empty);
        let field = |label: &'static str, text: String, cx: &mut Context<Self>| {
            cx.new(|cx| TextField::with_text(label, text, cx))
        };
        let expect = field(strings.step_expect, form.expect.clone(), cx);
        let text = field(strings.step_text, form.text.clone(), cx);
        let timeout = field(strings.step_timeout, form.timeout.clone(), cx);
        self.wire_form_fields(&[expect.clone(), text.clone(), timeout.clone()], cx);
        self.automation_ui.trigger = None;
        self.automation_ui.options_cursor = None;
        self.automation_ui.actions_cursor = None;
        let first = expect.read(cx).focus_handle().clone();
        self.automation_ui.step = Some(StepEditor {
            scope,
            index,
            expect,
            text,
            timeout,
            regex: form.regex,
            vault: form.vault,
            credential: form.credential,
            error: None,
        });
        cx.notify();
        first
    }

    /// Enter in a field saves the form; Tab walks the form's own ring.
    fn wire_form_fields(&mut self, fields: &[Entity<TextField>], cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        for entity in fields {
            let view = view.clone();
            entity.update(cx, |field, _cx| {
                field.on_submit(move |_text, window, app| {
                    let view = view.clone();
                    window.defer(app, move |window, app| {
                        let _ = view.update(app, |view, cx| view.save_automation_form(window, cx));
                    });
                    false
                });
            });
        }
        let stops_view = cx.entity().downgrade();
        TextField::wire_dynamic_tab_stops(
            fields,
            move |app| {
                stops_view
                    .upgrade()
                    .map(|view| view.read(app).automation_form_stops(app))
                    .unwrap_or_default()
            },
            cx,
        );
    }

    /// The Tab ring of the open form: its visible fields, its choices, its buttons.
    fn automation_form_stops(&self, _cx: &gpui::App) -> Vec<TabStop> {
        let ui = &self.automation_ui;
        let mut stops = Vec::new();
        if let Some(editor) = ui.step.as_ref() {
            stops.push(TabStop::Field(editor.expect.clone()));
            stops.push(TabStop::Control(ui.options_focus.clone()));
            if !editor.vault {
                stops.push(TabStop::Field(editor.text.clone()));
            }
            stops.push(TabStop::Field(editor.timeout.clone()));
        } else if let Some(editor) = ui.trigger.as_ref() {
            stops.push(TabStop::Field(editor.name.clone()));
            stops.push(TabStop::Field(editor.pattern.clone()));
            stops.push(TabStop::Control(ui.options_focus.clone()));
            if editor.action == ActionChoice::Send {
                stops.push(TabStop::Field(editor.text.clone()));
            }
            stops.push(TabStop::Field(editor.interval.clone()));
        } else {
            return stops;
        }
        stops.push(TabStop::Control(ui.actions_focus.clone()));
        stops
    }

    /// Closes the open form without changing anything.
    fn cancel_automation_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.open_form_scope();
        self.automation_ui.step = None;
        self.automation_ui.trigger = None;
        if let Some((scope, kind)) = scope {
            window.focus(&self.list_focus(scope, kind));
        }
        cx.notify();
    }

    /// The scope and kind of the open form.
    fn open_form_scope(&self) -> Option<(Scope, ListKind)> {
        if let Some(editor) = self.automation_ui.step.as_ref() {
            return Some((editor.scope, ListKind::Script));
        }
        self.automation_ui
            .trigger
            .as_ref()
            .map(|editor| (editor.scope, ListKind::Triggers))
    }

    fn list_focus(&self, scope: Scope, kind: ListKind) -> FocusHandle {
        match (scope, kind) {
            (Scope::Global, _) => self.automation_ui.global_focus.clone(),
            (_, ListKind::Script) => self.automation_ui.script_focus.clone(),
            (_, ListKind::Triggers) => self.automation_ui.triggers_focus.clone(),
        }
    }

    /// Saves the open form into its list, or keeps it open with the reason.
    fn save_automation_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        if let Some(editor) = self.automation_ui.step.as_ref() {
            let form = StepForm {
                expect: editor.expect.read(cx).text().to_owned(),
                regex: editor.regex,
                vault: editor.vault,
                text: editor.text.read(cx).text().to_owned(),
                credential: editor.credential,
                timeout: editor.timeout.read(cx).text().to_owned(),
            };
            let (scope, index) = (editor.scope, editor.index);
            match form.build() {
                Ok(step) => {
                    let mut steps = self.scope_steps(scope);
                    match index.filter(|index| *index < steps.len()) {
                        Some(index) => steps[index] = step,
                        None => steps.push(step),
                    }
                    if steps.len() > shellune_core::MAX_LOGIN_STEPS {
                        let problem = shellune_core::AutomationProblem::TooManySteps {
                            max: shellune_core::MAX_LOGIN_STEPS,
                        };
                        if let Some(editor) = self.automation_ui.step.as_mut() {
                            editor.error = Some((
                                FormSpot::Pattern,
                                copy::automation_problem_text(&problem, locale),
                            ));
                        }
                        cx.notify();
                        return;
                    }
                    self.store_steps(scope, steps, cx);
                    self.automation_ui.step = None;
                    window.focus(&self.list_focus(scope, ListKind::Script));
                }
                Err(problem) => {
                    let text = problem_text(&problem, locale);
                    if let Some(editor) = self.automation_ui.step.as_mut() {
                        editor.error = Some((problem.spot(), text));
                    }
                }
            }
            cx.notify();
            return;
        }
        let Some(editor) = self.automation_ui.trigger.as_ref() else {
            return;
        };
        let form = TriggerForm {
            id: editor.replaces,
            enabled: editor.enabled,
            name: editor.name.read(cx).text().to_owned(),
            pattern: editor.pattern.read(cx).text().to_owned(),
            action: editor.action,
            color: editor.color,
            text: editor.text.read(cx).text().to_owned(),
            interval: editor.interval.read(cx).text().to_owned(),
        };
        let (scope, index, replaces) = (editor.scope, editor.index, editor.replaces);
        match form.build() {
            Ok(trigger) => {
                let mut triggers = self.scope_triggers(scope);
                let id = trigger.id();
                match index.filter(|index| *index < triggers.len()) {
                    Some(index) => triggers[index] = trigger,
                    None => triggers.push(trigger),
                }
                if triggers.len() > shellune_core::MAX_TRIGGERS {
                    let problem = shellune_core::AutomationProblem::TooManyTriggers {
                        max: shellune_core::MAX_TRIGGERS,
                    };
                    if let Some(editor) = self.automation_ui.trigger.as_mut() {
                        editor.error = Some((
                            FormSpot::Name,
                            copy::automation_problem_text(&problem, locale),
                        ));
                    }
                    cx.notify();
                    return;
                }
                match self.store_triggers(scope, triggers, cx) {
                    Ok(()) => {
                        // The edited trigger keeps the count it had.
                        if let Some(old) = replaces
                            && let Some(count) = self.trigger_counts.remove(&old)
                        {
                            self.trigger_counts.insert(id, count);
                        }
                        self.automation_ui.trigger = None;
                        window.focus(&self.list_focus(scope, ListKind::Triggers));
                    }
                    Err(reason) => {
                        if let Some(editor) = self.automation_ui.trigger.as_mut() {
                            editor.error = Some((FormSpot::Name, reason));
                        }
                    }
                }
            }
            Err(problem) => {
                let text = problem_text(&problem, locale);
                if let Some(editor) = self.automation_ui.trigger.as_mut() {
                    editor.error = Some((problem.spot(), text));
                }
            }
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // The trigger form
    // -----------------------------------------------------------------------

    /// Opens the connection settings scrolled to the global triggers, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_triggers(&mut self, cx: &mut Context<Self>) {
        use super::settings::{Category, Item};
        self.capture_settings_page(Item::Triggers, cx);
        self.settings_reveal_item(Category::Connection, Item::Triggers);
    }

    /// Opens the editor of the first global trigger, for a capture.
    #[cfg(feature = "ui-capture")]
    pub fn capture_trigger_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_trigger_editor(Scope::Global, Some(0), window, cx);
        self.capture_triggers(cx);
    }

    /// Opens the trigger form, empty for a new trigger or filled with trigger `index`.
    pub(super) fn open_trigger_editor(
        &mut self,
        scope: Scope,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let strings = copy::automation_for(self.workspace.locale());
        let form = index
            .and_then(|index| self.scope_triggers(scope).get(index).map(TriggerForm::of))
            .unwrap_or_default();
        let field = |label: &'static str, text: String, cx: &mut Context<Self>| {
            cx.new(|cx| TextField::with_text(label, text, cx))
        };
        let name = field(strings.trigger_name, form.name.clone(), cx);
        let pattern = field(strings.trigger_pattern, form.pattern.clone(), cx);
        let text = field(strings.trigger_text, form.text.clone(), cx);
        let interval = field(strings.trigger_interval, form.interval.clone(), cx);
        self.wire_form_fields(
            &[
                name.clone(),
                pattern.clone(),
                text.clone(),
                interval.clone(),
            ],
            cx,
        );
        self.automation_ui.step = None;
        self.automation_ui.options_cursor = None;
        self.automation_ui.actions_cursor = None;
        window.focus(name.read(cx).focus_handle());
        self.automation_ui.trigger = Some(TriggerEditor {
            scope,
            index,
            replaces: form.id,
            enabled: form.enabled,
            name,
            pattern,
            text,
            interval,
            action: form.action,
            color: form.color,
            error: None,
        });
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // List actions
    // -----------------------------------------------------------------------

    fn list_actions(&self, scope: Scope, kind: ListKind) -> Vec<ListAction> {
        let mut actions = Vec::new();
        match kind {
            ListKind::Script => {
                let count = self.scope_steps(scope).len();
                for index in 0..count {
                    actions.push(ListAction::Edit(index));
                    if index > 0 {
                        actions.push(ListAction::Up(index));
                    }
                    if index + 1 < count {
                        actions.push(ListAction::Down(index));
                    }
                    actions.push(ListAction::Remove(index));
                }
                if self.automation_ui.step.is_none() {
                    actions.push(ListAction::Add);
                }
            }
            ListKind::Triggers => {
                for index in 0..self.scope_triggers(scope).len() {
                    actions.push(ListAction::Toggle(index));
                    actions.push(ListAction::Edit(index));
                    actions.push(ListAction::Remove(index));
                }
                if self.automation_ui.trigger.is_none() {
                    actions.push(ListAction::Add);
                }
            }
        }
        actions
    }

    fn run_list_action(
        &mut self,
        scope: Scope,
        kind: ListKind,
        action: ListAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (kind, action) {
            (ListKind::Script, ListAction::Edit(index)) => {
                self.open_step_editor(scope, Some(index), window, cx);
            }
            (ListKind::Script, ListAction::Add) => self.open_step_editor(scope, None, window, cx),
            (ListKind::Script, ListAction::Remove(index)) => {
                let mut steps = self.scope_steps(scope);
                if index < steps.len() {
                    steps.remove(index);
                    self.automation_ui.step = None;
                    self.store_steps(scope, steps, cx);
                }
            }
            (ListKind::Script, ListAction::Up(index) | ListAction::Down(index)) => {
                let mut steps = self.scope_steps(scope);
                let other = if matches!(action, ListAction::Up(_)) {
                    index.checked_sub(1)
                } else {
                    Some(index + 1)
                };
                if let Some(other) = other.filter(|other| *other < steps.len())
                    && index < steps.len()
                {
                    steps.swap(index, other);
                    self.automation_ui.step = None;
                    self.store_steps(scope, steps, cx);
                }
            }
            (ListKind::Triggers, ListAction::Edit(index)) => {
                self.open_trigger_editor(scope, Some(index), window, cx);
            }
            (ListKind::Triggers, ListAction::Add) => {
                self.open_trigger_editor(scope, None, window, cx);
            }
            (ListKind::Triggers, ListAction::Remove(index)) => {
                let mut triggers = self.scope_triggers(scope);
                if index < triggers.len() {
                    triggers.remove(index);
                    self.automation_ui.trigger = None;
                    let _ = self.store_triggers(scope, triggers, cx);
                }
            }
            (ListKind::Triggers, ListAction::Toggle(index)) => {
                let mut triggers = self.scope_triggers(scope);
                if let Some(trigger) = triggers.get_mut(index) {
                    let on = trigger.enabled();
                    trigger.set_enabled(!on);
                    let _ = self.store_triggers(scope, triggers, cx);
                }
            }
            _ => {}
        }
    }

    /// A key on a list: the arrows point at a button, Enter or Space presses it, Tab
    /// goes to the open form or on through the dialog.
    fn automation_list_key(
        &mut self,
        scope: Scope,
        kind: ListKind,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        let actions = self.list_actions(scope, kind);
        let at = self
            .automation_ui
            .list_cursor
            .filter(|(s, k, _)| *s == scope && *k == kind)
            .map_or(0, |(_, _, at)| at)
            .min(actions.len().saturating_sub(1));
        match key {
            StopKey::Tab { back } => {
                self.automation_ui.list_cursor = None;
                let form_here = self.open_form_scope() == Some((scope, kind));
                if form_here && !back {
                    let first = self
                        .automation_form_stops(cx)
                        .first()
                        .map(|stop| match stop {
                            TabStop::Field(field) => field.read(cx).focus_handle().clone(),
                            TabStop::Control(handle) => handle.clone(),
                        });
                    if let Some(first) = first {
                        cx.stop_propagation();
                        window.focus(&first);
                    }
                } else if scope != Scope::Global {
                    let stops = if scope == Scope::Host {
                        self.host_dialog_tab_stops()
                    } else {
                        self.protocol_dialog_tab_stops()
                    };
                    let handle = self.list_focus(scope, kind);
                    if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                        cx.stop_propagation();
                        TabStop::step(&stops, index, back, window, cx);
                    }
                }
                cx.notify();
            }
            StopKey::Choose => {
                cx.stop_propagation();
                if let Some(action) = actions.get(at).copied() {
                    self.run_list_action(scope, kind, action, window, cx);
                    let left = self.list_actions(scope, kind).len();
                    if self.open_form_scope().is_none() {
                        self.automation_ui.list_cursor =
                            Some((scope, kind, at.min(left.saturating_sub(1))));
                    } else {
                        self.automation_ui.list_cursor = None;
                    }
                }
                cx.notify();
            }
            moving => {
                cx.stop_propagation();
                self.automation_ui.list_cursor =
                    Some((scope, kind, moving.moved(at, actions.len())));
                cx.notify();
            }
        }
    }

    /// The choices of the open form, in the order the arrows walk them.
    fn form_options(&self) -> Vec<FormOption> {
        let mut options = Vec::new();
        if let Some(editor) = self.automation_ui.step.as_ref() {
            options.push(FormOption::Regex);
            options.push(FormOption::SendText);
            options.push(FormOption::SendVault);
            if editor.vault {
                if self.vault_locked() {
                    // A locked vault lists no password: its Unlock is the choice.
                    options.push(FormOption::Unlock);
                } else {
                    for index in 0..self.proxy_credential_choices_for_steps().len() {
                        options.push(FormOption::Credential(index));
                    }
                }
            }
        } else if let Some(editor) = self.automation_ui.trigger.as_ref() {
            options.extend(ActionChoice::ALL.map(FormOption::Action));
            if editor.action == ActionChoice::Highlight {
                options.extend(TriggerColor::ALL.map(FormOption::Color));
            }
            options.push(FormOption::Enabled);
        }
        options
    }

    /// The shared vault passwords a step can send, by name.
    fn proxy_credential_choices_for_steps(&self) -> Vec<shellune_core::CredentialMeta> {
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
        shared
    }

    fn choose_form_option(&mut self, option: FormOption, cx: &mut Context<Self>) {
        if option == FormOption::Unlock {
            self.security_begin(Vec::new(), cx);
            cx.notify();
            return;
        }
        let credentials = self.proxy_credential_choices_for_steps();
        if let Some(editor) = self.automation_ui.step.as_mut() {
            match option {
                FormOption::Regex => editor.regex = !editor.regex,
                FormOption::SendText => editor.vault = false,
                FormOption::SendVault => editor.vault = true,
                FormOption::Credential(index) => {
                    if let Some(meta) = credentials.get(index) {
                        editor.credential = Some(meta.id());
                    }
                }
                _ => {}
            }
            editor.error = None;
        } else if let Some(editor) = self.automation_ui.trigger.as_mut() {
            match option {
                FormOption::Action(action) => editor.action = action,
                FormOption::Color(color) => editor.color = color,
                FormOption::Enabled => editor.enabled = !editor.enabled,
                _ => {}
            }
            editor.error = None;
        }
        cx.notify();
    }

    /// A key on the form's choices: the arrows point, Enter or Space chooses, Tab
    /// walks the form's ring.
    fn automation_options_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let options = self.form_options();
        let at = self
            .automation_ui
            .options_cursor
            .unwrap_or(0)
            .min(options.len().saturating_sub(1));
        match key {
            StopKey::Tab { back } => {
                self.automation_ui.options_cursor = None;
                let stops = self.automation_form_stops(cx);
                let handle = self.automation_ui.options_focus.clone();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                    TabStop::step(&stops, index, back, window, cx);
                }
                cx.notify();
            }
            StopKey::Choose => {
                if let Some(option) = options.get(at).copied() {
                    self.automation_ui.options_cursor = Some(at);
                    self.choose_form_option(option, cx);
                }
            }
            moving => {
                self.automation_ui.options_cursor = Some(moving.moved(at, options.len()));
                cx.notify();
            }
        }
    }

    /// A key on the form's Cancel and Save: the arrows point, Enter or Space presses,
    /// Tab walks the form's ring.
    fn automation_actions_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        // Save is pointed at first.
        let at = self.automation_ui.actions_cursor.unwrap_or(1).min(1);
        match key {
            StopKey::Tab { back } => {
                self.automation_ui.actions_cursor = None;
                let stops = self.automation_form_stops(cx);
                let handle = self.automation_ui.actions_focus.clone();
                if let Some(index) = stops.iter().position(|stop| stop.is_control(&handle)) {
                    TabStop::step(&stops, index, back, window, cx);
                }
                cx.notify();
            }
            StopKey::Choose => {
                self.automation_ui.actions_cursor = None;
                if at == 0 {
                    self.cancel_automation_form(window, cx);
                } else {
                    self.save_automation_form(window, cx);
                }
            }
            moving => {
                self.automation_ui.actions_cursor = Some(moving.moved(at, 2));
                cx.notify();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------

    /// One small button of a list row, ringed while the arrows point at it.
    #[allow(clippy::too_many_arguments)]
    fn list_button(
        &self,
        scope: Scope,
        kind: ListKind,
        action: ListAction,
        label: &'static str,
        variant: Variant,
        selector: String,
        pointed: Option<ListAction>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let metrics = self.metrics();
        components::compact_button(label, variant, metrics)
            .when(pointed == Some(action), |button| {
                button.border_color(theme::swatch(palette::ACCENT))
            })
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .on_click(cx.listener(move |view, _event, window, cx| {
                view.automation_ui.list_cursor = None;
                view.run_list_action(scope, kind, action, window, cx);
            }))
    }

    /// The switch of one trigger: one of its row's list buttons, drawn as what it is.
    fn trigger_switch(
        &self,
        scope: Scope,
        index: usize,
        on: bool,
        pointed: Option<ListAction>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let action = ListAction::Toggle(index);
        let selector = format!("{}.trigger.toggle.{index}", scope.prefix());
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(metrics.hit_target())
            .px(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(if pointed == Some(action) {
                theme::swatch(palette::ACCENT)
            } else {
                theme::clear()
            })
            .cursor_pointer()
            .child(components::switch(on, metrics))
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .tooltip(components::tooltip(if on {
                strings.triggers_enabled
            } else {
                strings.triggers_disabled
            }))
            .on_click(cx.listener(move |view, _event, window, cx| {
                view.automation_ui.list_cursor = None;
                view.run_list_action(scope, ListKind::Triggers, action, window, cx);
            }))
    }

    /// The list button the arrows point at, while that list holds the keyboard.
    fn pointed_list_action(&self, scope: Scope, kind: ListKind) -> Option<ListAction> {
        let actions = self.list_actions(scope, kind);
        let (_, _, at) = self
            .automation_ui
            .list_cursor
            .filter(|(s, k, _)| *s == scope && *k == kind)?;
        actions
            .get(at.min(actions.len().saturating_sub(1)))
            .copied()
    }

    /// One group of a dialog's editors: a heading over its list, with no card of its own
    /// inside the dialog.
    fn automation_group(&self, title: &'static str) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .child(components::form_section(title, metrics))
    }

    /// The "Login script" group of a dialog.
    pub(super) fn login_script_section(&self, scope: Scope, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let prefix = scope.prefix();
        let steps = self.scope_steps(scope);
        let pointed = self.pointed_list_action(scope, ListKind::Script);
        let credentials = self.proxy_credential_choices_for_steps();
        let mut list = div()
            .id(SharedString::from(format!("{prefix}.script.list")))
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .debug_selector(move || format!("{prefix}.script.list"))
            .track_focus(&self.automation_ui.script_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.automation_list_key(scope, ListKind::Script, event, window, cx);
            }));
        if steps.is_empty() {
            list = list.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.script.empty"))
                    .child(strings.script_empty),
            );
        }
        let count = steps.len();
        for (index, step) in steps.iter().enumerate() {
            let send = match step.send() {
                shellune_core::SendText::Text { text } => {
                    copy::fill(strings.script_row_text, &[("text", text)])
                }
                shellune_core::SendText::VaultSecret { credential_id } => {
                    match credentials.iter().find(|meta| meta.id() == *credential_id) {
                        Some(meta) => {
                            copy::fill(strings.script_row_vault, &[("name", meta.name())])
                        }
                        None if self.vault_locked() => {
                            copy::fill(strings.script_row_vault, &[("name", "\u{2026}")])
                        }
                        None => strings.script_row_vault_missing.to_owned(),
                    }
                }
            };
            let row_text = copy::fill(
                strings.script_row,
                &[
                    ("step", &(index + 1).to_string()),
                    ("expect", step.expect()),
                    ("send", &send),
                    ("secs", &step.timeout_secs().to_string()),
                ],
            );
            let mut buttons = div()
                .flex()
                .flex_none()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(self.list_button(
                    scope,
                    ListKind::Script,
                    ListAction::Edit(index),
                    strings.edit,
                    Variant::Ghost,
                    format!("{prefix}.step.edit.{index}"),
                    pointed,
                    cx,
                ));
            if index > 0 {
                buttons = buttons.child(self.list_button(
                    scope,
                    ListKind::Script,
                    ListAction::Up(index),
                    strings.move_up,
                    Variant::Ghost,
                    format!("{prefix}.step.up.{index}"),
                    pointed,
                    cx,
                ));
            }
            if index + 1 < count {
                buttons = buttons.child(self.list_button(
                    scope,
                    ListKind::Script,
                    ListAction::Down(index),
                    strings.move_down,
                    Variant::Ghost,
                    format!("{prefix}.step.down.{index}"),
                    pointed,
                    cx,
                ));
            }
            buttons = buttons.child(self.list_button(
                scope,
                ListKind::Script,
                ListAction::Remove(index),
                strings.remove,
                Variant::Ghost,
                format!("{prefix}.step.remove.{index}"),
                pointed,
                cx,
            ));
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .debug_selector(move || format!("{prefix}.step.{index}"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.label_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(row_text)),
                    )
                    .child(buttons),
            );
        }
        let editing_here = self
            .automation_ui
            .step
            .as_ref()
            .is_some_and(|editor| editor.scope == scope);
        if !editing_here {
            list = list.child(div().flex().child(self.list_button(
                scope,
                ListKind::Script,
                ListAction::Add,
                strings.script_add,
                Variant::Ghost,
                format!("{prefix}.script.add"),
                pointed,
                cx,
            )));
        }
        let mut group = self
            .automation_group(strings.script_title)
            .debug_selector(move || format!("{prefix}.script"))
            .child(components::form_hint(strings.script_hint, metrics))
            .child(list);
        if editing_here {
            group = group.child(self.step_form(cx));
        }
        group
    }

    /// The open step form.
    fn step_form(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let Some(editor) = self.automation_ui.step.as_ref() else {
            return div();
        };
        let prefix = editor.scope.prefix();
        let field = |selector: String, label: &'static str, entity: &Entity<TextField>| {
            components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
                .child(components::form_label(label, metrics))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || selector.clone())
                        .child(entity.clone()),
                )
        };
        let options = self.form_options();
        let pointed = self.automation_ui.options_cursor.and_then(|at| {
            options
                .get(at.min(options.len().saturating_sub(1)))
                .copied()
        });
        let ring = |element: Div, option: FormOption| {
            element.when(pointed == Some(option), |element| {
                element.border_color(theme::swatch(palette::ACCENT))
            })
        };
        let mut choices = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .rounded(px(radius::MEDIUM))
            .debug_selector(move || format!("{prefix}.step.options"))
            .track_focus(&self.automation_ui.options_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.automation_options_key(event, window, cx);
            }))
            .child(
                div().flex().child(
                    ring(
                        components::compact_button(
                            format!(
                                "{} {}",
                                if editor.regex { "\u{2611}" } else { "\u{2610}" },
                                strings.step_regex
                            ),
                            Variant::Ghost,
                            metrics,
                        ),
                        FormOption::Regex,
                    )
                    .id(SharedString::from(format!("{prefix}.step.regex")))
                    .debug_selector(move || format!("{prefix}.step.regex"))
                    .on_click(option_click(FormOption::Regex, cx)),
                ),
            )
            .child(components::form_label(strings.step_send, metrics))
            .child(
                div().flex().child(
                    components::segmented(metrics)
                        .child(
                            ring(
                                components::segment(strings.step_send_text, !editor.vault, metrics),
                                FormOption::SendText,
                            )
                            .id(SharedString::from(format!("{prefix}.step.send.text")))
                            .debug_selector(move || format!("{prefix}.step.send.text"))
                            .on_click(option_click(FormOption::SendText, cx)),
                        )
                        .child(
                            ring(
                                components::segment(strings.step_send_vault, editor.vault, metrics),
                                FormOption::SendVault,
                            )
                            .id(SharedString::from(format!("{prefix}.step.send.vault")))
                            .debug_selector(move || format!("{prefix}.step.send.vault"))
                            .on_click(option_click(FormOption::SendVault, cx)),
                        ),
                ),
            );
        if editor.vault {
            if self.vault_locked() {
                choices = choices.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .child(components::form_hint(strings.step_vault_locked, metrics))
                        .child(
                            ring(
                                components::compact_button(
                                    copy::security_for(self.workspace.locale()).lock_unlock,
                                    Variant::Secondary,
                                    metrics,
                                ),
                                FormOption::Unlock,
                            )
                            .id(SharedString::from(format!("{prefix}.step.vault.unlock")))
                            .debug_selector(move || format!("{prefix}.step.vault.unlock"))
                            .on_click(option_click(FormOption::Unlock, cx)),
                        ),
                );
            } else {
                let shared = self.proxy_credential_choices_for_steps();
                if shared.is_empty() {
                    choices =
                        choices.child(components::form_hint(strings.step_vault_empty, metrics));
                }
                for (index, meta) in shared.iter().enumerate() {
                    let chosen = editor.credential == Some(meta.id());
                    choices = choices.child(
                        ring(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::TIGHT))
                                .px(metrics.scale(spacing::TIGHT))
                                .min_h(metrics.compact_control_height())
                                .rounded(px(radius::SMALL))
                                .border_1()
                                .border_color(theme::clear())
                                .cursor_pointer()
                                .when(chosen, |row| {
                                    row.bg(theme::swatch(palette::SURFACE_SELECTED))
                                })
                                .child(icons::icon(
                                    Icon::Lock,
                                    metrics.small_icon_size(),
                                    theme::swatch(if chosen {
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
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(meta.name().to_owned())),
                                ),
                            FormOption::Credential(index),
                        )
                        .id(SharedString::from(format!(
                            "{prefix}.step.credential.{index}"
                        )))
                        .debug_selector(move || format!("{prefix}.step.credential.{index}"))
                        .on_click(option_click(FormOption::Credential(index), cx)),
                    );
                }
            }
        }
        let mut form = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .pt(metrics.scale(spacing::SNUG))
            .debug_selector(move || format!("{prefix}.step.form"))
            .child(field(
                format!("{prefix}.step.field.expect"),
                strings.step_expect,
                &editor.expect,
            ))
            .child(choices);
        if !editor.vault {
            form = form.child(field(
                format!("{prefix}.step.field.text"),
                strings.step_text,
                &editor.text,
            ));
        }
        form = form.child(field(
            format!("{prefix}.step.field.timeout"),
            strings.step_timeout,
            &editor.timeout,
        ));
        if let Some((_, error)) = editor.error.clone() {
            form = form.child(self.form_error(prefix, error));
        }
        form.child(self.form_actions(prefix, cx))
    }

    fn form_error(&self, prefix: &'static str, error: String) -> Div {
        let metrics = self.metrics();
        div()
            .whitespace_normal()
            .text_size(metrics.caption_size())
            .text_color(Tone::Danger.text())
            .debug_selector(move || format!("{prefix}.form.error"))
            .child(SharedString::from(error))
    }

    /// Cancel and Save of the open form: one keyboard stop, Save pointed at first.
    fn form_actions(&self, prefix: &'static str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let keyed = self.automation_ui.actions_cursor.is_some();
        let pointed = self.automation_ui.actions_cursor.unwrap_or(1).min(1);
        div()
            .flex()
            .flex_wrap()
            .justify_end()
            .gap(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .debug_selector(move || format!("{prefix}.form.actions"))
            .track_focus(&self.automation_ui.actions_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.automation_actions_key(event, window, cx);
            }))
            .child(
                components::compact_button(strings.cancel, Variant::Ghost, metrics)
                    .when(keyed && pointed == 0, |button| {
                        button.border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(SharedString::from(format!("{prefix}.form.cancel")))
                    .debug_selector(move || format!("{prefix}.form.cancel"))
                    .on_click(cx.listener(|view, _event, window, cx| {
                        view.cancel_automation_form(window, cx);
                    })),
            )
            .child(
                components::compact_button(strings.save, Variant::Primary, metrics)
                    .when(keyed && pointed == 1, |button| {
                        button.border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(SharedString::from(format!("{prefix}.form.save")))
                    .debug_selector(move || format!("{prefix}.form.save"))
                    .on_click(cx.listener(|view, _event, window, cx| {
                        view.save_automation_form(window, cx);
                    })),
            )
    }

    /// The "Triggers" group of a dialog, or the global list of Settings.
    pub(super) fn triggers_section(&self, scope: Scope, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let prefix = scope.prefix();
        let triggers = self.scope_triggers(scope);
        let pointed = self.pointed_list_action(scope, ListKind::Triggers);
        let focus = self.list_focus(scope, ListKind::Triggers);
        let global = scope == Scope::Global;
        let mut rows: Vec<Div> = Vec::with_capacity(triggers.len() + 1);
        if triggers.is_empty() {
            rows.push(
                div()
                    .py(metrics.scale(spacing::HALF))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("{prefix}.empty"))
                    .child(strings.triggers_empty),
            );
        }
        for (index, trigger) in triggers.iter().enumerate() {
            let action = ActionChoice::of(trigger.action());
            let what = match trigger.action() {
                TriggerAction::Highlight { color } => format!(
                    "{} \u{00B7} {}",
                    action_name(action, strings),
                    color_name(*color, strings)
                ),
                TriggerAction::Send { text } => {
                    format!("{} \u{00B7} \"{text}\"", action_name(action, strings))
                }
                TriggerAction::Notify => action_name(action, strings).to_owned(),
            };
            let fired = self.trigger_count(trigger.id());
            let on = trigger.enabled();
            rows.push(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::SNUG))
                    .when(!global, |row| row.py(metrics.scale(spacing::HALF)))
                    .debug_selector(move || format!("{prefix}.trigger.{index}"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.body_size())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::swatch(if on {
                                        palette::TEXT_PRIMARY
                                    } else {
                                        palette::TEXT_MUTED
                                    }))
                                    .child(SharedString::from(trigger.name().to_owned())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(SharedString::from(format!(
                                        "/{}/ \u{2192} {what}",
                                        trigger.pattern()
                                    ))),
                            )
                            .children((fired > 0).then(|| {
                                div()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .debug_selector(move || {
                                        format!("{prefix}.trigger.count.{index}")
                                    })
                                    .child(copy::fill(
                                        strings.triggers_count,
                                        &[("count", &fired.to_string())],
                                    ))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(self.trigger_switch(scope, index, on, pointed, cx))
                            .child(self.list_button(
                                scope,
                                ListKind::Triggers,
                                ListAction::Edit(index),
                                strings.edit,
                                Variant::Ghost,
                                format!("{prefix}.trigger.edit.{index}"),
                                pointed,
                                cx,
                            ))
                            .child(self.list_button(
                                scope,
                                ListKind::Triggers,
                                ListAction::Remove(index),
                                strings.remove,
                                Variant::Ghost,
                                format!("{prefix}.trigger.remove.{index}"),
                                pointed,
                                cx,
                            )),
                    ),
            );
        }
        let editing_here = self
            .automation_ui
            .trigger
            .as_ref()
            .is_some_and(|editor| editor.scope == scope);
        let add = (!editing_here).then(|| {
            self.list_button(
                scope,
                ListKind::Triggers,
                ListAction::Add,
                strings.triggers_add,
                if global {
                    Variant::Soft
                } else {
                    Variant::Ghost
                },
                format!("{prefix}.add"),
                pointed,
                cx,
            )
        });
        let list = |list: Div, cx: &mut Context<Self>| {
            list.id(SharedString::from(format!("{prefix}.list")))
                .debug_selector(move || format!("{prefix}.list"))
                .track_focus(&focus)
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    this.automation_list_key(scope, ListKind::Triggers, event, window, cx);
                }))
        };
        if global {
            return self.global_triggers(rows, add, list, cx);
        }
        let column = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .rounded(px(radius::MEDIUM))
            .children(rows)
            .children(add.map(|add| div().flex().pt(metrics.scale(spacing::HAIRLINE)).child(add)));
        let group = self
            .automation_group(strings.triggers_title)
            .debug_selector(move || format!("{prefix}.triggers"))
            .child(components::form_hint(strings.triggers_hint_host, metrics))
            .child(list(column, cx).focus(super::files_focus_ring));
        if editing_here {
            group.child(self.trigger_form(cx))
        } else {
            group
        }
    }

    /// The triggers of every terminal, a group of the connection settings: the way to add
    /// one beside the heading, one row per trigger, and the open form at the end of the
    /// same card.
    fn global_triggers(
        &self,
        rows: Vec<Div>,
        add: Option<gpui::Stateful<Div>>,
        list: impl FnOnce(Div, &mut Context<Self>) -> gpui::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let prefix = Scope::Global.prefix();
        // The list is one keyboard stop and its form is made of others, so the ring is the
        // rows' own. It lies in the card's padding and is there, undrawn, at rest.
        let line = px(components::HAIRLINE_WIDTH);
        let rows = div()
            .flex()
            .flex_col()
            .min_w_0()
            .mx(-metrics.space(spacing::TIGHT))
            .child(
                list(
                    self.settings_row_stack(rows)
                        .px(metrics.space(spacing::TIGHT) - line)
                        .rounded(metrics.radius_medium())
                        .border_1()
                        .border_color(theme::clear()),
                    cx,
                )
                .focus(super::files_focus_ring),
            );
        let card = components::open_section_rows(
            "triggers",
            [rows.into_any_element()]
                .into_iter()
                .chain(
                    self.automation_ui
                        .global_error
                        .clone()
                        .map(|error| self.form_error(prefix, error).into_any_element()),
                )
                .chain(
                    self.automation_ui
                        .trigger
                        .as_ref()
                        .is_some_and(|editor| editor.scope == Scope::Global)
                        .then(|| self.trigger_form(cx).into_any_element()),
                ),
            metrics,
        );
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(move || prefix.to_owned())
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::SNUG))
                    .px(metrics.space(spacing::HAIRLINE))
                    .when(
                        self.settings_item_found(super::settings::Item::Triggers),
                        |heading| heading.child(components::accent_mark(true, metrics)),
                    )
                    .child(
                        self.settings_section_header(
                            strings.triggers_title,
                            Some(strings.triggers_hint_global),
                        )
                        .flex_1(),
                    )
                    .children(add.map(gpui::Stateful::flex_none)),
            )
            .child(card)
    }

    /// The open trigger form.
    fn trigger_form(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::automation_for(self.workspace.locale());
        let Some(editor) = self.automation_ui.trigger.as_ref() else {
            return div();
        };
        let prefix = editor.scope.prefix();
        let field = |selector: String, label: &'static str, entity: &Entity<TextField>| {
            components::form_cell(1.0, components::FORM_FIELD_MIN_WIDTH, metrics)
                .child(components::form_label(label, metrics))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .debug_selector(move || selector.clone())
                        .child(entity.clone()),
                )
        };
        let options = self.form_options();
        let pointed = self.automation_ui.options_cursor.and_then(|at| {
            options
                .get(at.min(options.len().saturating_sub(1)))
                .copied()
        });
        let ring = |element: Div, option: FormOption| {
            element.when(pointed == Some(option), |element| {
                element.border_color(theme::swatch(palette::ACCENT))
            })
        };
        let mut actions = components::segmented(metrics);
        for action in ActionChoice::ALL {
            actions = actions.child(
                ring(
                    components::segment(
                        action_name(action, strings),
                        editor.action == action,
                        metrics,
                    ),
                    FormOption::Action(action),
                )
                .id(SharedString::from(format!(
                    "{prefix}.form.action.{}",
                    action.id()
                )))
                .debug_selector(move || format!("{prefix}.form.action.{}", action.id()))
                .on_click(option_click(FormOption::Action(action), cx)),
            );
        }
        let mut choices = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .rounded(px(radius::MEDIUM))
            .debug_selector(move || format!("{prefix}.form.options"))
            .track_focus(&self.automation_ui.options_focus)
            .focus(super::files_focus_ring)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.automation_options_key(event, window, cx);
            }))
            .child(components::form_label(strings.trigger_action, metrics))
            .child(div().flex().child(actions));
        if editor.action == ActionChoice::Highlight {
            let mut colors = components::segmented(metrics);
            for color in TriggerColor::ALL {
                colors = colors.child(
                    ring(
                        components::segment(
                            color_name(color, strings),
                            editor.color == color,
                            metrics,
                        )
                        .child(
                            div()
                                .ml(metrics.scale(spacing::HAIRLINE))
                                .size(metrics.scale(SWATCH_SIZE))
                                .rounded_full()
                                .bg(gpui::rgb({
                                    let rgb = shellune_terminal::trigger_colour(color);
                                    (u32::from(rgb.r) << 16)
                                        | (u32::from(rgb.g) << 8)
                                        | u32::from(rgb.b)
                                })),
                        ),
                        FormOption::Color(color),
                    )
                    .id(SharedString::from(format!(
                        "{prefix}.form.color.{}",
                        color_id(color)
                    )))
                    .debug_selector(move || format!("{prefix}.form.color.{}", color_id(color)))
                    .on_click(option_click(FormOption::Color(color), cx)),
                );
            }
            choices = choices
                .child(components::form_label(strings.trigger_color, metrics))
                .child(div().flex().child(colors));
        }
        choices = choices.child(
            div().flex().child(
                ring(
                    components::compact_button(
                        format!(
                            "{} {}",
                            if editor.enabled {
                                "\u{2611}"
                            } else {
                                "\u{2610}"
                            },
                            strings.triggers_enabled
                        ),
                        Variant::Ghost,
                        metrics,
                    ),
                    FormOption::Enabled,
                )
                .id(SharedString::from(format!("{prefix}.form.enabled")))
                .debug_selector(move || format!("{prefix}.form.enabled"))
                .on_click(option_click(FormOption::Enabled, cx)),
            ),
        );
        let mut form = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::SNUG))
            .pt(metrics.scale(spacing::SNUG))
            .debug_selector(move || format!("{prefix}.form"))
            .child(
                components::form_row(metrics)
                    .child(field(
                        format!("{prefix}.form.field.name"),
                        strings.trigger_name,
                        &editor.name,
                    ))
                    .child(field(
                        format!("{prefix}.form.field.pattern"),
                        strings.trigger_pattern,
                        &editor.pattern,
                    )),
            )
            .child(choices);
        if editor.action == ActionChoice::Send {
            form = form.child(field(
                format!("{prefix}.form.field.text"),
                strings.trigger_text,
                &editor.text,
            ));
        }
        form = form.child(field(
            format!("{prefix}.form.field.interval"),
            strings.trigger_interval,
            &editor.interval,
        ));
        if let Some((_, error)) = editor.error.clone() {
            form = form.child(self.form_error(prefix, error));
        }
        form.child(self.form_actions(prefix, cx))
    }
}
