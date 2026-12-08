//! Login scripts and triggers inside one terminal pane (R3).
//!
//! The records themselves - what a step waits for, what a trigger watches - live in
//! `shellune-core`. This module is what a running pane does with them, with no window,
//! no vault and no clock of its own, so every rule can be tested without a session:
//!
//! * a [`PaneAutomation`] reads the same output bytes the grid reads, as escape-free
//!   lines ([`OutputLines`]), and answers with [`Effect`]s the pane carries out - text
//!   to write, a vault password to ask the window for, a timer to start, a
//!   notification, the triggers that fired;
//! * a login script waits for its current step's text in the line being written and
//!   the few lines before it, sends the step's answer once, and fails - naming the
//!   step and why, never a value - when the step times out, the session ends or the
//!   vault cannot hand over the password;
//! * a trigger is matched once per finished line: a highlight is painted by the
//!   terminal itself, a notification and a sent answer are held to the trigger's
//!   interval, a sent answer never fires on the alternate screen, and the echo of an
//!   answer it sent is not matched again.
//!
//! A password the script sends is added to the pane's [`LogMask`] before it is
//! written, so a device that echoes it back never puts it in a session log.

use std::time::{Duration, Instant};

use shellune_core::{
    AutomationProblem, CredentialId, LoginStep, SecretString, SendText, Trigger, TriggerAction,
    TriggerColor, TriggerId,
};
use shellune_terminal::{LogMask, OutputLines, UserHighlight};

/// How many finished lines before the one being written a login step looks at: a
/// prompt is usually the current line, and a banner may end just before it.
pub const SCRIPT_TAIL_LINES: usize = 3;

/// How long the echo of a trigger's answer is waited for, so it is not matched again.
pub const ECHO_WINDOW: Duration = Duration::from_secs(2);

/// The longest line a notification repeats, in characters.
const NOTICE_LINE_CHARS: usize = 200;

/// What a login step waits for, compiled once.
enum StepMatcher {
    /// Literal text anywhere in the lines looked at.
    Literal(String),
    /// A regular expression (compiled with the same limits a trigger has).
    Pattern(UserHighlight),
}

impl StepMatcher {
    fn of(step: &LoginStep) -> Option<Self> {
        if step.expect_regex() {
            UserHighlight::new(step.expect(), TriggerColor::Red)
                .ok()
                .map(Self::Pattern)
        } else {
            Some(Self::Literal(step.expect().to_owned()))
        }
    }

    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Literal(literal) => text.contains(literal.as_str()),
            Self::Pattern(pattern) => pattern.matches(text).next().is_some(),
        }
    }
}

/// Why a login script stopped before its last step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptFailure {
    /// The step's text did not appear within its timeout.
    TimedOut {
        /// The step's timeout, in seconds.
        secs: u16,
    },
    /// The session ended while the step was waiting.
    SessionEnded,
    /// The vault could not hand over the password the step sends.
    SecretUnavailable,
    /// The step's regular expression does not compile.
    BadPattern,
}

/// Why a login script did not run at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptSkip {
    /// The vault stayed locked: the unlock was cancelled or could not be asked.
    VaultLocked,
}

/// Where a login script is, as the pane shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptStatus {
    /// The script reads the vault, which is being unlocked first.
    WaitingForVault {
        /// How many steps the script has.
        total: usize,
    },
    /// Step `step` (1-based) is waiting for its text.
    Running {
        /// The step, counted from 1.
        step: usize,
        /// How many steps the script has.
        total: usize,
        /// The text the step waits for (never a secret: the user typed it as a
        /// prompt to recognise).
        expect: String,
    },
    /// Every step sent its answer.
    Finished {
        /// How many steps ran.
        total: usize,
    },
    /// Step `step` (1-based) stopped the script.
    Failed {
        /// The step, counted from 1.
        step: usize,
        /// How many steps the script has.
        total: usize,
        /// Why.
        reason: ScriptFailure,
    },
    /// The script did not run.
    Skipped(ScriptSkip),
    /// The user cancelled the script.
    Cancelled,
}

impl ScriptStatus {
    /// Whether the script is still doing something the user may cancel.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::WaitingForVault { .. } | Self::Running { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Installed, not started: the window has not decided yet (the vault).
    Armed,
    WaitingForVault,
    Running {
        at: usize,
    },
    /// The step's answer is a vault password the window was asked for.
    AwaitingSecret {
        at: usize,
    },
    Finished,
    Failed {
        at: usize,
        reason: ScriptFailure,
    },
    Skipped(ScriptSkip),
    Cancelled,
}

/// One login script on its way.
struct LoginRun {
    steps: Vec<LoginStep>,
    matchers: Vec<Option<StepMatcher>>,
    phase: Phase,
    /// Dismissed by the user: a finished, failed or skipped script draws nothing more.
    dismissed: bool,
}

/// What the pane does because of its automation.
#[derive(Debug)]
pub enum Effect {
    /// Write this to the session. A `secret` write is never echoed locally, never
    /// counted as a typed command and already masked in the session log.
    Write {
        /// The bytes, as text, with their carriage return.
        text: SecretString,
        /// Whether it is a password from the vault.
        secret: bool,
    },
    /// Ask the window for the password of `credential`, for step `step` (0-based).
    NeedSecret {
        /// The step, counted from 0.
        step: usize,
        /// The shared vault credential it names.
        credential: CredentialId,
    },
    /// Call [`PaneAutomation::timer_fired`] with `generation` after `after`.
    Timer {
        /// Which step the timer belongs to.
        generation: u64,
        /// How long the step may wait.
        after: Duration,
    },
    /// Show a desktop notification for a trigger.
    Notify {
        /// The trigger's name.
        name: String,
        /// The line that matched, with any masked secret replaced.
        line: String,
    },
    /// These triggers fired, for the counts the trigger list shows.
    Fired(Vec<TriggerId>),
}

impl std::fmt::Debug for LoginRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginRun")
            .field("steps", &self.steps.len())
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

/// One trigger, compiled, with its own clock.
struct LiveTrigger {
    trigger: Trigger,
    matcher: Option<UserHighlight>,
    last: Option<Instant>,
}

/// The login script, the triggers and the log mask of one pane (R3).
#[derive(Default)]
pub struct PaneAutomation {
    /// The escape-free output, kept only while something watches it.
    lines: Option<OutputLines>,
    triggers: Vec<LiveTrigger>,
    script: Option<LoginRun>,
    mask: LogMask,
    /// The text a trigger just sent, and until when its echo is skipped.
    echo: Option<(String, Instant)>,
    /// Bumped on every step change, so a timer of an earlier step does nothing.
    generation: u64,
    /// Whether the window has given this pane its records.
    installed: bool,
}

impl std::fmt::Debug for PaneAutomation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaneAutomation")
            .field("triggers", &self.triggers.len())
            .field("script", &self.script)
            .field("mask", &self.mask)
            .finish_non_exhaustive()
    }
}

impl PaneAutomation {
    /// The secrets this pane's logs mask.
    #[must_use]
    pub fn mask(&self) -> &LogMask {
        &self.mask
    }

    /// Whether the window has given this pane its script and triggers.
    #[must_use]
    pub fn installed(&self) -> bool {
        self.installed
    }

    /// Marks the records as given.
    pub fn mark_installed(&mut self) {
        self.installed = true;
    }

    /// Replaces the triggers watched, in order (global ones first). Returns the
    /// highlights the terminal paints. A trigger kept with the same id keeps its clock.
    pub fn set_triggers(&mut self, triggers: &[Trigger]) -> Vec<UserHighlight> {
        let previous = std::mem::take(&mut self.triggers);
        self.triggers = triggers
            .iter()
            .map(|trigger| {
                let last = previous
                    .iter()
                    .find(|old| old.trigger.id() == trigger.id())
                    .and_then(|old| old.last);
                let color = match trigger.action() {
                    TriggerAction::Highlight { color } => *color,
                    _ => TriggerColor::Red,
                };
                LiveTrigger {
                    matcher: UserHighlight::new(trigger.pattern(), color).ok(),
                    trigger: trigger.clone(),
                    last,
                }
            })
            .collect();
        self.keep_lines();
        UserHighlight::from_triggers(triggers).0
    }

    /// Installs a login script that waits for [`Self::start_script`] (or a skip).
    /// Output is read from now on, so a prompt that arrives before the start is
    /// still answered.
    pub fn arm_script(&mut self, steps: Vec<LoginStep>) {
        if steps.is_empty() {
            self.script = None;
            self.keep_lines();
            return;
        }
        let matchers = steps.iter().map(StepMatcher::of).collect();
        self.script = Some(LoginRun {
            steps,
            matchers,
            phase: Phase::Armed,
            dismissed: false,
        });
        self.generation += 1;
        self.keep_lines();
        // A script answers what comes after it was installed, never older text.
        if let Some(lines) = self.lines.as_mut() {
            lines.clear();
        }
    }

    /// Whether an installed script has not started yet.
    #[must_use]
    pub fn script_armed(&self) -> bool {
        self.script
            .as_ref()
            .is_some_and(|run| matches!(run.phase, Phase::Armed | Phase::WaitingForVault))
    }

    /// The vault credentials the installed script reads.
    #[must_use]
    pub fn script_credentials(&self) -> Vec<CredentialId> {
        self.script
            .as_ref()
            .map(|run| {
                run.steps
                    .iter()
                    .filter_map(|step| step.send().credential_id())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The script waits for the vault to be unlocked.
    pub fn wait_for_vault(&mut self) {
        if let Some(run) = self.script.as_mut()
            && run.phase == Phase::Armed
        {
            run.phase = Phase::WaitingForVault;
        }
    }

    /// Starts the installed script and answers a prompt that is already there.
    pub fn start_script(&mut self, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(run) = self.script.as_mut() else {
            return effects;
        };
        if !matches!(run.phase, Phase::Armed | Phase::WaitingForVault) {
            return effects;
        }
        self.begin_step(0, &mut effects);
        self.check_script(&mut effects, now);
        effects
    }

    /// The script will not run (the vault stayed locked).
    pub fn skip_script(&mut self, why: ScriptSkip) {
        if let Some(run) = self.script.as_mut()
            && matches!(run.phase, Phase::Armed | Phase::WaitingForVault)
        {
            run.phase = Phase::Skipped(why);
            run.dismissed = false;
        }
        self.generation += 1;
        self.keep_lines();
    }

    /// The user stopped the script: nothing more is sent.
    pub fn cancel_script(&mut self) {
        if let Some(run) = self.script.as_mut()
            && matches!(
                run.phase,
                Phase::Armed
                    | Phase::WaitingForVault
                    | Phase::Running { .. }
                    | Phase::AwaitingSecret { .. }
            )
        {
            run.phase = Phase::Cancelled;
        }
        self.generation += 1;
        self.keep_lines();
    }

    /// Hides a script that is over; a running one is cancelled instead.
    pub fn dismiss_script(&mut self) {
        if self.script.as_ref().is_some_and(|run| {
            matches!(
                run.phase,
                Phase::Running { .. } | Phase::AwaitingSecret { .. }
            )
        }) {
            self.cancel_script();
        }
        if let Some(run) = self.script.as_mut() {
            run.dismissed = true;
        }
    }

    /// The session ended: a script still waiting stops at its step.
    pub fn session_ended(&mut self) {
        if let Some(run) = self.script.as_mut() {
            match run.phase {
                Phase::Running { at } | Phase::AwaitingSecret { at } => {
                    run.phase = Phase::Failed {
                        at,
                        reason: ScriptFailure::SessionEnded,
                    };
                }
                Phase::Armed | Phase::WaitingForVault => {
                    run.phase = Phase::Failed {
                        at: 0,
                        reason: ScriptFailure::SessionEnded,
                    };
                }
                _ => {}
            }
        }
        self.generation += 1;
    }

    /// A step timer ran out: the step it belongs to fails if it is still waiting.
    pub fn timer_fired(&mut self, generation: u64) {
        if generation != self.generation {
            return;
        }
        if let Some(run) = self.script.as_mut()
            && let Phase::Running { at } | Phase::AwaitingSecret { at } = run.phase
        {
            let secs = run.steps[at].timeout_secs();
            run.phase = Phase::Failed {
                at,
                reason: ScriptFailure::TimedOut { secs },
            };
            self.generation += 1;
        }
    }

    /// The window's answer to [`Effect::NeedSecret`]: the password, or `None` when the
    /// vault could not hand it over.
    pub fn secret_arrived(
        &mut self,
        step: usize,
        secret: Option<SecretString>,
        now: Instant,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(run) = self.script.as_mut() else {
            return effects;
        };
        if run.phase != (Phase::AwaitingSecret { at: step }) {
            return effects;
        }
        match secret.filter(|secret| !secret.is_empty()) {
            Some(secret) => {
                // Masked before it is written: the echo may come back in the same read.
                self.mask.add(&secret);
                effects.push(Effect::Write {
                    text: SecretString::new(format!("{}\r", secret.expose())),
                    secret: true,
                });
                drop(secret);
                self.advance(step, &mut effects, now);
            }
            None => {
                run.phase = Phase::Failed {
                    at: step,
                    reason: ScriptFailure::SecretUnavailable,
                };
                self.generation += 1;
            }
        }
        effects
    }

    /// Reads one chunk of the session's output. `alternate` says whether a
    /// full-screen program has the screen after it.
    pub fn output(&mut self, bytes: &[u8], alternate: bool, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(lines) = self.lines.as_mut() else {
            return effects;
        };
        let update = lines.feed(bytes);
        if !self.triggers.is_empty() && !update.completed.is_empty() {
            self.match_triggers(&update.completed, alternate, now, &mut effects);
        }
        if update.current_changed || !update.completed.is_empty() {
            self.check_script(&mut effects, now);
        }
        effects
    }

    /// Where the script is, for the pane's strip; `None` when there is none to show.
    #[must_use]
    pub fn script_status(&self) -> Option<ScriptStatus> {
        let run = self.script.as_ref()?;
        if run.dismissed {
            return None;
        }
        let total = run.steps.len();
        Some(match run.phase {
            Phase::Armed => return None,
            Phase::WaitingForVault => ScriptStatus::WaitingForVault { total },
            Phase::Running { at } | Phase::AwaitingSecret { at } => ScriptStatus::Running {
                step: at + 1,
                total,
                expect: run.steps[at].expect().to_owned(),
            },
            Phase::Finished => ScriptStatus::Finished { total },
            Phase::Failed { at, reason } => ScriptStatus::Failed {
                step: at + 1,
                total,
                reason,
            },
            Phase::Skipped(why) => ScriptStatus::Skipped(why),
            Phase::Cancelled => ScriptStatus::Cancelled,
        })
    }

    /// Where the script is, dismissed or not, for the tests.
    #[cfg(test)]
    #[must_use]
    pub fn script_status_for_test(&self) -> Option<ScriptStatus> {
        let run = self.script.as_ref()?;
        let total = run.steps.len();
        Some(match run.phase {
            Phase::Armed => return None,
            Phase::WaitingForVault => ScriptStatus::WaitingForVault { total },
            Phase::Running { at } | Phase::AwaitingSecret { at } => ScriptStatus::Running {
                step: at + 1,
                total,
                expect: run.steps[at].expect().to_owned(),
            },
            Phase::Finished => ScriptStatus::Finished { total },
            Phase::Failed { at, reason } => ScriptStatus::Failed {
                step: at + 1,
                total,
                reason,
            },
            Phase::Skipped(why) => ScriptStatus::Skipped(why),
            Phase::Cancelled => ScriptStatus::Cancelled,
        })
    }

    /// Keeps the output lines while something watches them, and drops them otherwise.
    fn keep_lines(&mut self) {
        let script_waiting = self.script.as_ref().is_some_and(|run| {
            matches!(
                run.phase,
                Phase::Armed
                    | Phase::WaitingForVault
                    | Phase::Running { .. }
                    | Phase::AwaitingSecret { .. }
            )
        });
        if script_waiting || !self.triggers.is_empty() {
            if self.lines.is_none() {
                self.lines = Some(OutputLines::new());
            }
        } else {
            self.lines = None;
        }
    }

    fn begin_step(&mut self, at: usize, effects: &mut Vec<Effect>) {
        let Some(run) = self.script.as_mut() else {
            return;
        };
        self.generation += 1;
        if run.matchers[at].is_none() {
            run.phase = Phase::Failed {
                at,
                reason: ScriptFailure::BadPattern,
            };
            return;
        }
        run.phase = Phase::Running { at };
        effects.push(Effect::Timer {
            generation: self.generation,
            after: Duration::from_secs(u64::from(run.steps[at].timeout_secs())),
        });
    }

    fn advance(&mut self, at: usize, effects: &mut Vec<Effect>, now: Instant) {
        let Some(run) = self.script.as_mut() else {
            return;
        };
        let next = at + 1;
        if next >= run.steps.len() {
            run.phase = Phase::Finished;
            self.generation += 1;
            self.keep_lines();
            return;
        }
        self.begin_step(next, effects);
        // What was matched was cleared; the next step waits for new output.
        let _ = now;
    }

    fn check_script(&mut self, effects: &mut Vec<Effect>, now: Instant) {
        let (at, send) = {
            let (Some(run), Some(lines)) = (self.script.as_mut(), self.lines.as_mut()) else {
                return;
            };
            let Phase::Running { at } = run.phase else {
                return;
            };
            let Some(matcher) = run.matchers[at].as_ref() else {
                return;
            };
            if !matcher.matches(&lines.tail(SCRIPT_TAIL_LINES)) {
                return;
            }
            // The text that answered this step must not answer the next one.
            lines.clear();
            (at, run.steps[at].send().clone())
        };
        match send {
            SendText::Text { text } => {
                effects.push(Effect::Write {
                    text: SecretString::new(format!("{text}\r")),
                    secret: false,
                });
                self.advance(at, effects, now);
            }
            SendText::VaultSecret { credential_id } => {
                if let Some(run) = self.script.as_mut() {
                    run.phase = Phase::AwaitingSecret { at };
                }
                effects.push(Effect::NeedSecret {
                    step: at,
                    credential: credential_id,
                });
            }
        }
    }

    fn match_triggers(
        &mut self,
        completed: &[String],
        alternate: bool,
        now: Instant,
        effects: &mut Vec<Effect>,
    ) {
        let mut fired = Vec::new();
        for line in completed {
            // The echo of what a trigger sent is that trigger's own text coming back:
            // matching it would answer the answer.
            if let Some((sent, until)) = self.echo.as_ref() {
                if now > *until {
                    self.echo = None;
                } else if line.contains(sent.as_str()) {
                    self.echo = None;
                    continue;
                }
            }
            for live in &mut self.triggers {
                if !live.trigger.enabled() {
                    continue;
                }
                let Some(matcher) = live.matcher.as_ref() else {
                    continue;
                };
                if matcher.matches(line).next().is_none() {
                    continue;
                }
                match live.trigger.action() {
                    TriggerAction::Highlight { .. } => {
                        // Painted by the terminal; counted where it is painted.
                        if !alternate {
                            fired.push(live.trigger.id());
                        }
                    }
                    action => {
                        if matches!(action, TriggerAction::Send { .. }) && alternate {
                            continue;
                        }
                        let interval =
                            Duration::from_millis(u64::from(live.trigger.min_interval_ms()));
                        if live
                            .last
                            .is_some_and(|last| now.saturating_duration_since(last) < interval)
                        {
                            continue;
                        }
                        live.last = Some(now);
                        fired.push(live.trigger.id());
                        match action {
                            TriggerAction::Notify => {
                                let shown =
                                    String::from_utf8_lossy(&self.mask.redact(line.as_bytes()))
                                        .chars()
                                        .take(NOTICE_LINE_CHARS)
                                        .collect();
                                effects.push(Effect::Notify {
                                    name: live.trigger.name().to_owned(),
                                    line: shown,
                                });
                            }
                            TriggerAction::Send { text } => {
                                effects.push(Effect::Write {
                                    text: SecretString::new(format!("{text}\r")),
                                    secret: false,
                                });
                                let echoed = text.trim();
                                if !echoed.is_empty() {
                                    self.echo = Some((echoed.to_owned(), now + ECHO_WINDOW));
                                }
                            }
                            TriggerAction::Highlight { .. } => {}
                        }
                    }
                }
            }
        }
        if !fired.is_empty() {
            effects.push(Effect::Fired(fired));
        }
    }
}

// ---------------------------------------------------------------------------
// The step and trigger forms (R3)
// ---------------------------------------------------------------------------

/// What a step or trigger form holds, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepForm {
    /// The text to wait for.
    pub expect: String,
    /// Whether it is a regular expression.
    pub regex: bool,
    /// Whether the answer is a vault password rather than typed text.
    pub vault: bool,
    /// The text to send.
    pub text: String,
    /// The vault credential whose password is sent.
    pub credential: Option<CredentialId>,
    /// The timeout, in seconds, as typed.
    pub timeout: String,
}

/// Which part of a form a problem is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormSpot {
    /// The step's text to wait for, or the trigger's pattern.
    Pattern,
    /// The text to send.
    Send,
    /// The vault credential.
    Credential,
    /// The step's timeout or the trigger's interval.
    Number,
    /// The trigger's name.
    Name,
}

/// Why a form could not be saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormProblem {
    /// The domain refused it.
    Refused(FormSpot, AutomationProblem),
    /// A number field holds no number.
    NotANumber,
    /// No vault credential was chosen.
    NoCredential,
    /// The regular expression does not compile; the engine's words.
    BadPattern(String),
}

impl FormProblem {
    /// Which part of the form to point at.
    #[must_use]
    pub fn spot(&self) -> FormSpot {
        match self {
            Self::Refused(spot, _) => *spot,
            Self::NotANumber => FormSpot::Number,
            Self::NoCredential => FormSpot::Credential,
            Self::BadPattern(_) => FormSpot::Pattern,
        }
    }
}

/// Checks a pattern the way the terminal compiles it.
fn check_pattern(pattern: &str) -> Result<(), FormProblem> {
    UserHighlight::new(pattern, TriggerColor::Red)
        .map(|_| ())
        .map_err(|error| FormProblem::BadPattern(error.to_string()))
}

impl StepForm {
    /// The form of a saved step.
    #[must_use]
    pub fn of(step: &LoginStep) -> Self {
        let (vault, text, credential) = match step.send() {
            SendText::Text { text } => (false, text.clone(), None),
            SendText::VaultSecret { credential_id } => (true, String::new(), Some(*credential_id)),
        };
        Self {
            expect: step.expect().to_owned(),
            regex: step.expect_regex(),
            vault,
            text,
            credential,
            timeout: step.timeout_secs().to_string(),
        }
    }

    /// An empty form, with the default timeout.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            timeout: shellune_core::DEFAULT_LOGIN_STEP_TIMEOUT_SECS.to_string(),
            ..Self::default()
        }
    }

    /// The step the form describes.
    ///
    /// # Errors
    ///
    /// Returns the first problem, with the part of the form it is about.
    pub fn build(&self) -> Result<LoginStep, FormProblem> {
        let timeout = self.timeout.trim();
        let timeout: u16 = if timeout.is_empty() {
            shellune_core::DEFAULT_LOGIN_STEP_TIMEOUT_SECS
        } else {
            timeout.parse().map_err(|_| FormProblem::NotANumber)?
        };
        let send = if self.vault {
            SendText::VaultSecret {
                credential_id: self.credential.ok_or(FormProblem::NoCredential)?,
            }
        } else {
            SendText::Text {
                text: self.text.clone(),
            }
        };
        let step = LoginStep::new(self.expect.clone(), send, timeout).map_err(|problem| {
            let spot = match problem {
                AutomationProblem::SendTooLong { .. } => FormSpot::Send,
                AutomationProblem::TimeoutOutOfRange { .. } => FormSpot::Number,
                _ => FormSpot::Pattern,
            };
            FormProblem::Refused(spot, problem)
        })?;
        if self.regex {
            check_pattern(&self.expect)?;
        }
        Ok(step.with_regex(self.regex))
    }
}

/// What a trigger does, as the form chooses it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionChoice {
    /// Paint the match.
    #[default]
    Highlight,
    /// Show a desktop notification.
    Notify,
    /// Send text.
    Send,
}

impl ActionChoice {
    /// Every choice, in the order the form draws them.
    pub const ALL: [Self; 3] = [Self::Highlight, Self::Notify, Self::Send];

    /// The selector suffix of the choice.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Highlight => "highlight",
            Self::Notify => "notify",
            Self::Send => "send",
        }
    }

    /// The choice an action is.
    #[must_use]
    pub fn of(action: &TriggerAction) -> Self {
        match action {
            TriggerAction::Highlight { .. } => Self::Highlight,
            TriggerAction::Notify => Self::Notify,
            TriggerAction::Send { .. } => Self::Send,
        }
    }
}

/// A trigger form, as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerForm {
    /// The trigger being edited, whose count moves to the edited record.
    pub id: Option<TriggerId>,
    /// Whether it fires; kept from the saved trigger.
    pub enabled: bool,
    /// The name.
    pub name: String,
    /// The regular expression.
    pub pattern: String,
    /// What it does.
    pub action: ActionChoice,
    /// The highlight colour.
    pub color: TriggerColor,
    /// The text a sending trigger sends.
    pub text: String,
    /// The shortest interval, in milliseconds, as typed.
    pub interval: String,
}

impl Default for TriggerForm {
    fn default() -> Self {
        Self {
            id: None,
            enabled: true,
            name: String::new(),
            pattern: String::new(),
            action: ActionChoice::Highlight,
            color: TriggerColor::Red,
            text: String::new(),
            interval: shellune_core::DEFAULT_TRIGGER_MIN_INTERVAL_MS.to_string(),
        }
    }
}

impl TriggerForm {
    /// The form of a saved trigger.
    #[must_use]
    pub fn of(trigger: &Trigger) -> Self {
        let (color, text) = match trigger.action() {
            TriggerAction::Highlight { color } => (*color, String::new()),
            TriggerAction::Notify => (TriggerColor::Red, String::new()),
            TriggerAction::Send { text } => (TriggerColor::Red, text.clone()),
        };
        Self {
            id: Some(trigger.id()),
            enabled: trigger.enabled(),
            name: trigger.name().to_owned(),
            pattern: trigger.pattern().to_owned(),
            action: ActionChoice::of(trigger.action()),
            color,
            text,
            interval: trigger.min_interval_ms().to_string(),
        }
    }

    /// The trigger the form describes. The interval is clamped to what the record
    /// allows.
    ///
    /// # Errors
    ///
    /// Returns the first problem, with the part of the form it is about.
    pub fn build(&self) -> Result<Trigger, FormProblem> {
        let interval = self.interval.trim();
        let interval: u32 = if interval.is_empty() {
            shellune_core::DEFAULT_TRIGGER_MIN_INTERVAL_MS
        } else {
            interval.parse().map_err(|_| FormProblem::NotANumber)?
        };
        let action = match self.action {
            ActionChoice::Highlight => TriggerAction::Highlight { color: self.color },
            ActionChoice::Notify => TriggerAction::Notify,
            ActionChoice::Send => TriggerAction::Send {
                text: self.text.clone(),
            },
        };
        let mut trigger =
            Trigger::new(self.name.clone(), self.pattern.clone(), action).map_err(|problem| {
                let spot = match problem {
                    AutomationProblem::EmptyTriggerName
                    | AutomationProblem::TriggerNameTooLong { .. } => FormSpot::Name,
                    AutomationProblem::SendTooLong { .. } => FormSpot::Send,
                    _ => FormSpot::Pattern,
                };
                FormProblem::Refused(spot, problem)
            })?;
        check_pattern(&self.pattern)?;
        if self.action == ActionChoice::Send && self.text.trim().is_empty() {
            return Err(FormProblem::Refused(
                FormSpot::Send,
                AutomationProblem::SendTooLong { max: 0 },
            ));
        }
        trigger.set_min_interval_ms(interval);
        trigger.set_enabled(self.enabled);
        // The record takes a fresh identity; the window moves the count of the
        // trigger this form edited (`self.id`) onto it.
        Ok(trigger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> SendText {
        SendText::Text { text: text.into() }
    }

    fn writes(effects: &[Effect]) -> Vec<(String, bool)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Write { text, secret } => Some((text.expose().to_owned(), *secret)),
                _ => None,
            })
            .collect()
    }

    fn secret_step(credential: CredentialId) -> LoginStep {
        LoginStep::new(
            "Password:",
            SendText::VaultSecret {
                credential_id: credential,
            },
            10,
        )
        .expect("step")
    }

    #[test]
    fn a_script_answers_each_prompt_once_and_a_password_is_masked_first() {
        let credential = CredentialId::new();
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![
            LoginStep::new("login:", text("admin"), 5).expect("step"),
            secret_step(credential),
        ]);
        let now = Instant::now();
        // A prompt that arrived before the start is answered by the start.
        assert!(auto.output(b"Welcome\r\nlogin: ", false, now).is_empty());
        let effects = auto.start_script(now);
        assert_eq!(writes(&effects), vec![("admin\r".to_owned(), false)]);
        assert!(matches!(
            auto.script_status(),
            Some(ScriptStatus::Running {
                step: 2,
                total: 2,
                ..
            })
        ));
        // The echo of the login prompt does not answer the password step.
        assert!(writes(&auto.output(b"admin\r\n", false, now)).is_empty());
        let effects = auto.output(b"Password: ", false, now);
        let asked = effects.iter().find_map(|effect| match effect {
            Effect::NeedSecret { step, credential } => Some((*step, *credential)),
            _ => None,
        });
        assert_eq!(asked, Some((1, credential)));
        let effects = auto.secret_arrived(1, Some(SecretString::new("hunter2")), now);
        assert_eq!(writes(&effects), vec![("hunter2\r".to_owned(), true)]);
        assert_eq!(auto.mask().len(), 1);
        assert_eq!(auto.mask().redact(b"echo hunter2"), b"echo ******".to_vec());
        assert_eq!(
            auto.script_status(),
            Some(ScriptStatus::Finished { total: 2 })
        );
        // Nothing more is sent for a prompt that comes again.
        assert!(writes(&auto.output(b"\r\nPassword: ", false, now)).is_empty());
    }

    #[test]
    fn a_step_that_times_out_fails_and_the_next_one_is_never_sent() {
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![
            LoginStep::new("never", text("one"), 3).expect("step"),
            LoginStep::new("$", text("two"), 3).expect("step"),
        ]);
        let now = Instant::now();
        let effects = auto.start_script(now);
        let generation = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Timer { generation, after } => {
                    assert_eq!(*after, Duration::from_secs(3));
                    Some(*generation)
                }
                _ => None,
            })
            .expect("a timer for the step");
        // A stale timer does nothing.
        auto.timer_fired(generation.wrapping_sub(1));
        assert!(matches!(
            auto.script_status(),
            Some(ScriptStatus::Running { step: 1, .. })
        ));
        auto.timer_fired(generation);
        assert_eq!(
            auto.script_status(),
            Some(ScriptStatus::Failed {
                step: 1,
                total: 2,
                reason: ScriptFailure::TimedOut { secs: 3 }
            })
        );
        assert!(writes(&auto.output(b"never $ ", false, now)).is_empty());
    }

    #[test]
    fn a_session_that_ends_or_a_cancel_stops_the_script() {
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![LoginStep::new("x", text("y"), 3).expect("step")]);
        let now = Instant::now();
        auto.start_script(now);
        auto.session_ended();
        assert!(matches!(
            auto.script_status(),
            Some(ScriptStatus::Failed {
                reason: ScriptFailure::SessionEnded,
                ..
            })
        ));
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![LoginStep::new("x", text("y"), 3).expect("step")]);
        auto.start_script(now);
        auto.cancel_script();
        assert_eq!(auto.script_status(), Some(ScriptStatus::Cancelled));
        assert!(writes(&auto.output(b"x", false, now)).is_empty());
    }

    #[test]
    fn a_skipped_script_sends_nothing_and_a_missing_password_fails_its_step() {
        let credential = CredentialId::new();
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![secret_step(credential)]);
        auto.wait_for_vault();
        assert_eq!(
            auto.script_status(),
            Some(ScriptStatus::WaitingForVault { total: 1 })
        );
        auto.skip_script(ScriptSkip::VaultLocked);
        let now = Instant::now();
        assert!(auto.start_script(now).is_empty());
        assert!(auto.output(b"Password: ", false, now).is_empty());
        assert_eq!(
            auto.script_status(),
            Some(ScriptStatus::Skipped(ScriptSkip::VaultLocked))
        );

        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![secret_step(credential)]);
        auto.start_script(now);
        auto.output(b"Password:", false, now);
        assert!(writes(&auto.secret_arrived(0, None, now)).is_empty());
        assert!(matches!(
            auto.script_status(),
            Some(ScriptStatus::Failed {
                reason: ScriptFailure::SecretUnavailable,
                ..
            })
        ));
        assert!(auto.mask().is_empty());
    }

    #[test]
    fn a_regex_step_matches_a_pattern() {
        let mut auto = PaneAutomation::default();
        auto.arm_script(vec![
            LoginStep::new(r"[Pp]assword:\s*$", text("x"), 3)
                .expect("step")
                .with_regex(true),
        ]);
        let now = Instant::now();
        auto.start_script(now);
        assert_eq!(
            writes(&auto.output(b"password: ", false, now)),
            vec![("x\r".to_owned(), false)]
        );
    }

    fn send_trigger(pattern: &str, answer: &str) -> Trigger {
        Trigger::new(
            "answer",
            pattern,
            TriggerAction::Send {
                text: answer.into(),
            },
        )
        .expect("trigger")
    }

    #[test]
    fn a_sending_trigger_is_held_to_its_interval_and_skips_its_own_echo() {
        let mut auto = PaneAutomation::default();
        auto.set_triggers(&[send_trigger(r"\(y/n\)", "y")]);
        let start = Instant::now();
        let effects = auto.output(b"Continue? (y/n)\r\n", false, start);
        assert_eq!(writes(&effects), vec![("y\r".to_owned(), false)]);
        // The same output again at once, a thousand times: nothing more is sent.
        let flood = b"Continue? (y/n)\r\n".repeat(1000);
        assert!(writes(&auto.output(&flood, false, start)).is_empty());
        // After the interval it may answer once more.
        let later = start + Duration::from_millis(1_001);
        assert_eq!(writes(&auto.output(&flood, false, later)).len(), 1);
    }

    #[test]
    fn the_echo_of_a_sent_answer_does_not_fire_again() {
        let mut auto = PaneAutomation::default();
        let mut trigger = send_trigger("reboot", "reboot now");
        trigger.set_min_interval_ms(250);
        auto.set_triggers(&[trigger]);
        let start = Instant::now();
        assert_eq!(
            writes(&auto.output(b"please reboot\n", false, start)).len(),
            1
        );
        let later = start + Duration::from_millis(300);
        // The device echoes the answer: not matched.
        assert!(writes(&auto.output(b"reboot now\n", false, later)).is_empty());
        // A real new line is.
        assert_eq!(
            writes(&auto.output(b"please reboot\n", false, later)).len(),
            1
        );
    }

    #[test]
    fn a_sending_trigger_does_not_fire_on_the_alternate_screen_and_fires_once_per_line() {
        let mut auto = PaneAutomation::default();
        let notify = Trigger::new("n", "ERROR", TriggerAction::Notify).expect("trigger");
        auto.set_triggers(&[send_trigger("ERROR", "q"), notify.clone()]);
        let now = Instant::now();
        let effects = auto.output(b"ERROR ERROR ERROR\n", true, now);
        assert!(
            writes(&effects).is_empty(),
            "no send on the alternate screen"
        );
        let notices: Vec<_> = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Notify { .. }))
            .collect();
        assert_eq!(notices.len(), 1, "one line, one notification");
        let fired = effects.iter().find_map(|effect| match effect {
            Effect::Fired(ids) => Some(ids.clone()),
            _ => None,
        });
        assert_eq!(fired, Some(vec![notify.id()]));
    }

    #[test]
    fn a_disabled_trigger_is_silent_and_highlights_are_returned_for_painting() {
        let mut auto = PaneAutomation::default();
        let mut off = send_trigger("x", "y");
        off.set_enabled(false);
        let paint = Trigger::new(
            "errors",
            "ERROR",
            TriggerAction::Highlight {
                color: TriggerColor::Yellow,
            },
        )
        .expect("trigger");
        let highlights = auto.set_triggers(&[off, paint.clone()]);
        assert_eq!(highlights.len(), 1);
        let effects = auto.output(b"x\nERROR here\n", false, Instant::now());
        assert!(writes(&effects).is_empty());
        let fired = effects.iter().find_map(|effect| match effect {
            Effect::Fired(ids) => Some(ids.clone()),
            _ => None,
        });
        assert_eq!(fired, Some(vec![paint.id()]));
    }

    #[test]
    fn nothing_is_read_when_nothing_watches() {
        let mut auto = PaneAutomation::default();
        assert!(auto.output(b"anything\n", false, Instant::now()).is_empty());
        assert!(auto.lines.is_none());
    }

    #[test]
    fn forms_build_records_and_name_the_part_that_is_wrong() {
        let mut step = StepForm::empty();
        assert_eq!(
            step.build().map_err(|problem| problem.spot()),
            Err(FormSpot::Pattern)
        );
        step.expect = "Password:".into();
        step.vault = true;
        assert_eq!(step.build(), Err(FormProblem::NoCredential));
        let credential = CredentialId::new();
        step.credential = Some(credential);
        step.timeout = "abc".into();
        assert_eq!(step.build(), Err(FormProblem::NotANumber));
        step.timeout = "15".into();
        let built = step.build().expect("valid");
        assert_eq!(built.timeout_secs(), 15);
        assert_eq!(built.send().credential_id(), Some(credential));
        assert_eq!(StepForm::of(&built), step);
        step.regex = true;
        step.expect = "(".into();
        assert!(matches!(step.build(), Err(FormProblem::BadPattern(_))));

        let mut form = TriggerForm {
            name: "ask".into(),
            pattern: "(y/n".into(),
            ..TriggerForm::default()
        };
        assert!(matches!(form.build(), Err(FormProblem::BadPattern(_))));
        form.pattern = r"\(y/n\)".into();
        form.action = ActionChoice::Send;
        assert_eq!(
            form.build().map_err(|problem| problem.spot()),
            Err(FormSpot::Send)
        );
        form.text = "y".into();
        form.interval = "10".into();
        let trigger = form.build().expect("valid");
        assert_eq!(
            trigger.min_interval_ms(),
            shellune_core::MIN_TRIGGER_MIN_INTERVAL_MS
        );
        // An edit says which trigger it replaces.
        let mut edit = TriggerForm::of(&trigger);
        assert_eq!(edit.id, Some(trigger.id()));
        edit.name = "renamed".into();
        let edited = edit.build().expect("valid");
        assert_eq!(edited.name(), "renamed");
        assert_eq!(edited.action(), trigger.action());
    }
}
