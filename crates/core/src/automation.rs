//! Login scripts and output triggers (R3).
//!
//! Both are configuration a terminal session acts on, never a running script: a
//! [`LoginStep`] says what to wait for and what to send once it appears, and a
//! [`Trigger`] says what to do when a finished output line matches a pattern. Nothing
//! here reads output, matches it or sends a byte; the window and the terminal crate do
//! that with these records.
//!
//! A step that has to type a password names the shared vault credential that holds it
//! ([`SendText::VaultSecret`]) instead of carrying it. The stored keys are `text` and
//! `credential_id`, so no record of this module can become a place a password is kept.

use serde::{Deserialize, Serialize};

use crate::ids::CredentialId;

/// The most steps one login script can hold.
pub const MAX_LOGIN_STEPS: usize = 32;
/// The longest text a step can wait for, in characters.
pub const MAX_LOGIN_EXPECT_CHARS: usize = 256;
/// The longest text a step or a trigger can send, in characters.
pub const MAX_AUTOMATION_SEND_CHARS: usize = 1_024;
/// The timeout a step uses when the user does not choose one, in seconds.
pub const DEFAULT_LOGIN_STEP_TIMEOUT_SECS: u16 = 10;
/// The longest a step may wait, in seconds.
pub const MAX_LOGIN_STEP_TIMEOUT_SECS: u16 = 600;
/// The most triggers one list (global or per connection) can hold.
pub const MAX_TRIGGERS: usize = 64;
/// The longest trigger name, in characters.
pub const MAX_TRIGGER_NAME_CHARS: usize = 64;
/// The longest trigger pattern, in characters.
pub const MAX_TRIGGER_PATTERN_CHARS: usize = 512;
/// How often a trigger may fire when the user does not choose, in milliseconds.
pub const DEFAULT_TRIGGER_MIN_INTERVAL_MS: u32 = 1_000;
/// The shortest interval a trigger may fire at, in milliseconds.
///
/// A sending trigger whose own output matches its pattern would otherwise loop as fast
/// as the remote end echoes; the floor keeps that bounded.
pub const MIN_TRIGGER_MIN_INTERVAL_MS: u32 = 250;
/// The longest interval a trigger can be given, in milliseconds (one hour).
pub const MAX_TRIGGER_MIN_INTERVAL_MS: u32 = 3_600_000;

/// Why a login script or a trigger was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AutomationProblem {
    /// A login script has more steps than [`MAX_LOGIN_STEPS`].
    #[error("a login script can hold at most {max} steps")]
    TooManySteps {
        /// The limit that applies.
        max: usize,
    },
    /// A step waits for nothing.
    #[error("step {step} waits for no text")]
    EmptyExpect {
        /// The 1-based step number.
        step: usize,
    },
    /// A step waits for text longer than [`MAX_LOGIN_EXPECT_CHARS`].
    #[error("step {step} waits for text longer than {max} characters")]
    ExpectTooLong {
        /// The 1-based step number.
        step: usize,
        /// The limit that applies.
        max: usize,
    },
    /// Text to send is longer than [`MAX_AUTOMATION_SEND_CHARS`].
    #[error("the text to send is longer than {max} characters")]
    SendTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A step timeout is zero or above [`MAX_LOGIN_STEP_TIMEOUT_SECS`].
    #[error("step {step} has a timeout outside 1-{max} seconds")]
    TimeoutOutOfRange {
        /// The 1-based step number.
        step: usize,
        /// The limit that applies.
        max: u16,
    },
    /// A list holds more triggers than [`MAX_TRIGGERS`].
    #[error("a trigger list can hold at most {max} triggers")]
    TooManyTriggers {
        /// The limit that applies.
        max: usize,
    },
    /// A trigger has no name.
    #[error("a trigger needs a name")]
    EmptyTriggerName,
    /// A trigger name is longer than [`MAX_TRIGGER_NAME_CHARS`].
    #[error("the trigger name is longer than {max} characters")]
    TriggerNameTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A trigger matches nothing.
    #[error("a trigger needs a pattern")]
    EmptyPattern,
    /// A trigger pattern is longer than [`MAX_TRIGGER_PATTERN_CHARS`].
    #[error("the trigger pattern is longer than {max} characters")]
    PatternTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// Two triggers of one list share an identifier.
    #[error("two triggers share the id {id}")]
    DuplicateTrigger {
        /// The repeated identifier.
        id: TriggerId,
    },
}

/// What a login step sends once its text appears.
///
/// The stored keys are `kind`, `text` and `credential_id`; a password is never one of
/// them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SendText {
    /// Ordinary text, sent as typed.
    Text {
        /// The text to send. A carriage return is added when it is sent.
        text: String,
    },
    /// The password of a shared vault credential, read at the moment it is sent.
    VaultSecret {
        /// The credential whose password is sent.
        credential_id: CredentialId,
    },
}

impl SendText {
    /// The vault credential this answer reads, when it reads one.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        match self {
            Self::Text { .. } => None,
            Self::VaultSecret { credential_id } => Some(*credential_id),
        }
    }

    /// Whether the sent value is a secret that must be hidden from logs and echoes.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        matches!(self, Self::VaultSecret { .. })
    }
}

/// One step of a login script: wait for text, then send an answer (R3).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "LoginStepWire")]
pub struct LoginStep {
    expect: String,
    /// Whether [`Self::expect`] is a regular expression rather than literal text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expect_regex: bool,
    send: SendText,
    timeout_secs: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginStepWire {
    expect: String,
    #[serde(default)]
    expect_regex: bool,
    send: SendText,
    #[serde(default = "default_timeout")]
    timeout_secs: u16,
}

const fn default_timeout() -> u16 {
    DEFAULT_LOGIN_STEP_TIMEOUT_SECS
}

impl TryFrom<LoginStepWire> for LoginStep {
    type Error = AutomationProblem;

    fn try_from(wire: LoginStepWire) -> Result<Self, Self::Error> {
        let step = Self {
            expect: wire.expect,
            expect_regex: wire.expect_regex,
            send: wire.send,
            timeout_secs: wire.timeout_secs,
        };
        step.check(1)?;
        Ok(step)
    }
}

impl LoginStep {
    /// A step that waits for literal text and sends an answer.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] when the text is blank or too long, the answer is
    /// too long or the timeout is outside `1..=600` seconds.
    pub fn new(
        expect: impl Into<String>,
        send: SendText,
        timeout_secs: u16,
    ) -> Result<Self, AutomationProblem> {
        let step = Self {
            expect: expect.into(),
            expect_regex: false,
            send,
            timeout_secs,
        };
        step.check(1)?;
        Ok(step)
    }

    /// The same step, matching its text as a regular expression.
    #[must_use]
    pub fn with_regex(mut self, regex: bool) -> Self {
        self.expect_regex = regex;
        self
    }

    /// The text the step waits for.
    #[must_use]
    pub fn expect(&self) -> &str {
        &self.expect
    }

    /// Whether the text is a regular expression.
    #[must_use]
    pub fn expect_regex(&self) -> bool {
        self.expect_regex
    }

    /// What the step sends.
    #[must_use]
    pub fn send(&self) -> &SendText {
        &self.send
    }

    /// How long the step waits before the script fails, in seconds.
    #[must_use]
    pub fn timeout_secs(&self) -> u16 {
        self.timeout_secs
    }

    fn check(&self, step: usize) -> Result<(), AutomationProblem> {
        if self.expect.trim().is_empty() {
            return Err(AutomationProblem::EmptyExpect { step });
        }
        if self.expect.chars().count() > MAX_LOGIN_EXPECT_CHARS {
            return Err(AutomationProblem::ExpectTooLong {
                step,
                max: MAX_LOGIN_EXPECT_CHARS,
            });
        }
        if let SendText::Text { text } = &self.send
            && text.chars().count() > MAX_AUTOMATION_SEND_CHARS
        {
            return Err(AutomationProblem::SendTooLong {
                max: MAX_AUTOMATION_SEND_CHARS,
            });
        }
        if self.timeout_secs == 0 || self.timeout_secs > MAX_LOGIN_STEP_TIMEOUT_SECS {
            return Err(AutomationProblem::TimeoutOutOfRange {
                step,
                max: MAX_LOGIN_STEP_TIMEOUT_SECS,
            });
        }
        Ok(())
    }
}

/// Checks a whole login script.
///
/// # Errors
///
/// Returns the first problem, naming the step it is in.
pub fn check_login_script(steps: &[LoginStep]) -> Result<(), AutomationProblem> {
    if steps.len() > MAX_LOGIN_STEPS {
        return Err(AutomationProblem::TooManySteps {
            max: MAX_LOGIN_STEPS,
        });
    }
    for (index, step) in steps.iter().enumerate() {
        step.check(index + 1)?;
    }
    Ok(())
}

/// Identifies one trigger, so enabling, editing and counting reach the same record.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TriggerId(uuid::Uuid);

impl TriggerId {
    /// Creates a fresh random identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }

    /// Wraps an identifier that was persisted earlier.
    #[must_use]
    pub fn from_uuid(uuid: uuid::Uuid) -> Self {
        Self(uuid)
    }

    /// The underlying value.
    #[must_use]
    pub fn as_uuid(self) -> uuid::Uuid {
        self.0
    }
}

impl Default for TriggerId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for TriggerId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::fmt::Debug for TriggerId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "TriggerId({})", self.0)
    }
}

/// The colour a highlighting trigger paints its match with.
///
/// Named colours rather than raw values, so the theme decides the exact shade and a
/// highlight stays readable in light and dark palettes.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TriggerColor {
    /// Red, for failures.
    #[default]
    Red,
    /// Yellow, for warnings.
    Yellow,
    /// Green, for successes.
    Green,
    /// Blue, for information.
    Blue,
    /// Magenta.
    Magenta,
    /// Cyan.
    Cyan,
}

impl TriggerColor {
    /// Every colour, in the order a chooser shows them.
    pub const ALL: [Self; 6] = [
        Self::Red,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Magenta,
        Self::Cyan,
    ];
}

/// What a trigger does when a finished line matches.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerAction {
    /// Paint the matched text.
    Highlight {
        /// The colour of the highlight.
        #[serde(default)]
        color: TriggerColor,
    },
    /// Show a desktop notification naming the trigger.
    Notify,
    /// Send text to the session. Never fires on the alternate screen.
    Send {
        /// The text to send; a carriage return is added when it is sent.
        text: String,
    },
}

/// A pattern watched in a session's output and what to do when it appears (R3).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "TriggerWire")]
pub struct Trigger {
    id: TriggerId,
    name: String,
    /// A regular expression, compiled by the terminal layer that matches it.
    pattern: String,
    action: TriggerAction,
    /// Off triggers are kept but never fire. Stored only when off.
    #[serde(default = "enabled_default", skip_serializing_if = "is_enabled")]
    enabled: bool,
    /// The shortest time between two firings, in milliseconds.
    #[serde(
        default = "interval_default",
        skip_serializing_if = "interval_is_default"
    )]
    min_interval_ms: u32,
}

const fn enabled_default() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_enabled(enabled: &bool) -> bool {
    *enabled
}

const fn interval_default() -> u32 {
    DEFAULT_TRIGGER_MIN_INTERVAL_MS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn interval_is_default(interval: &u32) -> bool {
    *interval == DEFAULT_TRIGGER_MIN_INTERVAL_MS
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerWire {
    id: TriggerId,
    name: String,
    pattern: String,
    action: TriggerAction,
    #[serde(default = "enabled_default")]
    enabled: bool,
    #[serde(default = "interval_default")]
    min_interval_ms: u32,
}

impl TryFrom<TriggerWire> for Trigger {
    type Error = AutomationProblem;

    fn try_from(wire: TriggerWire) -> Result<Self, Self::Error> {
        let mut trigger = Self::new(wire.name, wire.pattern, wire.action)?;
        trigger.id = wire.id;
        trigger.enabled = wire.enabled;
        trigger.set_min_interval_ms(wire.min_interval_ms);
        Ok(trigger)
    }
}

impl Trigger {
    /// An enabled trigger with a fresh id and the default interval.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for a blank or too long name or pattern, or a
    /// sending action whose text is too long.
    pub fn new(
        name: impl Into<String>,
        pattern: impl Into<String>,
        action: TriggerAction,
    ) -> Result<Self, AutomationProblem> {
        let name = name.into().trim().to_owned();
        let pattern = pattern.into();
        if name.is_empty() {
            return Err(AutomationProblem::EmptyTriggerName);
        }
        if name.chars().count() > MAX_TRIGGER_NAME_CHARS {
            return Err(AutomationProblem::TriggerNameTooLong {
                max: MAX_TRIGGER_NAME_CHARS,
            });
        }
        if pattern.is_empty() {
            return Err(AutomationProblem::EmptyPattern);
        }
        if pattern.chars().count() > MAX_TRIGGER_PATTERN_CHARS {
            return Err(AutomationProblem::PatternTooLong {
                max: MAX_TRIGGER_PATTERN_CHARS,
            });
        }
        if let TriggerAction::Send { text } = &action
            && text.chars().count() > MAX_AUTOMATION_SEND_CHARS
        {
            return Err(AutomationProblem::SendTooLong {
                max: MAX_AUTOMATION_SEND_CHARS,
            });
        }
        Ok(Self {
            id: TriggerId::new(),
            name,
            pattern,
            action,
            enabled: true,
            min_interval_ms: DEFAULT_TRIGGER_MIN_INTERVAL_MS,
        })
    }

    /// The identifier the list and the counters use.
    #[must_use]
    pub fn id(&self) -> TriggerId {
        self.id
    }

    /// The name shown in the list and in a notification.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The regular expression matched against finished output lines.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// What the trigger does.
    #[must_use]
    pub fn action(&self) -> &TriggerAction {
        &self.action
    }

    /// Whether the trigger fires.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The shortest time between two firings, in milliseconds.
    #[must_use]
    pub fn min_interval_ms(&self) -> u32 {
        self.min_interval_ms
    }

    /// Turns the trigger on or off.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Sets the shortest interval, clamped to `250..=3_600_000` milliseconds.
    pub fn set_min_interval_ms(&mut self, interval: u32) {
        self.min_interval_ms =
            interval.clamp(MIN_TRIGGER_MIN_INTERVAL_MS, MAX_TRIGGER_MIN_INTERVAL_MS);
    }
}

/// Checks a whole trigger list.
///
/// # Errors
///
/// Returns [`AutomationProblem::TooManyTriggers`] or
/// [`AutomationProblem::DuplicateTrigger`].
pub fn check_triggers(triggers: &[Trigger]) -> Result<(), AutomationProblem> {
    if triggers.len() > MAX_TRIGGERS {
        return Err(AutomationProblem::TooManyTriggers { max: MAX_TRIGGERS });
    }
    let mut seen = std::collections::HashSet::new();
    for trigger in triggers {
        if !seen.insert(trigger.id) {
            return Err(AutomationProblem::DuplicateTrigger { id: trigger.id });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_step_round_trips_and_names_a_vault_credential_not_a_password() {
        let credential = CredentialId::new();
        let step = LoginStep::new(
            "Password:",
            SendText::VaultSecret {
                credential_id: credential,
            },
            10,
        )
        .expect("valid");
        let text = serde_json::to_string(&step).expect("encodes");
        assert!(text.contains("\"kind\":\"vault_secret\""), "{text}");
        assert!(text.contains("credential_id"), "{text}");
        for key in ["\"password\"", "\"secret\"", "\"token\"", "\"credential\""] {
            assert!(!text.contains(key), "{key} in {text}");
        }
        let back: LoginStep = serde_json::from_str(&text).expect("decodes");
        assert_eq!(back, step);
        assert_eq!(back.send().credential_id(), Some(credential));
        assert!(back.send().is_secret());
    }

    #[test]
    fn an_unusable_step_is_refused_with_its_step_number() {
        let text = SendText::Text {
            text: "root".into(),
        };
        assert_eq!(
            LoginStep::new(" ", text.clone(), 5),
            Err(AutomationProblem::EmptyExpect { step: 1 })
        );
        assert!(matches!(
            LoginStep::new("login:", text.clone(), 0),
            Err(AutomationProblem::TimeoutOutOfRange { .. })
        ));
        let good = LoginStep::new("login:", text, 5).expect("valid");
        let script = vec![good; MAX_LOGIN_STEPS + 1];
        assert_eq!(
            check_login_script(&script),
            Err(AutomationProblem::TooManySteps {
                max: MAX_LOGIN_STEPS
            })
        );
        assert!(
            serde_json::from_str::<LoginStep>(
                r#"{"expect":"x","send":{"kind":"text","text":"a"},"timeout_secs":0}"#
            )
            .is_err()
        );
    }

    #[test]
    fn a_trigger_round_trips_with_defaults_left_out() {
        let trigger = Trigger::new(
            "errors",
            "ERROR",
            TriggerAction::Highlight {
                color: TriggerColor::Red,
            },
        )
        .expect("valid");
        let text = serde_json::to_string(&trigger).expect("encodes");
        assert!(!text.contains("enabled"), "{text}");
        assert!(!text.contains("min_interval_ms"), "{text}");
        let back: Trigger = serde_json::from_str(&text).expect("decodes");
        assert_eq!(back, trigger);
        assert!(back.enabled());
        assert_eq!(back.min_interval_ms(), DEFAULT_TRIGGER_MIN_INTERVAL_MS);
    }

    #[test]
    fn a_trigger_interval_is_clamped_and_a_disabled_trigger_says_so() {
        let mut trigger = Trigger::new("yes", r"\(y/n\)", TriggerAction::Send { text: "y".into() })
            .expect("valid");
        trigger.set_min_interval_ms(1);
        assert_eq!(trigger.min_interval_ms(), MIN_TRIGGER_MIN_INTERVAL_MS);
        trigger.set_enabled(false);
        let text = serde_json::to_string(&trigger).expect("encodes");
        assert!(text.contains("\"enabled\":false"), "{text}");
        let back: Trigger = serde_json::from_str(&text).expect("decodes");
        assert!(!back.enabled());
        assert_eq!(back.min_interval_ms(), MIN_TRIGGER_MIN_INTERVAL_MS);
    }

    #[test]
    fn a_trigger_list_refuses_repeated_ids() {
        let trigger = Trigger::new("n", "x", TriggerAction::Notify).expect("valid");
        assert_eq!(
            check_triggers(&[trigger.clone(), trigger.clone()]),
            Err(AutomationProblem::DuplicateTrigger { id: trigger.id() })
        );
        assert_eq!(
            Trigger::new(" ", "x", TriggerAction::Notify),
            Err(AutomationProblem::EmptyTriggerName)
        );
        assert_eq!(
            Trigger::new("n", "", TriggerAction::Notify),
            Err(AutomationProblem::EmptyPattern)
        );
    }
}
