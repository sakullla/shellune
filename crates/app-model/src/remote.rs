//! The remote connection form: which method, what was typed, and what happened (R3, R4, R6).
//!
//! The form is render-independent, like the host editor: it owns the method choice,
//! the text the user typed and the state of the attempt, and the view only draws
//! what it reports. Two rules matter here:
//!
//! * the secrets exist only in this form and in the [AuthMethod] built from it. They
//!   are never written to a host record, never formatted into a message and are
//!   handed over once, when the attempt starts;
//! * a failure is a value with the reason the transport gave and whether retrying
//!   can help, so the view cannot turn "the server identity changed" into an
//!   invitation to press the button again.

use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::HashMap;

use shellune_core::{
    AgentKind, AuthMethod, AuthMethodKind, ConnectionDefaults, ConnectionPolicy, CredentialId,
    GlobalHostDefaults, GroupBook, HostConfig, HostId, ProxyConfig, SecretString,
    SshSecurityProfile, X11Forwarding, connection_jump_fault_with_groups, resolve_effective_host,
};
use shellune_ssh::{
    AgentForwardStatus, AuthChallenge, ChainEvent, ChainFailure, ChainRequest, ChainSession,
    ConnectError, FileLink, HopAuth, HostKeyPrompt, KnownHostEntry, KnownHostKey, KnownHostKeys,
    NegotiatedSecurity, PtySize, RemoteEvent, RemoteSession, TransferLink, X11Status,
};
use shellune_storage::{HostKey, HostTrust, TrustEntry, TrustError};

use crate::copy::Strings;

/// Which authentication method the form is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodChoice {
    /// Whatever this computer has - agent, usual key files - and an optional password.
    Auto,
    /// A password typed for this attempt.
    Password,
    /// A private key file that needs no passphrase.
    KeyFile,
    /// A private key file together with its passphrase.
    EncryptedKeyFile,
    /// A key the system agent holds.
    Agent,
    /// A key the application vault holds.
    ///
    /// The body is never typed into the form: the window hands the panel a
    /// one-time PEM from the unlocked vault right before the attempt starts, which
    /// is why this variant needs no field of its own.
    ManagedKey,
}

impl MethodChoice {
    /// Every method, in the order the chooser shows them.
    ///
    /// The application key comes last, after the four ways that existed before the
    /// vault (ADR-7): the order a reader met them in stays the order they are in.
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Password,
        Self::KeyFile,
        Self::EncryptedKeyFile,
        Self::Agent,
        Self::ManagedKey,
    ];

    /// Label of the method, in the current language.
    #[must_use]
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::Auto => crate::copy::ux().auth_auto,
            Self::Password => strings.auth_password,
            Self::KeyFile => strings.auth_key,
            Self::EncryptedKeyFile => strings.auth_key_passphrase,
            Self::Agent => strings.auth_agent,
            Self::ManagedKey => {
                crate::copy::security_for(crate::copy::Locale::current()).method_label
            }
        }
    }

    /// The field the method needs, in the words of the form.
    #[must_use]
    pub fn hint(self, strings: &Strings) -> &'static str {
        match self {
            Self::Auto => crate::copy::ux().auth_auto_hint,
            Self::Password => strings.auth_password_hint,
            Self::KeyFile => strings.auth_key_hint,
            Self::EncryptedKeyFile => strings.auth_key_passphrase_hint,
            Self::Agent => strings.auth_agent_hint,
            Self::ManagedKey => {
                crate::copy::security_for(crate::copy::Locale::current()).method_hint
            }
        }
    }

    /// Debug selector of the chooser entry, used by the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Auto => "remote.method.auto",
            Self::Password => "remote.method.password",
            Self::KeyFile => "remote.method.key",
            Self::EncryptedKeyFile => "remote.method.key-passphrase",
            Self::Agent => "remote.method.agent",
            Self::ManagedKey => "remote.method.managed-key",
        }
    }

    /// Whether the method reads a key file path.
    #[must_use]
    pub fn needs_key_path(self) -> bool {
        matches!(self, Self::KeyFile | Self::EncryptedKeyFile)
    }

    /// Whether the method reads a passphrase.
    #[must_use]
    pub fn needs_passphrase(self) -> bool {
        matches!(self, Self::EncryptedKeyFile)
    }

    /// Whether the method reads a password.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn needs_password(self) -> bool {
        matches!(self, Self::Password)
    }

    /// Whether the form shows a password field: required for a password, optional
    /// as the last resort of the automatic method.
    #[must_use]
    pub fn takes_password(self) -> bool {
        matches!(self, Self::Password | Self::Auto)
    }

    /// The choice that stands for a domain method kind.
    #[must_use]
    pub fn from_kind(kind: shellune_core::AuthMethodKind) -> Self {
        match kind {
            shellune_core::AuthMethodKind::Auto => Self::Auto,
            shellune_core::AuthMethodKind::Password => Self::Password,
            shellune_core::AuthMethodKind::KeyFile => Self::KeyFile,
            shellune_core::AuthMethodKind::EncryptedKeyFile => Self::EncryptedKeyFile,
            shellune_core::AuthMethodKind::Agent => Self::Agent,
            shellune_core::AuthMethodKind::ManagedKey => Self::ManagedKey,
        }
    }

    /// The domain method kind this choice stands for.
    #[must_use]
    pub fn kind(self) -> shellune_core::AuthMethodKind {
        match self {
            Self::Auto => shellune_core::AuthMethodKind::Auto,
            Self::Password => shellune_core::AuthMethodKind::Password,
            Self::KeyFile => shellune_core::AuthMethodKind::KeyFile,
            Self::EncryptedKeyFile => shellune_core::AuthMethodKind::EncryptedKeyFile,
            Self::Agent => shellune_core::AuthMethodKind::Agent,
            Self::ManagedKey => shellune_core::AuthMethodKind::ManagedKey,
        }
    }

    /// The method that matches a stored key path, used when a host carries one.
    #[must_use]
    pub fn for_stored_key() -> Self {
        Self::KeyFile
    }
}

/// A server that presented another identity than the one trusted for it.
///
/// Carried beside the failure so the card can show both fingerprints and offer the
/// one honest way forward: drop the old record for exactly this address and port, and
/// connect again so the new identity is shown and accepted (or refused) like a first
/// contact. Nothing is trusted on the user's behalf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityChange {
    /// The address that was dialled (the hop's, in a jump chain).
    pub address: String,
    /// The port that was dialled.
    pub port: u16,
    /// The fingerprint trusted before.
    pub stored: String,
    /// The algorithm of the identity presented now.
    pub algorithm: String,
    /// The fingerprint presented now.
    pub presented: String,
    /// The full OpenSSH public key body presented now.
    pub public_key: String,
}

impl IdentityChange {
    fn of(address: &str, port: u16, error: &ConnectError) -> Option<Self> {
        match error {
            ConnectError::HostKeyChanged { stored, presented } => Some(Self {
                address: address.to_owned(),
                port,
                stored: stored.clone(),
                algorithm: presented.algorithm.clone(),
                presented: presented.fingerprint.clone(),
                public_key: presented.public_key.clone(),
            }),
            _ => None,
        }
    }
}

/// Which side of a proxied connection failed (R5).
///
/// A connection through a proxy fails either at the proxy - reaching it, or signing
/// in to it - or behind it, at the host itself. The card names the side, so the user
/// is sent to the proxy settings or to the host, not to whichever was more recent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailurePhase {
    /// The proxy could not be reached, or would not open the connection to the host.
    Proxy,
    /// The proxy refused the sign-in.
    ProxyAuth,
    /// The proxy carried the connection and the host itself failed.
    Target,
    /// The proxy carried the connection and a jump host behind it failed, before the
    /// host was reached.
    Jump,
}

impl FailurePhase {
    /// The proxy side of a failure, when it happened at the proxy.
    #[must_use]
    pub fn of(error: &ConnectError) -> Option<Self> {
        match error.proxy_stage()? {
            shellune_ssh::ProxyStage::Auth => Some(Self::ProxyAuth),
            shellune_ssh::ProxyStage::Connect { .. } | shellune_ssh::ProxyStage::Refused { .. } => {
                Some(Self::Proxy)
            }
        }
    }

    /// The card's title for this side, in the window's language.
    #[must_use]
    pub fn title(self, locale: crate::copy::Locale) -> &'static str {
        let strings = crate::copy::proxy_for(locale);
        match self {
            Self::Proxy => strings.phase_proxy,
            Self::ProxyAuth => strings.phase_proxy_auth,
            Self::Target => strings.phase_target,
            Self::Jump => strings.phase_jump,
        }
    }

    /// The selector of the card's title for this side, for the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Proxy => "remote.failure.phase.proxy",
            Self::ProxyAuth => "remote.failure.phase.proxy_auth",
            Self::Target => "remote.failure.phase.target",
            Self::Jump => "remote.failure.phase.jump",
        }
    }
}

/// Why the last attempt failed, and whether trying again can help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFailure {
    reason: String,
    next_step: String,
    retryable: bool,
    /// Whether choosing another way to sign in can fix it.
    sign_in: bool,
    /// The changed server identity behind the failure, when that is what it was.
    identity_change: Option<IdentityChange>,
    /// Which side of a proxied connection failed, when there was a proxy (R5).
    phase: Option<FailurePhase>,
}

impl RemoteFailure {
    /// A failure with the reason the transport reported.
    #[must_use]
    pub fn from_error(error: &ConnectError) -> Self {
        Self {
            reason: error.to_string(),
            next_step: error.next_step().to_owned(),
            retryable: error.is_retryable(),
            sign_in: error.is_sign_in(),
            identity_change: None,
            phase: FailurePhase::of(error),
        }
    }

    /// The same failure of a connection that left through a proxy: a failure that is
    /// not the proxy's own happened at the host behind it (R5).
    #[must_use]
    pub fn through_proxy(self, proxied: bool) -> Self {
        self.through_proxy_at(proxied, true)
    }

    /// The same failure of a connection that left through a proxy, where `at_target`
    /// says whether the failing hop was the host itself or a jump host on the way to
    /// it: a jump host behind the proxy is not the host the user is connecting to,
    /// and the card must not send them there (R5).
    #[must_use]
    pub fn through_proxy_at(mut self, proxied: bool, at_target: bool) -> Self {
        if proxied && self.phase.is_none() {
            self.phase = Some(if at_target {
                FailurePhase::Target
            } else {
                FailurePhase::Jump
            });
        }
        self
    }

    /// Which side of a proxied connection failed, when there was a proxy.
    #[must_use]
    pub fn phase(&self) -> Option<FailurePhase> {
        self.phase
    }

    /// A failure of a direct connection to `address:port`, which is how a changed
    /// identity is tied to the record it contradicts.
    #[must_use]
    pub fn from_server_error(address: &str, port: u16, error: &ConnectError) -> Self {
        Self {
            identity_change: IdentityChange::of(address, port, error),
            ..Self::from_error(error)
        }
    }

    /// The changed server identity behind this failure, if that is what it was.
    #[must_use]
    pub fn identity_change(&self) -> Option<&IdentityChange> {
        self.identity_change.as_ref()
    }

    /// A jump-chain failure. The reason is the chain's own text, which names the hop.
    ///
    /// [`ChainFailure::session_failure`] drops that hop: an authentication failure
    /// becomes [`shellune_core::SessionFailure::AuthenticationFailed`], and a disconnect
    /// becomes a remote I/O failure whose host is "the server". The panel keeps the
    /// chain text instead.
    #[must_use]
    pub fn from_chain(failure: &ChainFailure) -> Self {
        let sign_in = matches!(failure, ChainFailure::Hop { error, .. } if error.is_sign_in());
        let (next_step, retryable) = match failure {
            ChainFailure::Hop { error, .. } => (error.next_step().to_owned(), error.is_retryable()),
            ChainFailure::NotDialed { .. } => (
                "Fix the jump chain or the ProxyCommand, then connect again.".to_owned(),
                true,
            ),
            ChainFailure::Cancelled { .. } => {
                ("Connect again to start a new attempt.".to_owned(), true)
            }
            ChainFailure::ProxyNotConfirmed { .. } => (
                "Confirm the command to run it, or remove the ProxyCommand from the host."
                    .to_owned(),
                true,
            ),
        };
        let identity_change = match failure {
            ChainFailure::Hop { hop, error } => IdentityChange::of(&hop.address, hop.port, error),
            _ => None,
        };
        let phase = match failure {
            ChainFailure::Hop { error, .. } => FailurePhase::of(error),
            _ => None,
        };
        Self {
            reason: failure.to_string(),
            next_step,
            retryable,
            sign_in,
            identity_change,
            phase,
        }
    }

    /// A failure the shell itself produced, such as a trust record that could not be
    /// written.
    #[must_use]
    pub fn new(reason: impl Into<String>, next_step: impl Into<String>, retryable: bool) -> Self {
        Self {
            reason: reason.into(),
            next_step: next_step.into(),
            retryable,
            // The shell's own failures name no layer; the form stays, as it always did.
            sign_in: true,
            identity_change: None,
            phase: None,
        }
    }

    /// What went wrong, in the words of the layer that knows.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// What the user can do next.
    #[must_use]
    pub fn next_step(&self) -> &str {
        &self.next_step
    }

    /// Whether another way to sign in could fix it.
    #[must_use]
    pub fn sign_in(&self) -> bool {
        self.sign_in
    }

    /// Whether offering the form again is honest.
    #[must_use]
    pub fn retryable(&self) -> bool {
        self.retryable
    }
}

/// What the user answered when asked to accept the risks of trusted X11 forwarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum X11Answer {
    /// Trusted forwarding, for this connection only.
    Trusted,
    /// Keep forwarding, but with the SECURITY extension limits (`ssh -X`).
    Restricted,
    /// Connect nothing at all; the form stays as it was.
    Cancel,
}

/// Where an attempt currently is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteStatus {
    /// The form is filled in and nothing has been tried.
    Idle,
    /// Waiting for the transport.
    Connecting,
    /// The server identity is unknown and the user has to decide.
    VerifyingHost(HostKeyPrompt),
    /// A ProxyCommand is expanded and will not run until the user confirms it.
    ConfirmingProxy {
        /// The hop the command would reach.
        host_id: HostId,
        /// How that hop is named in the form.
        label: String,
        /// The expanded command. Nothing has been started.
        command: String,
    },
    /// Trusted X11 forwarding is chosen and waitng for the user to accept its risks.
    ///
    /// Nothing has been dialled: a trusted display channel is only asked for after
    /// this question was answered, every time a connection uses it.
    ConfirmingX11 {
        /// The mode that was chosen and needs the answer.
        mode: X11Forwarding,
    },
    /// The server asked for interactive authentication responses (`keyboard-interactive`).
    ChallengingAuth {
        /// Which hop issued the challenge, when connecting through a jump chain.
        host_id: Option<HostId>,
        /// How that hop is named, when present.
        label: Option<String>,
        /// Server-supplied prompts and echo flags.
        challenge: AuthChallenge,
    },
    /// The remote shell is live.
    Live,
    /// The attempt ended, with the reason.
    Failed(RemoteFailure),
}

impl RemoteStatus {
    /// Whether an attempt is in flight.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::ConfirmingProxy { .. } | Self::ConfirmingX11 { .. }
        )
    }

    /// Whether the user is being asked about the server identity, a ProxyCommand,
    /// trusted X11 forwarding, or an interactive authentication challenge.
    #[must_use]
    pub fn is_asking(&self) -> bool {
        matches!(
            self,
            Self::VerifyingHost(_)
                | Self::ConfirmingProxy { .. }
                | Self::ConfirmingX11 { .. }
                | Self::ChallengingAuth { .. }
        )
    }

    /// The open `keyboard-interactive` challenge, when the server is waiting for responses.
    #[must_use]
    pub fn auth_challenge(&self) -> Option<(Option<HostId>, Option<&str>, &AuthChallenge)> {
        match self {
            Self::ChallengingAuth {
                host_id,
                label,
                challenge,
            } => Some((*host_id, label.as_deref(), challenge)),
            _ => None,
        }
    }

    /// The X11 mode waiting for its risk confirmation, when one is.
    #[must_use]
    pub fn x11_question(&self) -> Option<X11Forwarding> {
        match self {
            Self::ConfirmingX11 { mode } => Some(*mode),
            _ => None,
        }
    }

    /// The prompt, when there is one.
    #[must_use]
    pub fn prompt(&self) -> Option<&HostKeyPrompt> {
        match self {
            Self::VerifyingHost(prompt) => Some(prompt),
            _ => None,
        }
    }

    /// The ProxyCommand waiting for a yes or a no.
    #[must_use]
    pub fn proxy_question(&self) -> Option<(HostId, &str, &str)> {
        match self {
            Self::ConfirmingProxy {
                host_id,
                label,
                command,
            } => Some((*host_id, label.as_str(), command.as_str())),
            _ => None,
        }
    }

    /// The failure, when the attempt ended badly.
    #[must_use]
    pub fn failure(&self) -> Option<&RemoteFailure> {
        match self {
            Self::Failed(failure) => Some(failure),
            _ => None,
        }
    }
}

/// Everything the remote connection panel holds.
#[derive(Debug)]
pub struct RemotePanel {
    host: HostConfig,
    method: MethodChoice,
    password: String,
    key_path: String,
    passphrase: String,
    /// The one-time private key body the vault handed this panel for its next
    /// attempt, when the method is the vault's.
    ///
    /// It waits here for the single [`Self::take_auth`] that starts the attempt and
    /// is moved into the [AuthMethod] then; nothing typed or pasted can reach it.
    managed_key: Option<SecretString>,
    status: RemoteStatus,
    /// The review belongs to this particular failure. No state survives a
    /// different attempt, challenge, or error.
    reviewing_identity_change: bool,
    form_error: Option<String>,
    /// Names the hop this form is collecting credentials for, when it is not obvious.
    hop_label: Option<String>,
    /// How this connection forwards X11, starting from the host's default (R11).
    ///
    /// It belongs to this attempt: choosing another mode here does not change the
    /// saved host, which is what the host dialog is for.
    x11: X11Forwarding,
    /// Whether the trusted mode's risks were accepted for this attempt.
    ///
    /// Cleared for every new attempt, because the confirmation is per connection.
    x11_accepted: bool,
}

impl RemotePanel {
    /// A form for one saved host.
    ///
    /// A host that already carries a key path starts on the key method with that
    /// path filled in, so an imported identity file is used instead of retyped.
    #[must_use]
    pub fn new(host: &HostConfig) -> Self {
        let key_path = host.identity_file().unwrap_or_default().to_owned();
        // The method chosen in the host form wins; a host saved before that choice
        // existed is guessed from whether it carries a key path, as before.
        let method = match host.auth() {
            Some(kind) => MethodChoice::from_kind(kind),
            None if key_path.is_empty() => MethodChoice::Password,
            None => MethodChoice::for_stored_key(),
        };
        Self {
            host: host.clone(),
            method,
            password: String::new(),
            key_path,
            passphrase: String::new(),
            managed_key: None,
            status: RemoteStatus::Idle,
            reviewing_identity_change: false,
            form_error: None,
            hop_label: None,
            x11: host.x11(),
            x11_accepted: false,
        }
    }

    /// A form for one saved host, resolving inheritable settings (login user,
    /// sign-in method, key path, Vault references) from `groups` (R5).
    #[must_use]
    pub fn new_with_groups(host: &HostConfig, groups: &GroupBook) -> Self {
        let effective = resolve_effective_host(host, groups, GlobalHostDefaults::default());
        match effective.apply_to(host) {
            Ok(resolved) => Self::new(&resolved),
            Err(_) => {
                let mut panel = Self::new(host);
                if let Some(identity) = effective.identity_file {
                    panel.key_path = identity;
                }
                if let Some(kind) = effective.auth {
                    panel.method = MethodChoice::from_kind(kind);
                }
                panel
            }
        }
    }

    /// The hop this form is asking about, when the chain has more than one node.
    #[must_use]
    pub fn hop_label(&self) -> Option<&str> {
        self.hop_label.as_deref()
    }

    /// Sets the hop label drawn above the fields.
    pub fn set_hop_label(&mut self, label: impl Into<String>) {
        let label = label.into();
        self.hop_label = (!label.is_empty()).then_some(label);
    }

    /// The host this form connects to.
    #[must_use]
    pub fn host(&self) -> &HostConfig {
        &self.host
    }

    /// How this connection forwards X11, as the form is set now (R11).
    #[must_use]
    pub fn x11(&self) -> X11Forwarding {
        self.x11
    }

    /// Chooses the X11 mode for this attempt, returning whether it changed.
    ///
    /// The mode is not written to the host record: it applies to this connection, and
    /// the host dialog is where a default is saved.
    pub fn set_x11(&mut self, mode: X11Forwarding) -> bool {
        let changed = self.x11 != mode;
        self.x11 = mode;
        if changed {
            // A different mode is a different question, so an earlier answer no longer
            // describes what the form is asking for.
            self.x11_accepted = false;
        }
        changed
    }

    /// Whether the trusted mode of this form was accepted for this attempt.
    #[allow(dead_code)]
    #[must_use]
    pub fn x11_accepted(&self) -> bool {
        self.x11_accepted
    }

    /// Records that the risks of trusted forwarding were accepted.
    pub fn accept_x11(&mut self) {
        self.x11_accepted = true;
    }

    /// Asks again before the next attempt: the confirmation is per connection.
    pub fn forget_x11_acceptance(&mut self) {
        self.x11_accepted = false;
    }

    /// Whether this form asks for a risk confirmation before it may dial.
    #[must_use]
    pub fn needs_x11_confirmation(&self) -> bool {
        self.x11.needs_risk_confirmation() && !self.x11_accepted
    }

    /// The chosen method.
    #[must_use]
    pub fn method(&self) -> MethodChoice {
        self.method
    }

    /// Chooses a method, keeping what was already typed for it.
    pub fn select_method(&mut self, method: MethodChoice) {
        if self.method != method {
            self.method = method;
            // A method change is a new attempt, so the previous failure no longer
            // describes what is on screen.
            self.form_error = None;
            if matches!(self.status, RemoteStatus::Failed(_)) {
                self.set_status(RemoteStatus::Idle);
            }
        }
    }

    /// The typed password.
    #[must_use]
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Replaces the typed password.
    pub fn set_password(&mut self, text: impl Into<String>) {
        self.password = text.into();
    }

    /// The key file path.
    #[must_use]
    pub fn key_path(&self) -> &str {
        &self.key_path
    }

    /// Replaces the key file path.
    pub fn set_key_path(&mut self, text: impl Into<String>) {
        self.key_path = text.into();
    }

    /// The typed passphrase.
    #[must_use]
    pub fn passphrase(&self) -> &str {
        &self.passphrase
    }

    /// Replaces the typed passphrase.
    pub fn set_passphrase(&mut self, text: impl Into<String>) {
        self.passphrase = text.into();
    }

    /// Where the attempt is.
    #[must_use]
    pub fn status(&self) -> &RemoteStatus {
        &self.status
    }

    /// Replaces the status.
    pub fn set_status(&mut self, status: RemoteStatus) {
        self.reviewing_identity_change = false;
        self.status = status;
    }

    /// Records a failure.
    pub fn fail(&mut self, failure: RemoteFailure) {
        self.set_status(RemoteStatus::Failed(failure));
    }

    pub fn reviewing_identity_change(&self) -> bool {
        self.reviewing_identity_change
    }

    pub fn review_identity_change(&mut self, reviewing: bool) {
        self.reviewing_identity_change = reviewing
            && self
                .status
                .failure()
                .and_then(RemoteFailure::identity_change)
                .is_some();
    }

    /// Why the form itself refused to start an attempt.
    #[must_use]
    pub fn form_error(&self) -> Option<&str> {
        self.form_error.as_deref()
    }

    /// Reports that the form cannot produce credentials yet.
    pub fn set_form_error(&mut self, reason: impl Into<String>) {
        self.form_error = Some(reason.into());
    }

    /// Clears a previous form refusal when starting a fresh verification or attempt.
    pub fn clear_form_error(&mut self) {
        self.form_error = None;
    }

    /// Drops everything typed, which is what closing the panel does.
    pub fn clear_secrets(&mut self) {
        self.password.clear();
        self.passphrase.clear();
        self.managed_key = None;
        self.form_error = None;
    }

    /// Hands the panel the one-time private key body of its next attempt.
    ///
    /// Only the window calls this, from the unlocked vault, immediately before the
    /// attempt starts; the body is consumed by the one [`Self::take_auth`] that
    /// follows and never outlives a second attempt.
    pub fn supply_managed_key(&mut self, private_key: SecretString) {
        self.managed_key = Some(private_key);
    }

    /// The credentials of one attempt, built from what is on screen.
    ///
    /// The typed password and passphrase are moved into [AuthMethod], so a second
    /// attempt has to be typed again instead of silently reusing a secret the user
    /// may have meant for one try only.
    ///
    /// # Errors
    ///
    /// Returns the reason a field is missing, naming the field rather than the value.
    pub fn take_auth(&mut self, strings: &Strings) -> Result<AuthMethod, String> {
        let auth = match self.method {
            // The password is optional here: it is the last thing tried, after what the
            // computer already has.
            MethodChoice::Auto => {
                let preferred_keys = if self.key_path.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![self.key_path.trim().to_owned()]
                };
                let managed_keys = self.managed_key.take().into_iter().collect();
                let password = (!self.password.is_empty())
                    .then(|| SecretString::new(std::mem::take(&mut self.password)));
                automatic_auth_with(preferred_keys, managed_keys, password)
            }
            MethodChoice::Password => {
                if self.password.is_empty() {
                    return Err(strings.auth_missing_password.to_owned());
                }
                AuthMethod::password(std::mem::take(&mut self.password))
            }
            MethodChoice::KeyFile | MethodChoice::EncryptedKeyFile => {
                if self.key_path.trim().is_empty() {
                    return Err(strings.auth_missing_key.to_owned());
                }
                let passphrase = if self.method.needs_passphrase() {
                    if self.passphrase.is_empty() {
                        return Err(strings.auth_missing_passphrase.to_owned());
                    }
                    Some(SecretString::new(std::mem::take(&mut self.passphrase)))
                } else {
                    None
                };
                AuthMethod::key_file(self.key_path.trim().to_owned(), passphrase)
            }
            MethodChoice::Agent => AuthMethod::agent(default_agent()),
            // The body is the vault's to hand over, not something typed here: the
            // window supplies it right before this call, and a body that never
            // arrived means the vault could not hand the key over.
            MethodChoice::ManagedKey => match self.managed_key.take() {
                Some(private_key) => AuthMethod::managed_key(private_key),
                None => {
                    return Err(crate::copy::security_for(crate::copy::Locale::current())
                        .managed_missing
                        .to_owned());
                }
            },
        };
        self.form_error = None;
        Ok(auth)
    }
}

/// The key files the automatic method tries, in the order OpenSSH tries them.
#[must_use]
pub fn default_key_files() -> Vec<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let Some(home) = home else {
        return Vec::new();
    };
    let directory = std::path::PathBuf::from(home).join(".ssh");
    ["id_ed25519", "id_ecdsa", "id_rsa"]
        .iter()
        .map(|name| directory.join(name))
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .collect()
}

/// The automatic method with explicit host-configured keys tried ahead of the agent (R4).
#[must_use]
pub fn automatic_auth_with(
    preferred_keys: Vec<String>,
    managed_keys: Vec<SecretString>,
    password: Option<SecretString>,
) -> AuthMethod {
    AuthMethod::Auto {
        agent: Some(default_agent()),
        keys: default_key_files(),
        preferred_keys,
        managed_keys,
        password,
    }
}

/// The agent this platform starts with.
#[must_use]
pub fn default_agent() -> AgentKind {
    shellune_ssh::agent::default_kind()
}

/// What the trust records say about a host, before anything is dialled.
///
/// A stored record means "this fingerprint was accepted", so the connection may
/// proceed; the transport still compares what the server presents and reports a
/// change instead of connecting. No record means the user has to be asked.
#[must_use]
pub fn known_host_key(trust: &HostTrust, host: &HostConfig) -> KnownHostKey {
    match trust.entry(host.address(), host.port().get()) {
        Some(entry) => KnownHostKey::Trusted {
            fingerprint: entry.fingerprint().to_owned(),
        },
        None => KnownHostKey::Unknown,
    }
}

/// Multi-algorithm trusted identities for `host` before dialling (R3).
#[must_use]
pub fn known_host_keys(trust: &HostTrust, host: &HostConfig) -> KnownHostKeys {
    let entries: Vec<KnownHostEntry> = trust
        .entries_for(host.address(), host.port().get())
        .into_iter()
        .map(|entry| {
            KnownHostEntry::new(entry.algorithm().to_owned(), entry.fingerprint().to_owned())
        })
        .collect();
    if entries.is_empty() {
        KnownHostKeys::unknown()
    } else {
        KnownHostKeys::from_entries(entries)
    }
}

/// Stores an identity the user accepted at the prompt.
///
/// # Errors
///
/// Returns [TrustError] when the value cannot be stored, including the case where a
/// different identity is already trusted for this host: the shell then reports that
/// and does not connect.
pub fn accept_prompted_identity(
    trust: &mut HostTrust,
    prompt: &HostKeyPrompt,
    at_unix: u64,
) -> Result<TrustEntry, TrustError> {
    let key = HostKey::new(
        prompt.presented.algorithm.clone(),
        prompt.presented.fingerprint.clone(),
        prompt.presented.public_key.clone(),
    )?;
    trust.accept(&prompt.host, prompt.port, &key, at_unix)?;
    trust
        .entry_for(&prompt.host, prompt.port, &prompt.presented.algorithm)
        .cloned()
        .ok_or(TrustError::Invalid {
            reason: "the accepted identity is not in the trust library".to_owned(),
        })
}

/// Seconds since the Unix epoch, for the records that carry a time.
#[must_use]
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Credentials a saved host can supply without asking, when they are already complete.
///
/// Agent and a key path need nothing typed. A password or passphrase is complete only
/// when `secret` holds it. A host that names a vault record — a managed key, or a
/// shared credential — is complete when `vault` holds that record's unlocked body,
/// which is read for this one attempt and never copied anywhere else. Anything
/// missing returns `None` so the form can ask for that hop alone.
#[must_use]
pub fn stored_auth(
    host: &HostConfig,
    secret: Option<&SecretString>,
    vault: Option<&shellune_storage::VaultContent>,
) -> Option<AuthMethod> {
    match host.auth()? {
        // Nothing is ever missing: the automatic method tries configured keys
        // first, then the agent and default keys, and finally any remembered password (R4).
        AuthMethodKind::Auto => {
            let preferred_keys = host
                .identity_file()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(|path| vec![path.to_owned()])
                .unwrap_or_default();
            let managed_keys = host
                .managed_key_id()
                .and_then(|key_id| {
                    vault
                        .and_then(|vault| vault.key(key_id))
                        .and_then(|record| record.private_key())
                        .map(|body| SecretString::new(body.expose()))
                })
                .into_iter()
                .collect();
            let password = host
                .credential_id()
                .and_then(|cred_id| {
                    vault
                        .and_then(|vault| vault.credential(cred_id))
                        .and_then(|record| record.secret())
                        .map(|body| SecretString::new(body.expose()))
                })
                .or_else(|| {
                    secret
                        .filter(|secret| !secret.expose().is_empty())
                        .map(|secret| SecretString::new(secret.expose().to_owned()))
                });
            Some(automatic_auth_with(preferred_keys, managed_keys, password))
        }
        AuthMethodKind::Agent => Some(AuthMethod::agent(default_agent())),
        AuthMethodKind::KeyFile => {
            let path = host.identity_file()?.trim();
            (!path.is_empty()).then(|| AuthMethod::key_file(path.to_owned(), None))
        }
        AuthMethodKind::Password => {
            // A shared credential of the vault wins over the system store: the
            // host names the record, and the record's password is what every host
            // that names it uses.
            if let Some(credential) = host.credential_id()
                && let Some(body) = vault
                    .and_then(|vault| vault.credential(credential))
                    .and_then(|record| record.secret())
            {
                return Some(AuthMethod::password(body.expose()));
            }
            let text = secret?.expose();
            (!text.is_empty()).then(|| AuthMethod::password(text.to_owned()))
        }
        AuthMethodKind::EncryptedKeyFile => {
            let path = host.identity_file()?.trim();
            let text = secret?.expose();
            if path.is_empty() || text.is_empty() {
                None
            } else {
                Some(AuthMethod::key_file(
                    path.to_owned(),
                    Some(SecretString::new(text.to_owned())),
                ))
            }
        }
        // An application key's body is the unlocked vault's to hand over, not
        // something a host record can carry: complete exactly when the vault is
        // open and still holds the key the host names.
        AuthMethodKind::ManagedKey => {
            let key = host.managed_key_id()?;
            let body = vault
                .and_then(|vault| vault.key(key))
                .and_then(|record| record.private_key())?;
            Some(AuthMethod::managed_key(SecretString::new(body.expose())))
        }
    }
}

/// Like [`stored_auth`], but resolves inheritable sign-in method, Vault managed key,
/// shared credential, and identity file from `groups` before building credentials (R5).
#[must_use]
pub fn stored_auth_with_groups(
    host: &HostConfig,
    groups: &GroupBook,
    secret: Option<&SecretString>,
    vault: Option<&shellune_storage::VaultContent>,
) -> Option<AuthMethod> {
    let effective = resolve_effective_host(host, groups, GlobalHostDefaults::default());
    if let Ok(resolved) = effective.apply_to(host) {
        return stored_auth(&resolved, secret, vault);
    }
    // Even if user is unset, still inspect effective auth credentials consistently.
    let mut temp = HostConfig::new(host.name(), host.address(), host.port().get(), "_").ok()?;
    temp.set_auth(effective.auth);
    temp.set_managed_key_id(effective.managed_key_id);
    temp.set_credential_id(effective.credential_id);
    temp.set_identity_file(effective.identity_file);
    stored_auth(&temp, secret, vault)
}

/// The ordered hops of one connection, plus the credentials collected so far.
///
/// Building this does not dial and does not start a ProxyCommand. A cycle, a missing
/// hop, or a host that has both a jump list and a ProxyCommand is a [`Self::fault`]
/// and leaves `order` empty.
pub struct ChainDraft {
    hosts: Vec<HostConfig>,
    target: HostId,
    order: Vec<HostId>,
    auths: Vec<HopAuth>,
    fault: Option<String>,
    /// The global keepalive and timeout numbers this attempt is resolved against (R20).
    ///
    /// The window hands them over when it starts the chain, so the policy written into
    /// the request is the one the settings page and the host form show - not the
    /// documented default the SSH layer would otherwise fall back to.
    defaults: ConnectionDefaults,
    /// Global default SSH transport security profile resolved for hops that do not override it (R2).
    security_profile: SshSecurityProfile,
    /// The password of the proxy this connection leaves through, read from the vault
    /// right before the dial (R5). Handed to the one hop whose proxy is used.
    proxy_secret: Option<SecretString>,
}

impl ChainDraft {
    /// The chain from `target` through `saved`.
    ///
    /// `target` is added when it is not already in `saved`, which is how a quick
    /// connection dials a host that has not been written.
    #[must_use]
    pub fn prepare(saved: &[HostConfig], target: &HostConfig) -> Self {
        Self::prepare_with_groups(saved, target, &GroupBook::new())
    }

    /// The chain from `target` through `saved`, resolving inheritable defaults
    /// (login user, auth/Vault references, jump chain, proxy/ProxyCommand, keepalive,
    /// security profile, auto-reconnect) from `groups` for every hop (R5).
    ///
    /// Inherited jump loops, missing jump hops, missing effective login users, and
    /// jump-vs-ProxyCommand conflicts are reported in [`Self::fault`] and leave
    /// [`Self::order`] empty.
    #[must_use]
    pub fn prepare_with_groups(
        saved: &[HostConfig],
        target: &HostConfig,
        groups: &GroupBook,
    ) -> Self {
        let mut raw_hosts = saved.to_vec();
        if !raw_hosts.iter().any(|host| host.id() == target.id()) {
            raw_hosts.push(target.clone());
        }
        let jump_fault = connection_jump_fault_with_groups(&raw_hosts, groups, target.id())
            .map(|fault| fault.message().to_owned());
        if let Some(fault) = jump_fault {
            return Self {
                hosts: raw_hosts,
                target: target.id(),
                order: Vec::new(),
                auths: Vec::new(),
                fault: Some(fault),
                defaults: ConnectionDefaults::default(),
                security_profile: SshSecurityProfile::default(),
                proxy_secret: None,
            };
        }

        let mut hosts = Vec::with_capacity(raw_hosts.len());
        let mut missing_users: HashMap<HostId, String> = HashMap::new();
        for host in &raw_hosts {
            let effective = resolve_effective_host(host, groups, GlobalHostDefaults::default());
            match effective.apply_to(host) {
                Ok(resolved) => hosts.push(resolved),
                Err(_) => {
                    missing_users.insert(host.id(), host.name().to_owned());
                    let mut fallback = host.clone();
                    fallback.set_jumps(effective.jumps);
                    hosts.push(fallback);
                }
            }
        }

        let mut fault = match expand_order(&hosts, target.id()) {
            Ok(order) => order.iter().find_map(|id| {
                missing_users.get(id).map(|name| {
                    format!(
                        "\"{name}\" has no login user configured and none of its groups define a default user. Set a user on the host or its group before connecting. Nothing was connected."
                    )
                })
            }),
            Err(message) => Some(message),
        };
        if fault.is_none() {
            fault = chain_shape_fault(&hosts, target.id());
        }
        let order = if fault.is_some() {
            Vec::new()
        } else {
            expand_order(&hosts, target.id()).unwrap_or_default()
        };
        Self {
            hosts,
            target: target.id(),
            order,
            auths: Vec::new(),
            fault,
            defaults: ConnectionDefaults::default(),
            security_profile: SshSecurityProfile::default(),
            proxy_secret: None,
        }
    }

    /// The host whose proxy this connection leaves through, and that proxy (R5).
    ///
    /// The SSH layer decides which one it is - the target's own, or else the first
    /// jump host's - and the window asks the same question, so the password it reads
    /// from the vault is the one for the proxy that is really dialled.
    #[must_use]
    pub fn proxy(&self) -> Option<(HostId, &ProxyConfig)> {
        if self.fault.is_some() {
            return None;
        }
        let owner = shellune_ssh::connection_proxy(&self.hosts, self.target).owner?;
        let proxy = self.host(owner)?.proxy()?;
        Some((owner, proxy))
    }

    /// The hosts of this chain whose own proxy differs from the one used and is
    /// therefore not used (R5), as the SSH layer reports them.
    #[must_use]
    pub fn ignored_proxies(&self) -> Vec<HostId> {
        if self.fault.is_some() {
            return Vec::new();
        }
        shellune_ssh::connection_proxy(&self.hosts, self.target).ignored
    }

    /// The vault credential whose password signs in to this connection's proxy.
    #[must_use]
    pub fn proxy_credential(&self) -> Option<CredentialId> {
        self.proxy().and_then(|(_, proxy)| proxy.credential_id())
    }

    /// Hands over the proxy password, read from the vault for this attempt only.
    pub fn set_proxy_secret(&mut self, secret: SecretString) {
        self.proxy_secret = Some(secret);
    }

    /// Sets the global SSH transport security profile default for this chain (R2).
    #[must_use]
    pub fn with_security_profile(mut self, profile: SshSecurityProfile) -> Self {
        self.security_profile = profile;
        self
    }

    /// The same chain, resolved against the global connection defaults (R20).
    ///
    /// The target host's own record decides the rest: a host that states numbers - or
    /// switches keepalive off - keeps them, and one that says nothing follows these
    /// defaults. The whole chain is dialled with the one policy that comes out.
    #[must_use]
    pub fn with_connection_defaults(mut self, defaults: ConnectionDefaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// The keepalive and the deadline this chain would be dialled with (R20).
    #[must_use]
    pub fn connection_policy(&self) -> ConnectionPolicy {
        let connection = self
            .hosts
            .iter()
            .find(|host| host.id() == self.target)
            .and_then(HostConfig::connection);
        self.defaults.policy_for(connection)
    }

    /// A chain of one host that is not in the saved book.
    #[must_use]
    pub fn single(host: HostConfig) -> Self {
        Self::prepare(std::slice::from_ref(&host), &host)
    }

    /// Why this chain must not be dialled.
    #[must_use]
    pub fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }

    /// Hops in dial order. Empty when [`Self::fault`] is set.
    #[must_use]
    pub fn order(&self) -> &[HostId] {
        &self.order
    }

    /// The host the session is for.
    #[must_use]
    pub fn target_host(&self) -> Option<&HostConfig> {
        self.hosts.iter().find(|host| host.id() == self.target)
    }

    /// One hop's saved record.
    #[must_use]
    pub fn host(&self, id: HostId) -> Option<&HostConfig> {
        self.hosts.iter().find(|host| host.id() == id)
    }

    /// Whether this hop already has the credentials the chain will use.
    #[must_use]
    pub fn has_auth(&self, id: HostId) -> bool {
        self.auths.iter().any(|auth| auth.host_id == id)
    }

    /// The first hop that still needs credentials.
    #[must_use]
    pub fn next_needed(&self) -> Option<HostId> {
        self.order.iter().copied().find(|id| !self.has_auth(*id))
    }

    /// Records one hop's credentials. A second set for the same hop is ignored.
    pub fn push_auth(&mut self, auth: HopAuth) {
        if !self.has_auth(auth.host_id) {
            self.auths.push(auth);
        }
    }

    /// The pieces [`ChainRequest::new`] needs. The draft is consumed.
    #[must_use]
    pub fn into_parts(self) -> (Vec<HostConfig>, HostId, Vec<HopAuth>) {
        let owner = self.proxy().map(|(owner, _)| owner);
        let Self {
            hosts,
            target,
            auths,
            proxy_secret,
            ..
        } = self;
        // The proxy password goes with the credentials of the host whose proxy is
        // used, which is where the chain looks for it (R5).
        let auths = match (owner, proxy_secret) {
            (Some(owner), Some(secret)) => auths
                .into_iter()
                .map(|auth| {
                    if auth.host_id == owner {
                        auth.with_proxy_secret(secret.clone())
                    } else {
                        auth
                    }
                })
                .collect(),
            _ => auths,
        };
        (hosts, target, auths)
    }

    /// A request for this chain, when every hop has credentials and nothing is wrong.
    #[must_use]
    pub fn into_request(self, size: PtySize) -> Option<ChainRequest> {
        if self.fault.is_some() || self.next_needed().is_some() {
            return None;
        }
        let policy = self.connection_policy();
        let profile = self.target_host().map_or(self.security_profile, |host| {
            host.effective_security_profile(self.security_profile)
        });
        let (hosts, target, auth) = self.into_parts();
        Some(
            ChainRequest::new(hosts, target, auth, size)
                .with_connection_policy(policy)
                .with_security_profile(profile),
        )
    }
}

fn expand_order(hosts: &[HostConfig], target: HostId) -> Result<Vec<HostId>, String> {
    let by_id: HashMap<HostId, &HostConfig> = hosts.iter().map(|host| (host.id(), host)).collect();
    let mut order = Vec::new();
    let mut stack = Vec::new();
    expand_hops(target, &by_id, &mut order, &mut stack)?;
    Ok(order)
}

fn chain_shape_fault(hosts: &[HostConfig], target: HostId) -> Option<String> {
    let order = match expand_order(hosts, target) {
        Ok(order) => order,
        Err(message) => return Some(message),
    };
    let by_id: HashMap<HostId, &HostConfig> = hosts.iter().map(|host| (host.id(), host)).collect();
    for id in order {
        if let Some(host) = by_id.get(&id)
            && !host.jumps().is_empty()
            && host.proxy_command().is_some()
        {
            return Some(format!(
                "\"{}\" has both a jump chain and a ProxyCommand. Keep one way to reach it and remove the other before connecting. Nothing was connected and no command was run.",
                host.name()
            ));
        }
    }
    None
}

fn expand_hops(
    id: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
    out: &mut Vec<HostId>,
    stack: &mut Vec<HostId>,
) -> Result<(), String> {
    if out.contains(&id) {
        return Ok(());
    }
    if stack.contains(&id) {
        return Err(
            "the jump chain loops. Remove the hop that returns to an earlier host before connecting. Nothing was connected and no command was run."
                .to_owned(),
        );
    }
    let Some(host) = by_id.get(&id) else {
        return Err(format!(
            "host {id} is not saved, so it cannot be connected. Nothing was connected and no command was run."
        ));
    };
    stack.push(id);
    for hop in host.jumps() {
        expand_hops(*hop, by_id, out, stack)?;
    }
    stack.pop();
    if !out.contains(&id) {
        out.push(id);
    }
    Ok(())
}

/// What one attempt's transport reported, whether it is a direct session or a chain.
pub enum LinkEvent {
    /// An unknown identity on one hop.
    HostKey {
        /// The hop, when the event names one.
        host_id: Option<HostId>,
        /// The question.
        prompt: HostKeyPrompt,
    },
    /// A ProxyCommand waiting for confirmation.
    Proxy {
        /// The hop the command would reach.
        host_id: HostId,
        /// How that hop is named.
        label: String,
        /// The expanded command.
        command: String,
    },
    /// An interactive authentication challenge (`keyboard-interactive`) waiting for answers.
    AuthChallenge {
        /// The hop that issued the challenge, when the event names one.
        host_id: Option<HostId>,
        /// How that hop is named, when present.
        label: Option<String>,
        /// Prompts and echo flags from the server.
        challenge: AuthChallenge,
    },
    /// The hop accepted its credentials.
    HopReady(HostId),
    /// The target shell is running.
    Connected,
    /// Bytes from the target shell.
    Data(Vec<u8>),
    /// The target shell ended.
    Exited {
        /// Exit status, when one was reported.
        code: Option<u32>,
    },
    /// A direct session failed.
    FailedRemote(ConnectError),
    /// What X11 forwarding of this attempt is doing (R11).
    ///
    /// Not a connection outcome: a failed display bridge leaves the shell working.
    X11 {
        /// The hop whose session it belongs to, when the event names one.
        host_id: Option<HostId>,
        /// Off, enabling, ready or failed.
        status: X11Status,
    },
    /// What SSH agent forwarding of this attempt is doing (R1).
    ///
    /// Not a connection outcome: a failed agent bridge leaves the shell working.
    AgentForward {
        /// The hop whose session it belongs to, when the event names one.
        host_id: Option<HostId>,
        /// Off, enabling, ready or failed.
        status: AgentForwardStatus,
    },
    /// A chain failed. The display text names the hop.
    FailedChain(ChainFailure),
    /// The operating system the target said it runs.
    Platform(String),
}

/// The transport behind one attempt.
pub enum AttemptLink {
    /// A scripted session. Real dials use [`Self::Chain`].
    #[cfg_attr(not(test), allow(dead_code))]
    Remote(RemoteSession),
    /// A jump chain, including a chain of one host.
    Chain(ChainSession),
}

impl AttemptLink {
    /// Whether this transport is a jump chain.
    #[must_use]
    pub fn is_chain(&self) -> bool {
        matches!(self, Self::Chain(_))
    }

    /// Stops the attempt.
    pub fn close(&mut self) {
        match self {
            Self::Remote(session) => session.close(),
            Self::Chain(session) => session.close(),
        }
    }

    /// Events waiting since the last drain.
    pub fn drain(&mut self) -> Vec<LinkEvent> {
        match self {
            Self::Remote(session) => session
                .drain()
                .into_iter()
                .map(|event| match event {
                    RemoteEvent::HostKeyPrompt(prompt) => LinkEvent::HostKey {
                        host_id: None,
                        prompt,
                    },
                    RemoteEvent::AuthChallenge(challenge) => LinkEvent::AuthChallenge {
                        host_id: None,
                        label: None,
                        challenge,
                    },
                    RemoteEvent::Connected => LinkEvent::Connected,
                    RemoteEvent::X11(status) => LinkEvent::X11 {
                        host_id: None,
                        status,
                    },
                    RemoteEvent::AgentForward(status) => LinkEvent::AgentForward {
                        host_id: None,
                        status,
                    },
                    RemoteEvent::Data(bytes) => LinkEvent::Data(bytes),
                    RemoteEvent::Exited { code } => LinkEvent::Exited { code },
                    RemoteEvent::Platform(platform) => LinkEvent::Platform(platform),
                    RemoteEvent::Failed(error) => LinkEvent::FailedRemote(error),
                })
                .collect(),
            Self::Chain(session) => session
                .drain()
                .into_iter()
                .filter_map(|event| match event {
                    ChainEvent::HopStarted(_) => None,
                    ChainEvent::HostKeyPrompt { hop, prompt } => Some(LinkEvent::HostKey {
                        host_id: Some(hop.host_id),
                        prompt,
                    }),
                    ChainEvent::ProxyConfirmation { hop, command } => Some(LinkEvent::Proxy {
                        host_id: hop.host_id,
                        label: hop.to_string(),
                        command,
                    }),
                    ChainEvent::AuthChallenge { hop, challenge } => {
                        Some(LinkEvent::AuthChallenge {
                            host_id: Some(hop.host_id),
                            label: Some(hop.to_string()),
                            challenge,
                        })
                    }
                    ChainEvent::HopReady(hop) => Some(LinkEvent::HopReady(hop.host_id)),
                    ChainEvent::Connected { .. } => Some(LinkEvent::Connected),
                    ChainEvent::X11 { hop, status } => Some(LinkEvent::X11 {
                        host_id: Some(hop.host_id),
                        status,
                    }),
                    ChainEvent::AgentForward { hop, status } => Some(LinkEvent::AgentForward {
                        host_id: Some(hop.host_id),
                        status,
                    }),
                    ChainEvent::Data(bytes) => Some(LinkEvent::Data(bytes)),
                    ChainEvent::Exited { code } => Some(LinkEvent::Exited { code }),
                    ChainEvent::Failed(failure) => Some(LinkEvent::FailedChain(failure)),
                    ChainEvent::Platform(platform) => Some(LinkEvent::Platform(platform)),
                })
                .collect(),
        }
    }

    /// Answers a trust question.
    ///
    /// A chain needs the hop id. `true` means the answer was queued, not that the hop
    /// finished using it.
    #[must_use]
    pub fn answer_host_key(&mut self, host_id: Option<HostId>, accept: bool) -> bool {
        match self {
            Self::Remote(session) => session.answer_host_key(accept),
            Self::Chain(session) => {
                host_id.is_some_and(|host_id| session.answer_host_key(host_id, accept))
            }
        }
    }

    /// Confirms or refuses one hop's ProxyCommand. A direct session is not waiting.
    #[must_use]
    pub fn confirm_proxy(&mut self, host_id: HostId, allow: bool) -> bool {
        match self {
            Self::Remote(_) => false,
            Self::Chain(session) => session.confirm_proxy(host_id, allow),
        }
    }

    /// Answers or cancels (`None`) an open `keyboard-interactive` authentication challenge.
    #[must_use]
    pub fn answer_auth_challenge(
        &mut self,
        host_id: Option<HostId>,
        responses: Option<Vec<SecretString>>,
    ) -> bool {
        match self {
            Self::Remote(session) => session.answer_auth_challenge(responses),
            Self::Chain(session) => {
                host_id.is_some_and(|host_id| session.answer_auth_challenge(host_id, responses))
            }
        }
    }

    /// Per-hop negotiated security telemetry from `Handler::kex_done` (R2).
    #[must_use]
    pub fn negotiated_security(&self) -> Vec<NegotiatedSecurity> {
        match self {
            Self::Remote(session) => session.negotiated_security().into_iter().collect(),
            Self::Chain(session) => session.negotiated_security(),
        }
    }

    /// The browsable side, once.
    pub fn take_file_link(&mut self) -> Option<FileLink> {
        match self {
            Self::Remote(session) => session.take_file_link(),
            Self::Chain(session) => session.take_file_link(),
        }
    }

    /// The transfer side, once.
    pub fn take_transfer_link(&mut self) -> Option<TransferLink> {
        match self {
            Self::Remote(session) => session.take_transfer_link(),
            Self::Chain(session) => session.take_transfer_link(),
        }
    }

    /// The forwarding side, once.
    pub fn take_forward_link(&mut self) -> Option<shellune_ssh::ForwardLink> {
        match self {
            Self::Remote(session) => session.take_forward_link(),
            Self::Chain(session) => session.take_forward_link(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::{CHINESE, ENGLISH};
    use shellune_ssh::PresentedKey;

    fn prompt() -> HostKeyPrompt {
        HostKeyPrompt {
            host: "10.0.0.7".to_owned(),
            port: 22,
            presented: PresentedKey {
                algorithm: "ssh-ed25519".to_owned(),
                fingerprint: shellune_core::sha256_fingerprint(&[5u8; 32]).expect("a digest"),
                public_key: "AAAAC3NzaC1lZDI1NTE5".to_owned(),
            },
        }
    }

    #[test]
    fn every_method_says_which_field_it_needs() {
        let labels: Vec<&str> = MethodChoice::ALL
            .iter()
            .map(|method| method.label(&ENGLISH))
            .collect();
        assert_eq!(labels.len(), 6);
        let mut sorted = labels.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), labels.len(), "each method has its own label");

        assert!(MethodChoice::Password.needs_password());
        assert!(
            !MethodChoice::Auto.needs_password() && MethodChoice::Auto.takes_password(),
            "the automatic method offers a password field but does not require it"
        );
        assert!(MethodChoice::KeyFile.needs_key_path());
        assert!(MethodChoice::EncryptedKeyFile.needs_passphrase());
        assert!(!MethodChoice::Agent.needs_key_path());
        assert!(!MethodChoice::ManagedKey.needs_key_path());
        assert!(!MethodChoice::ManagedKey.takes_password());
        assert_eq!(
            MethodChoice::Agent.label(&CHINESE),
            CHINESE.auth_agent,
            "the method names are translated"
        );
        // The vault's method is a chooser entry now, so its words come from the
        // same translated table as the rest of the page rather than the domain
        // crate's English label.
        assert_eq!(
            MethodChoice::ManagedKey.label(&ENGLISH),
            crate::copy::ENGLISH_SECURITY.method_label
        );

        // ChainDraft::prepare_with_groups resolves three-layer group defaults and
        // intercepts inherited jump cycles, missing hops, and missing users (R5).
        let prod = shellune_core::GroupPath::parse("Prod").expect("path");
        let prod_db = shellune_core::GroupPath::parse("Prod/DB").expect("path");
        let prod_bastions = shellune_core::GroupPath::parse("Prod/Bastions").expect("path");
        let mut groups =
            GroupBook::from_paths([prod.clone(), prod_db.clone(), prod_bastions.clone()])
                .expect("groups");
        let key_id = shellune_core::KeyId::new();
        let bastion = HostConfig::new_in_group(
            "bastion-1",
            "10.0.1.1",
            22,
            None::<String>,
            prod_bastions.clone(),
        )
        .expect("bastion");
        let db =
            HostConfig::new_in_group("db-01", "10.0.2.10", 22, None::<String>, prod_db.clone())
                .expect("db");

        let mut prod_defaults = shellune_core::GroupDefaults::new();
        prod_defaults.set_user(Some("ops")).expect("user");
        prod_defaults.set_auth(Some(AuthMethodKind::ManagedKey));
        prod_defaults.set_managed_key_id(Some(key_id));
        prod_defaults.set_connection(Some(
            shellune_core::HostConnection::new(Some(15), None, None).expect("conn"),
        ));
        prod_defaults.set_security_profile(Some(SshSecurityProfile::StrictPostQuantum));
        groups
            .set_defaults(&prod, Some(prod_defaults))
            .expect("prod defaults");

        let mut db_defaults = shellune_core::GroupDefaults::new();
        db_defaults.set_jumps(Some(vec![bastion.id()]));
        groups
            .set_defaults(&prod_db, Some(db_defaults))
            .expect("db defaults");

        let mut bastion_defaults = shellune_core::GroupDefaults::new();
        bastion_defaults.set_jumps(Some(Vec::new()));
        groups
            .set_defaults(&prod_bastions, Some(bastion_defaults))
            .expect("bastion defaults");

        let draft = ChainDraft::prepare_with_groups(&[bastion.clone(), db.clone()], &db, &groups)
            .with_connection_defaults(ConnectionDefaults::new(30, 4, 25).expect("global"));
        assert!(draft.fault().is_none(), "{:?}", draft.fault());
        assert_eq!(draft.order(), &[bastion.id(), db.id()]);
        let resolved_db = draft.target_host().expect("target");
        assert_eq!(resolved_db.user(), "ops");
        assert_eq!(resolved_db.auth(), Some(AuthMethodKind::ManagedKey));
        assert_eq!(resolved_db.managed_key_id(), Some(key_id));
        assert_eq!(resolved_db.jumps(), &[bastion.id()]);
        assert_eq!(
            draft.connection_policy().keepalive_interval(),
            Some(std::time::Duration::from_secs(15))
        );
        assert_eq!(draft.connection_policy().keepalive_max(), 4);
        assert_eq!(
            draft.connection_policy().connect_timeout(),
            std::time::Duration::from_secs(25)
        );
        assert_eq!(draft.host(bastion.id()).expect("bastion").user(), "ops");

        // Cycle introduced via group defaults is caught by ChainDraft::prepare_with_groups.
        let mut cyclic = groups.clone();
        let mut bad_bastion = shellune_core::GroupDefaults::new();
        bad_bastion.set_jumps(Some(vec![db.id()]));
        cyclic
            .set_defaults(&prod_bastions, Some(bad_bastion))
            .expect("set cycle");
        let bad_draft =
            ChainDraft::prepare_with_groups(&[bastion.clone(), db.clone()], &db, &cyclic);
        assert!(
            bad_draft.fault().is_some_and(|msg| msg.contains("loops")),
            "{:?}",
            bad_draft.fault()
        );
        assert!(bad_draft.order().is_empty());

        // Missing inherited user (group cleared its default user) is refused cleanly.
        let mut no_user_groups = groups.clone();
        no_user_groups
            .set_defaults(&prod, None)
            .expect("clear prod");
        let no_user_draft =
            ChainDraft::prepare_with_groups(&[bastion, db.clone()], &db, &no_user_groups);
        assert!(
            no_user_draft
                .fault()
                .is_some_and(|msg| msg.contains("no login user")),
            "{:?}",
            no_user_draft.fault()
        );
        assert!(no_user_draft.order().is_empty());

        // Explicit host Password + remember_secret (credential_id == None) uses the host's
        // own saved password rather than inheriting the group's shared credential.
        let mut cred_vault = shellune_storage::VaultContent::new();
        let group_cred_id = shellune_core::CredentialId::new();
        let group_cred = shellune_storage::VaultCredentialRecord::new(
            shellune_core::CredentialMeta::new(
                group_cred_id,
                "Group Shared",
                Some("ops".to_owned()),
                shellune_core::VaultRecordVersion::new(1, "device-a"),
            ),
            shellune_core::SecretString::new("group-secret"),
        );
        cred_vault
            .insert_credential(group_cred)
            .expect("insert cred");
        let mut cred_groups = GroupBook::from_paths([prod.clone()]).expect("tree");
        let mut g_cred_def = shellune_core::GroupDefaults::new();
        g_cred_def.set_credential_id(Some(group_cred_id));
        cred_groups
            .set_defaults(&prod, Some(g_cred_def))
            .expect("set cred");

        let mut own_pw_host =
            HostConfig::new_in_group("own-pw", "10.0.2.30", 22, Some("ops"), prod.clone())
                .expect("host");
        own_pw_host.set_auth(Some(AuthMethodKind::Password));
        own_pw_host.set_remember_secret(true);
        let host_secret = shellune_core::SecretString::new("host-own-secret");
        let own_auth = stored_auth_with_groups(
            &own_pw_host,
            &cred_groups,
            Some(&host_secret),
            Some(&cred_vault),
        );
        assert!(
            matches!(
                own_auth,
                Some(AuthMethod::Password { ref password })
                    if password.expose() == "host-own-secret"
            ),
            "host's own remembered password must win over group shared credential, got {own_auth:?}"
        );

        let inherit_pw_host =
            HostConfig::new_in_group("inherit-pw", "10.0.2.31", 22, Some("ops"), prod)
                .expect("host");
        let inherited_auth =
            stored_auth_with_groups(&inherit_pw_host, &cred_groups, None, Some(&cred_vault));
        assert!(
            matches!(
                inherited_auth,
                Some(AuthMethod::Password { ref password })
                    if password.expose() == "group-secret"
            ),
            "inheriting host still uses group shared credential, got {inherited_auth:?}"
        );
    }

    #[test]
    fn accepting_a_prompted_identity_stores_it_and_a_change_is_refused() {
        let mut trust = HostTrust::new();
        let prompt = prompt();
        let entry = accept_prompted_identity(&mut trust, &prompt, 1_700_000_000)
            .expect("the first identity is accepted");
        assert_eq!(entry.fingerprint(), prompt.presented.fingerprint);
        assert_eq!(entry.accepted_unix(), 1_700_000_000);

        let mut changed = prompt.clone();
        changed.presented.fingerprint =
            shellune_core::sha256_fingerprint(&[9u8; 32]).expect("a digest");
        let error = accept_prompted_identity(&mut trust, &changed, 1_700_000_100)
            .expect_err("a changed identity must not be stored");
        assert!(matches!(error, TrustError::IdentityChanged { .. }));
        assert_eq!(
            trust.entry("10.0.0.7", 22).expect("stored").fingerprint(),
            prompt.presented.fingerprint,
            "the accepted identity is still the stored one"
        );
    }
}
