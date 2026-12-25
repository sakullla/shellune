//! Host management state: the editor draft, the three list views and the messages.
//!
//! This module is render-independent on purpose. The validation, the search, the
//! grouping and the recency ordering are all decided here, in plain Rust, so they
//! can be tested without a window; `crate::app::view` only draws what this module
//! reports.
//!
//! Two rules shape the state:
//!
//! * a draft is text until it is saved, so an invalid port is refused by the domain
//!   constructor and the editor keeps what the user typed;
//! * a message says what really happened. "Saved" never implies a connection was
//!   opened, and a failure keeps the reason the storage layer produced.

//!
//! The list itself is a row model, not a set of elements: a group header and the hosts
//! the current filters keep are flattened into rows that carry a stable HostId or
//! GroupPath, so five thousand saved hosts cost five thousand rows of data and only the
//! visible ones are drawn (R18, ADR-8). Nothing here dials: the connection state a filter
//! reads is the state the window already holds.

use std::collections::BTreeSet;

use shellune_core::{
    AuthMethodKind, ConnectionDefaults, ConnectionRecord, ConnectionValueError, CredentialId,
    DEFAULT_KEEPALIVE_INTERVAL_SECS, GroupBook, GroupPath, HostConfig, HostConnection, HostId,
    KeyId, MAX_CONNECT_TIMEOUT_SECS, MAX_KEEPALIVE_INTERVAL_SECS, MAX_KEEPALIVE_MAX_MISSES, Port,
    ProtocolKind, ProxyConfig, ProxyKind, ProxyProblem, RdpCertificatePolicy, RdpConfig,
    SerialConfig, SerialFlow, SerialParity, SerialStopBits, SshSecurityProfile, TelnetConfig,
    TransferProtocol, VncConfig, VncSecurity, X11Forwarding,
};
use shellune_storage::{
    DEFAULT_CONFIG_TEXT, Duplicate, HostBook, HostEdit, ImportCandidate, ImportClient,
    ImportOutcome, ImportPlan, ImportPreview, ImportReview, ImportedHost, ReviewRow, host_matches,
};

use crate::app::copy::{Strings, UxStrings};

/// Which subset of the saved hosts the list shows.
///
/// The list is one flat list in both views (ADR-3): the group a host is in is a tag on
/// its row and a place in the home page's sidebar, not a header inside the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostView {
    /// Every saved record, in the order the sort asks for.
    #[default]
    All,
    /// The hosts that were really reached, newest first.
    Recent,
}

/// The place of the home page's sidebar the list shows (ADR-3).
///
/// One of them is chosen at a time, and each is a setting of the panel's own view and
/// filters: "favourites" is the favourites filter, a group is the group filter, and
/// "recent" is the recent view. Reading the place back from those settings, instead of
/// storing it beside them, is what keeps the sidebar and the list from disagreeing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeSection {
    /// Every saved record.
    All,
    /// The records marked as favourites.
    Favorites,
    /// The hosts that were reached before, newest first.
    Recent,
    /// The vault workbench: SSH keys and shared passwords.
    Vault,
    /// One group and everything inside it.
    Group(GroupPath),
}

impl HomeSection {
    /// Debug selector of the sidebar entry, used by the tests. A group's entry is named
    /// after its place in the tree, so it is not one of these.
    #[must_use]
    pub fn debug_selector(&self) -> &'static str {
        match self {
            Self::All => "hosts.view.all",
            Self::Favorites => "hosts.view.favorites",
            Self::Recent => "hosts.view.recent",
            Self::Vault => "hosts.view.vault",
            Self::Group(_) => "hosts.view.group",
        }
    }
}

/// The order the list draws its records in (ADR-3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostSort {
    /// The order they were saved in.
    #[default]
    Saved,
    /// By name, ignoring case.
    Name,
    /// The most recently reached first; never reached last, in saved order.
    LastConnected,
}

impl HostSort {
    /// Every order, as the filter menu lists them.
    pub const ALL: [Self; 3] = [Self::Saved, Self::Name, Self::LastConnected];

    /// Label of the order in the filter menu.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::Saved => ux.home_sort_saved,
            Self::Name => ux.home_sort_name,
            Self::LastConnected => ux.home_sort_recent,
        }
    }

    /// Debug selector of the menu entry.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Saved => "hosts.sort.saved",
            Self::Name => "hosts.sort.name",
            Self::LastConnected => "hosts.sort.recent",
        }
    }
}

/// One field of the host form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostField {
    /// The display name.
    Name,
    /// The address the next connection dials.
    Address,
    /// The TCP port.
    Port,
    /// The login user.
    User,
    /// The optional group label.
    Group,
    /// Optional comma-separated host tags (R6).
    Tags,
    /// The optional private key path a connection may use.
    ///
    /// The editor only ever holds a path: Shellune never reads the key file, so there
    /// is nothing here that could hold a key or its passphrase.
    IdentityFile,
    /// The password or key passphrase, typed to be remembered.
    ///
    /// The draft holds it only while the form is open; it is handed to the system
    /// credential store on save and never reaches the host record.
    Secret,
    /// The command typed into the remote shell after connecting.
    StartupCommand,
    /// The ProxyCommand template. Blank means none, and nothing is run from the form.
    ProxyCommand,
    /// The address of the proxy the first hop is dialled through (R5).
    ProxyHost,
    /// The port of that proxy.
    ProxyPort,
    /// The user that signs in to that proxy.
    ProxyUser,
}

impl HostField {
    /// Every field, in form order.
    pub const ALL: [Self; 13] = [
        Self::Name,
        Self::Address,
        Self::Port,
        Self::User,
        Self::Group,
        Self::Tags,
        Self::IdentityFile,
        Self::Secret,
        Self::StartupCommand,
        Self::ProxyCommand,
        Self::ProxyHost,
        Self::ProxyPort,
        Self::ProxyUser,
    ];

    /// Label shown in front of the field.
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::Name => strings.host_field_name,
            Self::Address => strings.host_field_address,
            Self::Port => strings.host_field_port,
            Self::User => strings.host_field_user,
            Self::Group => strings.host_field_group,
            Self::Tags => {
                crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(
                    crate::app::copy::Locale::current(),
                )
                .host_tags_label
            }
            Self::IdentityFile => strings.host_field_identity,
            Self::Secret => strings.auth_password,
            Self::StartupCommand => strings.host_startup_label,
            Self::ProxyCommand => strings.host_proxy_label,
            Self::ProxyHost => crate::app::copy::proxy().host_label,
            Self::ProxyPort => crate::app::copy::proxy().port_label,
            Self::ProxyUser => crate::app::copy::proxy().user_label,
        }
    }

    /// Debug selector of the field, used by the tests.
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Name => "hosts.field.name",
            Self::Address => "hosts.field.address",
            Self::Port => "hosts.field.port",
            Self::User => "hosts.field.user",
            Self::Group => "hosts.field.group",
            Self::Tags => "hosts.field.tags",
            Self::IdentityFile => "hosts.field.identity",
            Self::Secret => "hosts.field.secret",
            Self::StartupCommand => "hosts.field.startup",
            Self::ProxyCommand => "hosts.field.proxy",
            Self::ProxyHost => "hosts.field.proxy_host",
            Self::ProxyPort => "hosts.field.proxy_port",
            Self::ProxyUser => "hosts.field.proxy_user",
        }
    }

    /// The proxy field this host field is, when it is one.
    #[must_use]
    pub fn proxy_field(self) -> Option<ProxyField> {
        match self {
            Self::ProxyHost => Some(ProxyField::Host),
            Self::ProxyPort => Some(ProxyField::Port),
            Self::ProxyUser => Some(ProxyField::User),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The proxy sub-form of a host or a desktop connection (R5)
// ---------------------------------------------------------------------------

/// One typed field of the proxy sub-form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyField {
    /// The proxy's address.
    Host,
    /// The proxy's port.
    Port,
    /// The user that signs in to the proxy.
    User,
}

impl ProxyField {
    /// The field of the SSH host form that holds it.
    #[must_use]
    pub fn host_field(self) -> HostField {
        match self {
            Self::Host => HostField::ProxyHost,
            Self::Port => HostField::ProxyPort,
            Self::User => HostField::ProxyUser,
        }
    }

    /// The field of a desktop connection form that holds it.
    #[must_use]
    pub fn connection_field(self) -> ConnectionFormField {
        match self {
            Self::Host => ConnectionFormField::ProxyHost,
            Self::Port => ConnectionFormField::ProxyPort,
            Self::User => ConnectionFormField::ProxyUser,
        }
    }
}

/// The proxy a form is filling in, as text until it is saved (R5).
///
/// The type is the switch: no type means no proxy, and the typed fields are kept
/// while the form is open so turning the proxy off and on again does not lose them.
/// The password is never here - only the vault credential that holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyDraft {
    kind: Option<ProxyKind>,
    host: String,
    port: String,
    user: String,
    credential: Option<CredentialId>,
}

impl ProxyDraft {
    /// The form of a saved proxy, or an empty one with no proxy chosen.
    #[must_use]
    pub fn of(proxy: Option<&ProxyConfig>) -> Self {
        match proxy {
            Some(proxy) => Self {
                kind: Some(proxy.kind()),
                host: proxy.host().to_owned(),
                port: proxy.port().to_string(),
                user: proxy.user().unwrap_or_default().to_owned(),
                credential: proxy.credential_id(),
            },
            None => Self::default(),
        }
    }

    /// The chosen proxy type, or `None` for no proxy.
    #[must_use]
    pub fn kind(&self) -> Option<ProxyKind> {
        self.kind
    }

    /// Whether a proxy is chosen.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.kind.is_some()
    }

    /// Chooses the proxy type, or turns the proxy off, returning whether it changed.
    ///
    /// A port still blank or at the previous type's usual port follows the new type,
    /// so switching SOCKS5 to HTTP CONNECT does not keep 1080 by accident.
    pub fn set_kind(&mut self, kind: Option<ProxyKind>) -> bool {
        if self.kind == kind {
            return false;
        }
        if let Some(next) = kind {
            let typed = self.port.trim();
            let usual = self
                .kind
                .map(|previous| previous.default_port().to_string());
            if typed.is_empty() || usual.as_deref() == Some(typed) {
                self.port = next.default_port().to_string();
            }
        }
        self.kind = kind;
        true
    }

    /// The text of one field.
    #[must_use]
    pub fn text(&self, field: ProxyField) -> &str {
        match field {
            ProxyField::Host => &self.host,
            ProxyField::Port => &self.port,
            ProxyField::User => &self.user,
        }
    }

    /// Writes the text of one field, returning whether it changed.
    pub fn set_text(&mut self, field: ProxyField, text: impl Into<String>) -> bool {
        let slot = match field {
            ProxyField::Host => &mut self.host,
            ProxyField::Port => &mut self.port,
            ProxyField::User => &mut self.user,
        };
        let text = text.into();
        if *slot == text {
            return false;
        }
        *slot = text;
        true
    }

    /// The vault credential whose password signs in to the proxy, when one is chosen.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential
    }

    /// Chooses or clears the vault credential, returning whether it changed.
    pub fn set_credential(&mut self, id: Option<CredentialId>) -> bool {
        let changed = self.credential != id;
        self.credential = id;
        changed
    }

    /// The proxy this form describes: `None` when no type is chosen.
    ///
    /// # Errors
    ///
    /// Returns the field to change and the reason, in the window's language: a blank
    /// or spaced address, a port that is not a number in `1..=65535`, a user with
    /// spaces, or a vault password without a user to offer it for.
    pub fn build(&self) -> Result<Option<ProxyConfig>, (ProxyField, String)> {
        let Some(kind) = self.kind else {
            return Ok(None);
        };
        let ux = crate::app::copy::ux();
        let port_text = self.port.trim();
        let port = if port_text.is_empty() {
            u32::from(kind.default_port())
        } else {
            port_text.parse::<u32>().map_err(|_| {
                (
                    ProxyField::Port,
                    crate::app::copy::fill(ux.validation_port_not_number, &[("text", port_text)]),
                )
            })?
        };
        let mut config = ProxyConfig::new(kind, self.host.clone(), port)
            .map_err(|problem| proxy_problem(&problem))?;
        config
            .set_user(Some(self.user.clone()))
            .map_err(|problem| proxy_problem(&problem))?;
        if self.credential.is_some() && config.user().is_none() {
            return Err((
                ProxyField::User,
                crate::app::copy::proxy().user_needed.to_owned(),
            ));
        }
        config.set_credential_id(self.credential);
        Ok(Some(config))
    }
}

/// Names the proxy field a domain refusal belongs to, in the window's language.
fn proxy_problem(problem: &ProxyProblem) -> (ProxyField, String) {
    let ux = crate::app::copy::ux();
    match problem {
        ProxyProblem::EmptyHost => (ProxyField::Host, ux.validation_address_empty.to_owned()),
        ProxyProblem::HostContainsWhitespace => (
            ProxyField::Host,
            ux.validation_address_whitespace.to_owned(),
        ),
        ProxyProblem::PortOutOfRange { value } => (
            ProxyField::Port,
            crate::app::copy::fill(ux.validation_port_range, &[("raw", &value.to_string())]),
        ),
        ProxyProblem::UserContainsWhitespace => {
            (ProxyField::User, ux.validation_user_whitespace.to_owned())
        }
    }
}

/// One of the three numbers a connection policy is made of (R20).
///
/// The name exists so a refusal can point at the field that produced it: a page that
/// silently corrected a number would leave the user with a value they did not choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionField {
    /// How long a silent connection waits before one probe.
    KeepaliveInterval,
    /// How many probes may go unanswered before the link counts as dead.
    KeepaliveMisses,
    /// How long the machine part of an attempt may take.
    ConnectTimeout,
}

impl ConnectionField {
    /// The three fields, in the order a page lists them.
    pub const ALL: [Self; 3] = [
        Self::KeepaliveInterval,
        Self::KeepaliveMisses,
        Self::ConnectTimeout,
    ];

    /// Stable identifier, used by the selectors and the capture scenarios.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::KeepaliveInterval => "keepalive-interval",
            Self::KeepaliveMisses => "keepalive-misses",
            Self::ConnectTimeout => "connect-timeout",
        }
    }

    /// The name of the field in one language.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::KeepaliveInterval => ux.settings_keepalive_interval,
            Self::KeepaliveMisses => ux.settings_keepalive_misses,
            Self::ConnectTimeout => ux.settings_connect_timeout,
        }
    }

    /// The field a refused value belongs to.
    #[must_use]
    pub fn of_error(error: &ConnectionValueError) -> Self {
        match error {
            ConnectionValueError::KeepaliveIntervalOutOfRange { .. } => Self::KeepaliveInterval,
            ConnectionValueError::KeepaliveMaxMissesOutOfRange { .. } => Self::KeepaliveMisses,
            ConnectionValueError::ConnectTimeoutOutOfRange { .. } => Self::ConnectTimeout,
        }
    }
}

/// Why a typed connection number was refused.
///
/// The text stays in the field: the reason is shown beside it and the value in force
/// is unchanged, which is the difference between refusing a number and quietly fixing
/// it (R20).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionInputError {
    /// The field is empty.
    Missing,
    /// The text is not a whole number.
    NotANumber {
        /// What was typed.
        text: String,
    },
    /// The text is below zero.
    Negative {
        /// What was typed.
        text: String,
    },
    /// The number is outside what the SSH layer stores.
    Refused(ConnectionValueError),
}

/// Whether a saved SSH host answers what is typed in a jump picker: its name or its
/// address holds the phrase, ignoring case and the spaces around it, the way the
/// quick-connect bar matches. An empty phrase matches every host.
#[must_use]
pub fn jump_matches(host: &HostConfig, phrase: &str) -> bool {
    let phrase = phrase.trim().to_lowercase();
    phrase.is_empty()
        || host.name().to_lowercase().contains(&phrase)
        || host.address().to_lowercase().contains(&phrase)
}

/// The sentence for a refused connection value, in a language.
///
/// The domain crate words its refusals in English so they stay language-neutral; a page
/// says them in the language of the window, with the limit filled in.
#[must_use]
pub fn connection_problem_text(
    problem: &ConnectionInputError,
    locale: crate::app::copy::Locale,
) -> String {
    let ux = crate::app::copy::ux_for(locale);
    let fill = crate::app::copy::fill;
    match problem {
        ConnectionInputError::Missing => ux.connection_problem_missing.to_owned(),
        ConnectionInputError::NotANumber { text } => {
            fill(ux.connection_problem_number, &[("text", text)])
        }
        ConnectionInputError::Negative { text } => {
            fill(ux.connection_problem_negative, &[("text", text)])
        }
        ConnectionInputError::Refused(error) => match error {
            ConnectionValueError::KeepaliveIntervalOutOfRange { value, max } => fill(
                ux.connection_problem_interval,
                &[("value", &value.to_string()), ("max", &max.to_string())],
            ),
            ConnectionValueError::KeepaliveMaxMissesOutOfRange { value, max } => fill(
                ux.connection_problem_misses,
                &[("value", &value.to_string()), ("max", &max.to_string())],
            ),
            ConnectionValueError::ConnectTimeoutOutOfRange { value, max } => fill(
                ux.connection_problem_timeout,
                &[("value", &value.to_string()), ("max", &max.to_string())],
            ),
        },
    }
}

/// The refusal a field reports when a number is beyond every value this build stores.
fn beyond_any_value(field: ConnectionField) -> ConnectionValueError {
    match field {
        ConnectionField::KeepaliveInterval => ConnectionValueError::KeepaliveIntervalOutOfRange {
            value: u32::MAX,
            max: MAX_KEEPALIVE_INTERVAL_SECS,
        },
        ConnectionField::KeepaliveMisses => ConnectionValueError::KeepaliveMaxMissesOutOfRange {
            value: u32::MAX,
            max: MAX_KEEPALIVE_MAX_MISSES,
        },
        ConnectionField::ConnectTimeout => ConnectionValueError::ConnectTimeoutOutOfRange {
            value: u32::MAX,
            max: MAX_CONNECT_TIMEOUT_SECS,
        },
    }
}

/// Asks the domain whether one number is usable, without storing it.
///
/// The check is the domain's own: the setters on a host connection record validate one
/// field at a time and use exactly the bounds the saved records are read with, so a page
/// cannot accept a number a restart would refuse.
fn check_connection_value(field: ConnectionField, value: u32) -> Result<(), ConnectionInputError> {
    let mut record = HostConnection::default();
    let checked = match field {
        ConnectionField::KeepaliveInterval => record.set_keepalive_interval_secs(Some(value)),
        ConnectionField::KeepaliveMisses => record.set_keepalive_max_misses(Some(value)),
        ConnectionField::ConnectTimeout => record.set_connect_timeout_secs(Some(value)),
    };
    checked.map_err(ConnectionInputError::Refused)
}

/// Reads one field of the connection page.
///
/// Zero is a real value for the interval - OpenSSH's way of switching the probe off - and
/// is therefore not refused. A probe count or a timeout of zero is refused, because
/// neither has a meaning that could be applied.
fn parse_connection_number(
    field: ConnectionField,
    text: &str,
) -> Result<u32, ConnectionInputError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ConnectionInputError::Missing);
    }
    if text.starts_with('-') {
        return Err(ConnectionInputError::Negative {
            text: text.to_owned(),
        });
    }
    let Ok(digits) = text.parse::<u64>() else {
        return Err(ConnectionInputError::NotANumber {
            text: text.to_owned(),
        });
    };
    if digits > u64::from(u32::MAX) {
        return Err(ConnectionInputError::Refused(beyond_any_value(field)));
    }
    let value = u32::try_from(digits).unwrap_or(u32::MAX);
    check_connection_value(field, value)?;
    Ok(value)
}

/// How many seconds may pass without a reply before the connection counts as lost.
///
/// It is the interval times the probes: OpenSSH sends one probe per interval and gives up
/// after that many unanswered ones, which is what "dropped after 3 unanswered probes"
/// means in seconds (R20).
#[must_use]
pub fn detection_window_secs(interval: u32, misses: u32) -> u64 {
    u64::from(interval) * u64::from(misses)
}

/// The global keepalive and timeout numbers, as the connection page edits them (R20).
///
/// The numbers stay text while they are being typed and the page keeps the reason the
/// last one was refused, so an unreadable value is visible in the field that produced it
/// rather than replaced by a nearby one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionDraft {
    interval: String,
    misses: String,
    timeout: String,
    /// The interval to put back when keepalive is switched on after being off.
    last_interval: u32,
    error: Option<(ConnectionField, ConnectionInputError)>,
}

impl ConnectionDraft {
    /// The page's copy of the defaults in force.
    #[must_use]
    pub fn of(defaults: ConnectionDefaults) -> Self {
        let mut draft = Self {
            interval: defaults.keepalive_interval_secs().to_string(),
            misses: defaults.keepalive_max_misses().to_string(),
            timeout: defaults.connect_timeout_secs().to_string(),
            last_interval: DEFAULT_KEEPALIVE_INTERVAL_SECS,
            error: None,
        };
        draft.remember_interval();
        draft
    }

    /// The text of one field.
    #[must_use]
    pub fn text(&self, field: ConnectionField) -> &str {
        match field {
            ConnectionField::KeepaliveInterval => &self.interval,
            ConnectionField::KeepaliveMisses => &self.misses,
            ConnectionField::ConnectTimeout => &self.timeout,
        }
    }

    /// What the last edit refused, and which field it was.
    #[must_use]
    pub fn error(&self) -> Option<(ConnectionField, &ConnectionInputError)> {
        self.error
            .as_ref()
            .map(|(field, problem)| (*field, problem))
    }

    /// Replaces one field, keeping the reason if the value is unusable.
    ///
    /// Returns whether the text changed. Every field is re-read after an edit, so the
    /// reason names the field the user has to fix and goes away when it is usable.
    pub fn set_text(&mut self, field: ConnectionField, text: impl Into<String>) -> bool {
        let text = text.into();
        let slot = match field {
            ConnectionField::KeepaliveInterval => &mut self.interval,
            ConnectionField::KeepaliveMisses => &mut self.misses,
            ConnectionField::ConnectTimeout => &mut self.timeout,
        };
        if *slot == text {
            return false;
        }
        *slot = text;
        self.revalidate();
        self.remember_interval();
        true
    }

    /// Re-reads every field and keeps the first refusal, so no message outlives its fix.
    fn revalidate(&mut self) {
        self.error = ConnectionField::ALL.iter().find_map(|field| {
            parse_connection_number(*field, self.text(*field))
                .err()
                .map(|problem| (*field, problem))
        });
    }

    /// Remembers the last usable interval, so switching keepalive off and on again does
    /// not silently fall back to the documented default.
    fn remember_interval(&mut self) {
        if let Ok(value) =
            parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval)
            && value > 0
        {
            self.last_interval = value;
        }
    }

    /// Whether keepalive probes are sent at all.
    #[must_use]
    pub fn keepalive_on(&self) -> bool {
        match parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval) {
            Ok(value) => value > 0,
            Err(_) => self.last_interval > 0,
        }
    }

    /// Switches keepalive on or off, writing zero for off as OpenSSH does.
    pub fn set_keepalive(&mut self, on: bool) {
        let text = if on {
            self.last_interval.max(1).to_string()
        } else {
            "0".to_owned()
        };
        self.set_text(ConnectionField::KeepaliveInterval, text);
    }

    /// The seconds without a reply before a connection counts as lost, when keepalive is
    /// on and both numbers are usable.
    #[must_use]
    pub fn detection_window_secs(&self) -> Option<u64> {
        let interval =
            parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval).ok()?;
        if interval == 0 {
            return None;
        }
        let misses =
            parse_connection_number(ConnectionField::KeepaliveMisses, &self.misses).ok()?;
        Some(detection_window_secs(interval, misses))
    }

    /// The defaults these fields describe.
    ///
    /// # Errors
    ///
    /// Returns the field and the reason when any of the three is unusable. Nothing is
    /// corrected on the way: the caller keeps editing the same text.
    pub fn resolve(&self) -> Result<ConnectionDefaults, (ConnectionField, ConnectionInputError)> {
        let interval = parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval)
            .map_err(|problem| (ConnectionField::KeepaliveInterval, problem))?;
        let misses = parse_connection_number(ConnectionField::KeepaliveMisses, &self.misses)
            .map_err(|problem| (ConnectionField::KeepaliveMisses, problem))?;
        let timeout = parse_connection_number(ConnectionField::ConnectTimeout, &self.timeout)
            .map_err(|problem| (ConnectionField::ConnectTimeout, problem))?;
        ConnectionDefaults::new(interval, misses, timeout).map_err(|error| {
            (
                ConnectionField::of_error(&error),
                ConnectionInputError::Refused(error),
            )
        })
    }
}

/// What one host says about its own keepalive (R20).
///
/// The three states are kept apart because they mean different things: inheriting
/// follows the global default wherever it goes, off keeps the default from applying at
/// all, and an override states its own numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionChoice {
    /// Nothing is stored; the global default applies.
    Inherit,
    /// This host sends no keepalive probe.
    Off,
    /// This host states its own interval, probe count and timeout.
    Override,
}

impl ConnectionChoice {
    /// The three choices, in the order the form offers them.
    pub const ALL: [Self; 3] = [Self::Inherit, Self::Off, Self::Override];

    /// Stable identifier, used by the selectors and the capture scenarios.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Off => "off",
            Self::Override => "override",
        }
    }

    /// The choice in one language.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::Inherit => ux.host_connection_inherit,
            Self::Off => ux.host_connection_off,
            Self::Override => ux.host_connection_override,
        }
    }
}

/// One host's keepalive choice, as the host form edits it.
///
/// The override numbers start from what the host would be dialled with today - its own
/// value where it states one, the global default otherwise - so choosing "override" on a
/// host that inherits does not silently change what it does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostConnectionDraft {
    choice: ConnectionChoice,
    interval: String,
    misses: String,
    timeout: String,
    last_interval: u32,
    error: Option<(ConnectionField, ConnectionInputError)>,
}

impl HostConnectionDraft {
    /// The form's copy of one host's record, resolved against the global defaults.
    #[must_use]
    pub fn of(record: Option<HostConnection>, defaults: ConnectionDefaults) -> Self {
        let stated = record.unwrap_or_default();
        let choice = match stated.keepalive_interval_secs() {
            // Off is the whole record that turns every keepalive field off. A host that
            // turns probing off but states its own timeout is an override, and reading it
            // as Off would drop that timeout when the form is saved (R20).
            Some(0)
                if stated.keepalive_max_misses().is_none()
                    && stated.connect_timeout_secs().is_none() =>
            {
                ConnectionChoice::Off
            }
            _ if !stated.is_empty() => ConnectionChoice::Override,
            _ => ConnectionChoice::Inherit,
        };
        // A host that says nothing, and a keepalive that is off everywhere, both leave the
        // override fields with no usable number to start from; the documented default is
        // the honest starting point, and the field is what changes it.
        let interval = stated.keepalive_interval_secs().unwrap_or_else(|| {
            let configured = defaults.keepalive_interval_secs();
            if configured == 0 {
                DEFAULT_KEEPALIVE_INTERVAL_SECS
            } else {
                configured
            }
        });
        Self {
            choice,
            interval: interval.to_string(),
            misses: stated
                .keepalive_max_misses()
                .unwrap_or(defaults.keepalive_max_misses())
                .to_string(),
            timeout: stated
                .connect_timeout_secs()
                .unwrap_or(defaults.connect_timeout_secs())
                .to_string(),
            last_interval: interval,
            error: None,
        }
    }

    /// The choice this form makes.
    #[must_use]
    pub fn choice(&self) -> ConnectionChoice {
        self.choice
    }

    /// Chooses inherit, off or override.
    pub fn set_choice(&mut self, choice: ConnectionChoice) -> bool {
        let changed = self.choice != choice;
        self.choice = choice;
        changed
    }

    /// The text of one override field.
    #[must_use]
    pub fn text(&self, field: ConnectionField) -> &str {
        match field {
            ConnectionField::KeepaliveInterval => &self.interval,
            ConnectionField::KeepaliveMisses => &self.misses,
            ConnectionField::ConnectTimeout => &self.timeout,
        }
    }

    /// What the last edit refused, and which field it was.
    #[must_use]
    pub fn error(&self) -> Option<(ConnectionField, &ConnectionInputError)> {
        self.error
            .as_ref()
            .map(|(field, problem)| (*field, problem))
    }

    /// Replaces one override field, keeping the reason if it is unusable.
    pub fn set_text(&mut self, field: ConnectionField, text: impl Into<String>) -> bool {
        let text = text.into();
        let slot = match field {
            ConnectionField::KeepaliveInterval => &mut self.interval,
            ConnectionField::KeepaliveMisses => &mut self.misses,
            ConnectionField::ConnectTimeout => &mut self.timeout,
        };
        if *slot == text {
            return false;
        }
        *slot = text;
        self.error = ConnectionField::ALL.iter().find_map(|field| {
            parse_connection_number(*field, self.text(*field))
                .err()
                .map(|problem| (*field, problem))
        });
        if let Ok(value) =
            parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval)
            && value > 0
        {
            self.last_interval = value;
        }
        true
    }

    /// The seconds without a reply before this connection counts as lost, while the form
    /// says keepalive is on.
    #[must_use]
    pub fn detection_window_secs(&self) -> Option<u64> {
        if self.choice != ConnectionChoice::Override {
            return None;
        }
        let interval =
            parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval).ok()?;
        if interval == 0 {
            return None;
        }
        let misses =
            parse_connection_number(ConnectionField::KeepaliveMisses, &self.misses).ok()?;
        Some(detection_window_secs(interval, misses))
    }

    /// The record this form describes: none for inherit, the switch that turns the probe
    /// off, or the three numbers.
    ///
    /// # Errors
    ///
    /// Returns the field and the reason when an override number is unusable.
    pub fn resolve(
        &self,
    ) -> Result<Option<HostConnection>, (ConnectionField, ConnectionInputError)> {
        match self.choice {
            ConnectionChoice::Inherit => Ok(None),
            ConnectionChoice::Off => Ok(Some(HostConnection::keepalive_off())),
            ConnectionChoice::Override => {
                let interval =
                    parse_connection_number(ConnectionField::KeepaliveInterval, &self.interval)
                        .map_err(|problem| (ConnectionField::KeepaliveInterval, problem))?;
                let misses =
                    parse_connection_number(ConnectionField::KeepaliveMisses, &self.misses)
                        .map_err(|problem| (ConnectionField::KeepaliveMisses, problem))?;
                let timeout =
                    parse_connection_number(ConnectionField::ConnectTimeout, &self.timeout)
                        .map_err(|problem| (ConnectionField::ConnectTimeout, problem))?;
                HostConnection::new(Some(interval), Some(misses), Some(timeout))
                    .map(Some)
                    .map_err(|error| {
                        (
                            ConnectionField::of_error(&error),
                            ConnectionInputError::Refused(error),
                        )
                    })
            }
        }
    }
}

/// The text of one host form.
///
/// The values stay text until the form is saved: a port of "0" has to be visible in
/// the field that produced it, so the editor keeps the text and asks the domain
/// whether it is usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDraft {
    editing: Option<HostId>,
    name: String,
    address: String,
    port: String,
    user: String,
    group: String,
    tags: String,
    identity: String,
    /// How the host signs in.
    auth: AuthMethodKind,
    /// The vault key the host signs in with, when the method is the vault's.
    ///
    /// Kept as the stable identifier only: the key body stays in the vault and is
    /// read for one attempt at a time. A method change that cannot read it drops
    /// the reference, exactly as the host record does.
    managed_key: Option<KeyId>,
    /// The shared vault credential the host signs in with, when it uses one.
    ///
    /// A credential here wins over a typed or remembered password: the host names
    /// the record, and every host that names it shares the one password.
    credential: Option<CredentialId>,
    /// Whether the password or passphrase is kept in the system credential store.
    remember: bool,
    /// Whether the store already holds one for this host, so an empty field keeps it.
    has_saved_secret: bool,
    /// The secret typed in this form; empty means "keep what is saved".
    secret: String,
    startup: String,
    /// Saved hosts to dial before this one, in order.
    jumps: Vec<HostId>,
    /// ProxyCommand template. Blank clears it and nothing is executed.
    proxy: String,
    /// The SOCKS5 or HTTP CONNECT proxy the first hop is dialled through (R5).
    ///
    /// Never together with a ProxyCommand: the form turns one off while the other is
    /// set, and the record refuses both.
    proxy_server: ProxyDraft,
    /// The protocol this host's transfers start with (R10).
    ///
    /// SFTP unless changed here. A single transfer may still choose the other one; that
    /// choice belongs to the task and does not change this host.
    protocol: TransferProtocol,
    /// How new sessions to this host forward X11 (R11).
    ///
    /// Off unless chosen here. A single connection may still choose another mode; that
    /// choice belongs to the attempt and does not change this host.
    x11: X11Forwarding,
    /// Whether new sessions to this host forward the local SSH agent (R1).
    ///
    /// Off by default so local keys are never exposed unless explicitly enabled.
    forward_agent: bool,
    /// Whether SSH sessions to this host type the shell integration bootstrap at
    /// their first prompt (R1). Off by default.
    shell_integration: bool,
    /// Optional per-host SSH transport security profile override (R2).
    /// `None` inherits the global security profile preference.
    security_profile: Option<SshSecurityProfile>,
    auto_reconnect: Option<shellune_core::AutoReconnectConfig>,
    /// What this host says about its own keepalive and timeout (R20).
    ///
    /// The record the form opened with is kept beside the three-state choice, so the
    /// numbers an override starts from can be refreshed once the preferences are known.
    connection: HostConnectionDraft,
    connection_record: Option<HostConnection>,
    /// The login script, step by step, as the form's step editor left it (R3).
    login_script: Vec<shellune_core::LoginStep>,
    /// This host's own triggers, as the form's trigger editor left them (R3).
    triggers: Vec<shellune_core::Trigger>,
}

impl HostDraft {
    /// An empty form for a new host.
    #[must_use]
    pub fn create() -> Self {
        Self {
            editing: None,
            name: String::new(),
            address: String::new(),
            port: Port::DEFAULT.to_string(),
            user: String::new(),
            group: String::new(),
            tags: String::new(),
            identity: String::new(),
            // A new host signs in the way most servers expect without being told: the
            // agent, the usual keys, then a password if one is typed.
            auth: AuthMethodKind::Auto,
            managed_key: None,
            credential: None,
            remember: true,
            has_saved_secret: false,
            secret: String::new(),
            startup: String::new(),
            jumps: Vec::new(),
            proxy: String::new(),
            proxy_server: ProxyDraft::default(),
            protocol: TransferProtocol::Sftp,
            x11: X11Forwarding::Off,
            forward_agent: false,
            shell_integration: false,
            security_profile: None,
            auto_reconnect: None,
            connection: HostConnectionDraft::of(None, ConnectionDefaults::default()),
            connection_record: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
        }
    }

    /// A form filled with a saved host.
    #[must_use]
    pub fn edit(host: &HostConfig) -> Self {
        Self {
            editing: Some(host.id()),
            name: host.name().to_owned(),
            address: host.address().to_owned(),
            port: host.port().to_string(),
            user: host.user().to_owned(),
            // A host in a nested group stores only its path; the label field is what an
            // earlier build wrote. Showing the canonical path keeps the form honest and
            // saving it cannot flatten the host into a look-alike group (R4, ADR-8).
            group: host
                .group_path()
                .map(|path| path.to_string())
                .or_else(|| host.group().map(str::to_owned))
                .unwrap_or_default(),
            tags: host.tags().join(", "),
            identity: host.identity_file().unwrap_or_default().to_owned(),
            // A host saved before the choice existed signs in with its key when it has
            // one, and with a password otherwise, which is what its form offered.
            auth: host.auth().unwrap_or(if host.identity_file().is_some() {
                AuthMethodKind::KeyFile
            } else {
                AuthMethodKind::Password
            }),
            // A host that names a vault record keeps naming it: the reference is
            // the stable part, not the secret behind it.
            managed_key: host.managed_key_id(),
            credential: host.credential_id(),
            remember: host.remembers_secret() || host.auth().is_none(),
            has_saved_secret: host.remembers_secret(),
            secret: String::new(),
            startup: host.startup_command().unwrap_or_default().to_owned(),
            jumps: host.jumps().to_vec(),
            proxy: host.proxy_command().unwrap_or_default().to_owned(),
            proxy_server: ProxyDraft::of(host.proxy()),
            protocol: host.transfer_protocol(),
            x11: host.x11(),
            forward_agent: host.forward_agent(),
            shell_integration: host.shell_integration(),
            security_profile: host.security_profile(),
            auto_reconnect: host.auto_reconnect(),
            connection: HostConnectionDraft::of(host.connection(), ConnectionDefaults::default()),
            connection_record: host.connection(),
            login_script: host.login_script().to_vec(),
            triggers: host.triggers().to_vec(),
        }
    }

    /// The login script the form holds (R3).
    #[must_use]
    pub fn login_script(&self) -> &[shellune_core::LoginStep] {
        &self.login_script
    }

    /// Replaces the login script; returns whether it changed.
    pub fn set_login_script(&mut self, steps: Vec<shellune_core::LoginStep>) -> bool {
        let changed = self.login_script != steps;
        self.login_script = steps;
        changed
    }

    /// The host's own triggers the form holds (R3).
    #[must_use]
    pub fn triggers(&self) -> &[shellune_core::Trigger] {
        &self.triggers
    }

    /// Replaces the host's own triggers; returns whether they changed.
    pub fn set_triggers(&mut self, triggers: Vec<shellune_core::Trigger>) -> bool {
        let changed = self.triggers != triggers;
        self.triggers = triggers;
        changed
    }

    /// The protocol this host's transfers start with.
    #[must_use]
    pub fn protocol(&self) -> TransferProtocol {
        self.protocol
    }

    /// Chooses the protocol this host's transfers start with, returning whether it changed.
    pub fn set_protocol(&mut self, protocol: TransferProtocol) -> bool {
        let changed = self.protocol != protocol;
        self.protocol = protocol;
        changed
    }

    /// How new sessions to this host forward X11.
    #[must_use]
    pub fn x11(&self) -> X11Forwarding {
        self.x11
    }

    /// Chooses the X11 mode of new sessions, returning whether it changed.
    pub fn set_x11(&mut self, mode: X11Forwarding) -> bool {
        let changed = self.x11 != mode;
        self.x11 = mode;
        changed
    }

    /// Whether new sessions to this host forward the local SSH agent (R1).
    #[must_use]
    pub fn forward_agent(&self) -> bool {
        self.forward_agent
    }

    /// Enables or disables SSH agent forwarding for this host, returning whether it changed.
    pub fn set_forward_agent(&mut self, forward: bool) -> bool {
        let changed = self.forward_agent != forward;
        self.forward_agent = forward;
        changed
    }

    /// Whether SSH sessions to this host load the shell integration (R1).
    #[must_use]
    pub fn shell_integration(&self) -> bool {
        self.shell_integration
    }

    /// Turns the remote shell integration on or off, returning whether it changed.
    pub fn set_shell_integration(&mut self, on: bool) -> bool {
        let changed = self.shell_integration != on;
        self.shell_integration = on;
        changed
    }

    /// Optional per-host automatic reconnect override (`None` inherits global) (R10).
    #[must_use]
    pub fn auto_reconnect(&self) -> Option<shellune_core::AutoReconnectConfig> {
        self.auto_reconnect
    }

    /// Sets the per-host automatic reconnect override, returning whether it changed.
    pub fn set_auto_reconnect(
        &mut self,
        config: Option<shellune_core::AutoReconnectConfig>,
    ) -> bool {
        let normalized = config.map(shellune_core::AutoReconnectConfig::normalized);
        let changed = self.auto_reconnect != normalized;
        self.auto_reconnect = normalized;
        changed
    }

    /// Optional per-host SSH transport security profile override (`None` inherits global) (R2).
    #[must_use]
    pub fn security_profile(&self) -> Option<SshSecurityProfile> {
        self.security_profile
    }

    /// Sets the per-host SSH transport security profile override, returning whether it changed.
    pub fn set_security_profile(&mut self, profile: Option<SshSecurityProfile>) -> bool {
        let changed = self.security_profile != profile;
        self.security_profile = profile;
        changed
    }

    /// This host's keepalive choice, as the form edits it (R20).
    #[must_use]
    pub fn connection(&self) -> &HostConnectionDraft {
        &self.connection
    }

    /// The keepalive choice, to be changed by the form.
    pub fn connection_mut(&mut self) -> &mut HostConnectionDraft {
        &mut self.connection
    }

    /// Re-reads the numbers a host that inherits would be dialled with.
    ///
    /// The form is built before the preferences are known in some paths, so the override
    /// fields are refreshed once from the defaults in force instead of being frozen at
    /// construction. Nothing the user typed is involved: this runs while the form opens.
    pub fn refresh_connection_defaults(&mut self, defaults: ConnectionDefaults) {
        self.connection = HostConnectionDraft::of(self.connection_record, defaults);
    }

    /// How the host signs in.
    #[must_use]
    pub fn auth(&self) -> AuthMethodKind {
        self.auth
    }

    /// Chooses how the host signs in, returning whether it changed.
    pub fn set_auth(&mut self, auth: AuthMethodKind) -> bool {
        let changed = self.auth != auth;
        self.auth = auth;
        if changed {
            // The same clearing rule the host record itself applies: a method that
            // cannot read a reference does not keep it (ADR-1).
            if auth != AuthMethodKind::ManagedKey {
                self.managed_key = None;
            }
            if auth != AuthMethodKind::Password {
                self.credential = None;
            }
        }
        changed
    }

    /// The vault key this host signs in with, when the method is the vault's.
    #[must_use]
    pub fn managed_key_id(&self) -> Option<KeyId> {
        (self.auth == AuthMethodKind::ManagedKey)
            .then_some(self.managed_key)
            .flatten()
    }

    /// Chooses the vault key this host signs in with. Ignored for any method but
    /// the vault's, so a stale choice cannot survive a method change.
    pub fn set_managed_key(&mut self, id: Option<KeyId>) -> bool {
        if self.auth != AuthMethodKind::ManagedKey {
            return false;
        }
        let changed = self.managed_key != id;
        self.managed_key = id;
        changed
    }

    /// The shared vault credential this host signs in with, when it uses one.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        (self.auth == AuthMethodKind::Password)
            .then_some(self.credential)
            .flatten()
    }

    /// Chooses the shared vault credential this host signs in with. Ignored for
    /// any method but the password one.
    pub fn set_credential(&mut self, id: Option<CredentialId>) -> bool {
        if self.auth != AuthMethodKind::Password {
            return false;
        }
        let changed = self.credential != id;
        self.credential = id;
        changed
    }

    /// Whether the secret of this method is to be remembered.
    #[must_use]
    pub fn remember(&self) -> bool {
        self.remember
    }

    pub fn set_remember(&mut self, remember: bool) {
        self.remember = remember;
    }

    /// Whether the system store already holds this host's secret.
    #[must_use]
    pub fn has_saved_secret(&self) -> bool {
        self.has_saved_secret
    }

    /// Whether the chosen method reads a password or a passphrase.
    ///
    /// A shared credential of the vault is not a gap in the form: the vault holds
    /// the password, so nothing is asked for and nothing is remembered in the
    /// system store.
    #[must_use]
    pub fn needs_secret(&self) -> bool {
        (self.auth.needs_password() && self.credential.is_none())
            || self.auth.needs_passphrase()
            || self.auth == AuthMethodKind::Auto
    }

    /// Whether any of the settings the dialog folds away differs from its default.
    ///
    /// A host that uses one of them opens with the section unfolded, so nothing it
    /// relies on is hidden from the person editing it.
    #[cfg(test)]
    #[must_use]
    pub fn has_advanced(&self) -> bool {
        !self.jumps.is_empty()
            || !self.proxy.trim().is_empty()
            || self.proxy_server.is_set()
            || !self.startup.trim().is_empty()
            || self.protocol != TransferProtocol::Sftp
            || self.x11 != X11Forwarding::Off
            || self.forward_agent
            || self.shell_integration
            || self.security_profile.is_some()
            || self.auto_reconnect.is_some()
            || !self.login_script.is_empty()
            || !self.triggers.is_empty()
            || self.connection.choice() != ConnectionChoice::Inherit
    }

    /// Splits an address typed the way `ssh` takes it - `user@host:port` - into its
    /// fields, returning whether it did.
    ///
    /// The user and the port are only taken when their own fields are still at their
    /// starting values, so a paste never overwrites something typed on purpose. An
    /// IPv6 literal (more than one colon, or brackets) is left as it is.
    pub fn split_address(&mut self) -> bool {
        let text = self.address.trim().to_owned();
        let (user, rest) = match text.split_once('@') {
            Some((user, rest)) if !user.is_empty() && !rest.is_empty() => {
                (Some(user.to_owned()), rest.to_owned())
            }
            _ => (None, text.clone()),
        };
        let (host, port) = match rest.rsplit_once(':') {
            Some((host, port))
                if !host.contains(':')
                    && !host.starts_with('[')
                    && !host.is_empty()
                    && !port.is_empty()
                    && port.chars().all(|ch| ch.is_ascii_digit()) =>
            {
                (host.to_owned(), Some(port.to_owned()))
            }
            _ => (rest, None),
        };
        if user.is_none() && port.is_none() {
            return false;
        }
        self.address = host;
        if let Some(user) = user
            && self.user.trim().is_empty()
        {
            self.user = user;
        }
        if let Some(port) = port
            && self.port == Port::DEFAULT.to_string()
        {
            self.port = port;
        }
        true
    }

    /// The name the host is saved under: the typed one, or its address when the name
    /// was left empty - a host is usually called what it is reached by.
    fn effective_name(&self) -> String {
        if self.name.trim().is_empty() {
            self.address.trim().to_owned()
        } else {
            self.name.clone()
        }
    }

    /// Whether the form will keep a secret in the system store when saved.
    ///
    /// Only when there is one to keep: a secret typed now, or one already saved. A
    /// host saved with the box ticked and nothing typed signs in by asking, which is
    /// what "save it now, type the password when connecting" needs.
    #[must_use]
    pub fn keeps_secret(&self) -> bool {
        self.needs_secret() && self.remember && (!self.secret.is_empty() || self.has_saved_secret)
    }

    /// The secret typed in this form, when one was typed.
    #[must_use]
    pub fn typed_secret(&self) -> Option<&str> {
        (!self.secret.is_empty()).then_some(self.secret.as_str())
    }

    /// Forgets the typed secret, once it has been handed to the store.
    pub fn clear_secret(&mut self) {
        let _wipe = shellune_core::SecretString::new(std::mem::take(&mut self.secret));
    }

    /// The host this form changes, when it is not a new one.
    #[must_use]
    pub fn editing(&self) -> Option<HostId> {
        self.editing
    }

    /// The current text of one field.
    #[must_use]
    pub fn text(&self, field: HostField) -> &str {
        match field {
            HostField::Name => &self.name,
            HostField::Address => &self.address,
            HostField::Port => &self.port,
            HostField::User => &self.user,
            HostField::Group => &self.group,
            HostField::Tags => &self.tags,
            HostField::IdentityFile => &self.identity,
            HostField::Secret => &self.secret,
            HostField::StartupCommand => &self.startup,
            HostField::ProxyCommand => &self.proxy,
            HostField::ProxyHost => self.proxy_server.text(ProxyField::Host),
            HostField::ProxyPort => self.proxy_server.text(ProxyField::Port),
            HostField::ProxyUser => self.proxy_server.text(ProxyField::User),
        }
    }

    /// The proxy this host's first hop is dialled through, as the form holds it (R5).
    #[must_use]
    pub fn proxy(&self) -> &ProxyDraft {
        &self.proxy_server
    }

    /// The proxy, to be changed by the form.
    pub fn proxy_mut(&mut self) -> &mut ProxyDraft {
        &mut self.proxy_server
    }

    /// Whether the form holds both a proxy and a ProxyCommand, which cannot be saved.
    #[must_use]
    pub fn proxy_command_conflicts(&self) -> bool {
        self.proxy_server.is_set() && !self.proxy.trim().is_empty()
    }

    /// Replaces the text of one field, returning whether it changed.
    pub fn set_text(&mut self, field: HostField, text: impl Into<String>) -> bool {
        if let Some(proxy) = field.proxy_field() {
            return self.proxy_server.set_text(proxy, text);
        }
        let slot = match field {
            HostField::Name => &mut self.name,
            HostField::Address => &mut self.address,
            HostField::Port => &mut self.port,
            HostField::User => &mut self.user,
            HostField::Group => &mut self.group,
            HostField::Tags => &mut self.tags,
            HostField::IdentityFile => &mut self.identity,
            HostField::Secret => &mut self.secret,
            HostField::StartupCommand => &mut self.startup,
            HostField::ProxyCommand => &mut self.proxy,
            HostField::ProxyHost | HostField::ProxyPort | HostField::ProxyUser => return false,
        };
        let text = text.into();
        if *slot == text {
            return false;
        }
        *slot = text;
        true
    }

    /// Turns this form into a copy of a saved host (R9).
    ///
    /// The copy keeps every editable field, gets the name the caller chose, and holds
    /// no identifier, so saving it creates a new record. Nothing here carries a
    /// credential: the copy's identifier is one the credential store has never seen,
    /// and the field a secret would be typed into starts empty.
    pub fn rename_for_copy(&mut self, name: &str) {
        self.editing = None;
        self.name = name.to_owned();
        self.has_saved_secret = false;
        self.secret.clear();
    }

    /// Identifies the first field whose current text would be refused on save, in form order.
    #[must_use]
    pub fn first_problem(
        &self,
        existing: Option<&HostConfig>,
    ) -> Option<(Result<HostField, ConnectionField>, String)> {
        let address_trimmed = self.address.trim();
        if address_trimmed.is_empty() || address_trimmed.chars().any(char::is_whitespace) {
            let mut probe = existing.cloned().unwrap_or_else(|| {
                HostConfig::new("probe", "probe", 22, "probe").expect("valid probe")
            });
            if let Err(err) = probe.set_address(self.address.clone()) {
                return Some((Ok(HostField::Address), localized_host_error(&err)));
            }
        }
        if let Err(reason) = parse_port(&self.port) {
            return Some((Ok(HostField::Port), reason));
        }
        let user_trimmed = self.user.trim();
        if user_trimmed.is_empty() || user_trimmed.chars().any(char::is_whitespace) {
            let mut probe = existing.cloned().unwrap_or_else(|| {
                HostConfig::new("probe", "probe", 22, "probe").expect("valid probe")
            });
            if let Err(err) = probe.set_user(self.user.clone()) {
                return Some((Ok(HostField::User), localized_host_error(&err)));
            }
        }
        let effective = self.effective_name();
        if effective.trim().is_empty() {
            let mut probe = existing.cloned().unwrap_or_else(|| {
                HostConfig::new("probe", "probe", 22, "probe").expect("valid probe")
            });
            if let Err(err) = probe.set_name(effective) {
                return Some((Ok(HostField::Name), localized_host_error(&err)));
            }
        }
        let group_trimmed = self.group.trim();
        if !group_trimmed.is_empty()
            && let Err(err) = GroupPath::parse(group_trimmed)
        {
            return Some((Ok(HostField::Group), localized_group_error(&err)));
        }
        if let Err(err) = shellune_core::normalize_host_tags(parse_host_tags_input(&self.tags)) {
            return Some((Ok(HostField::Tags), localized_host_error(&err)));
        }
        // A proxy and a ProxyCommand are two ways out of this machine; the form keeps
        // only one (R5).
        if self.proxy_command_conflicts() {
            return Some((Ok(HostField::ProxyCommand), proxy_conflict_text()));
        }
        if let Err((field, reason)) = self.proxy_server.build() {
            return Some((Ok(field.host_field()), reason));
        }
        if let Err((field, problem)) = self.connection.resolve() {
            return Some((Err(field), connection_refusal(field, &problem)));
        }
        None
    }

    /// The validated change this form describes.
    ///
    /// # Errors
    ///
    /// Returns the reason the domain rejected the values: an empty name, address or
    /// user, an address with whitespace, or a port outside `1..=65535`. The text is
    /// not changed, so the user can correct the field that was refused.
    pub fn build(&self, existing: Option<&HostConfig>) -> Result<HostEdit, String> {
        let port = parse_port(&self.port)?;
        match existing {
            Some(saved) => {
                let mut host = saved.clone();
                host.set_name(self.effective_name())
                    .map_err(|error| localized_host_error(&error))?;
                host.set_address(self.address.clone())
                    .map_err(|error| localized_host_error(&error))?;
                host.set_port(u32::from(port.get()))
                    .map_err(|error| localized_host_error(&error))?;
                host.set_user(self.user.clone())
                    .map_err(|error| localized_host_error(&error))?;
                self.apply_group(&mut host)?;
                self.apply_tags(&mut host)?;
                // A blank field clears the path instead of storing an empty string, and
                // the value is only ever the path to the key.
                host.set_identity_file(self.identity_for_method());
                self.apply_sign_in(&mut host);
                self.apply_route(&mut host)?;
                self.apply_connection(&mut host)?;
                self.apply_automation(&mut host)?;
                Ok(HostEdit::replace(host))
            }
            None => {
                let mut host = HostConfig::new(
                    self.effective_name(),
                    self.address.clone(),
                    port.get(),
                    self.user.clone(),
                )
                .map_err(|error| localized_host_error(&error))?;
                self.apply_group(&mut host)?;
                self.apply_tags(&mut host)?;
                host.set_identity_file(self.identity_for_method());
                self.apply_sign_in(&mut host);
                self.apply_route(&mut host)?;
                self.apply_connection(&mut host)?;
                self.apply_automation(&mut host)?;
                Ok(HostEdit::create(host))
            }
        }
    }

    /// Writes the login script and the host's own triggers (R3).
    ///
    /// A refusal is worded in the window's language, like the automation editors say it.
    fn apply_automation(&self, host: &mut HostConfig) -> Result<(), String> {
        let locale = crate::app::copy::Locale::current();
        let say = |problem: shellune_core::AutomationProblem| {
            crate::app::copy::automation_problem_text(&problem, locale)
        };
        host.set_login_script(self.login_script.clone())
            .map_err(say)?;
        host.set_triggers(self.triggers.clone()).map_err(say)
    }

    /// Applies the group field as the canonical path it names.
    ///
    /// A blank field means no group; anything else is parsed with the same rules the
    /// group tree uses, so `Prod/Web` is two levels rather than one label containing a
    /// separator (ADR-8). The reason is the form's message when the path is refused.
    fn apply_group(&self, host: &mut HostConfig) -> Result<(), String> {
        let text = self.group.trim();
        if text.is_empty() {
            host.set_group_path(None);
            return Ok(());
        }
        let path = GroupPath::parse(text).map_err(|error| localized_group_error(&error))?;
        host.set_group_path(Some(path));
        Ok(())
    }

    fn apply_tags(&self, host: &mut HostConfig) -> Result<(), String> {
        host.set_tags(parse_host_tags_input(&self.tags))
            .map_err(|error| localized_host_error(&error))
    }

    /// The jump hosts, in dial order.
    #[must_use]
    pub fn jumps(&self) -> &[HostId] {
        &self.jumps
    }

    /// Adds a saved host to the end of the jump chain.
    ///
    /// The host being edited is not added, and a hop already in the list is not repeated.
    pub fn add_jump(&mut self, id: HostId) -> bool {
        if self.editing == Some(id) || self.jumps.contains(&id) {
            return false;
        }
        self.jumps.push(id);
        true
    }

    /// The saved SSH hosts the jump picker offers for `phrase`, in saved order.
    ///
    /// `hosts` is the book's SSH hosts: a jump is an SSH hop, so a desktop or serial
    /// record is never offered. The host being edited and the hops already in the chain
    /// are left out, which is what [`Self::add_jump`] would refuse anyway. A phrase
    /// narrows the list to the hosts whose name or address holds it, ignoring case, the
    /// way the quick-connect bar matches; an empty phrase offers every candidate.
    #[must_use]
    pub fn jump_candidates(&self, hosts: &[HostConfig], phrase: &str) -> Vec<HostId> {
        hosts
            .iter()
            .filter(|host| self.editing != Some(host.id()) && !self.jumps.contains(&host.id()))
            .filter(|host| jump_matches(host, phrase))
            .map(HostConfig::id)
            .collect()
    }

    /// Removes the hop at `index`.
    pub fn remove_jump(&mut self, index: usize) {
        if index < self.jumps.len() {
            self.jumps.remove(index);
        }
    }

    /// Moves the hop at `index` one place up or down.
    pub fn move_jump(&mut self, index: usize, up: bool) {
        let Some(next) = (if up {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        }) else {
            return;
        };
        if next < self.jumps.len() {
            self.jumps.swap(index, next);
        }
    }

    /// Whether the form currently asks for both a jump chain and a ProxyCommand.
    #[must_use]
    pub fn proxy_conflicts(&self) -> bool {
        !self.jumps.is_empty() && !self.proxy.trim().is_empty()
    }

    /// Writes the jump chain, the ProxyCommand, the copy protocol and the X11 mode.
    ///
    /// A blank command clears it, and the SFTP default is stored as no choice at all, so
    /// a host that was never changed around these fields keeps the record it had.
    ///
    /// A ProxyCommand on a host that already has a proxy is refused (R5), with the
    /// reason the form shows.
    fn apply_route(&self, host: &mut HostConfig) -> Result<(), String> {
        let proxy = self.proxy_server.build().map_err(|(_, reason)| reason)?;
        host.set_jumps(self.jumps.iter().copied());
        // The saved proxy is dropped first, so the form's ProxyCommand and proxy are
        // checked against each other rather than against what the record had.
        host.set_proxy(None)
            .map_err(|error| localized_host_error(&error))?;
        host.set_proxy_command(Some(self.proxy.clone()))
            .map_err(|error| localized_host_error(&error))?;
        host.set_proxy(proxy)
            .map_err(|error| localized_host_error(&error))?;
        host.set_transfer_protocol(self.protocol);
        host.set_x11(self.x11);
        host.set_forward_agent(self.forward_agent);
        host.set_shell_integration(self.shell_integration);
        host.set_security_profile(self.security_profile);
        host.set_auto_reconnect(self.auto_reconnect);
        Ok(())
    }

    /// Writes this host's own keepalive numbers, or clears them when it inherits.
    ///
    /// A number the SSH layer would refuse is not stored and not corrected: the form
    /// stays open with the reason, exactly like a port outside 1-65535 (R20).
    fn apply_connection(&self, host: &mut HostConfig) -> Result<(), String> {
        let record = self
            .connection
            .resolve()
            .map_err(|(field, problem)| connection_refusal(field, &problem))?;
        host.set_connection(record);
        Ok(())
    }

    /// The key path to store: kept only for a method that reads a key file.
    fn identity_for_method(&self) -> Option<String> {
        self.auth.needs_key_path().then(|| self.identity.clone())
    }

    /// Writes the sign-in choice and the startup command into a record.
    fn apply_sign_in(&self, host: &mut HostConfig) {
        // The references are written after the method: `set_auth` clears the ones
        // the method cannot read, and only a method that can read one gets it back.
        host.set_auth(Some(self.auth));
        if self.auth == AuthMethodKind::ManagedKey {
            host.set_managed_key_id(self.managed_key);
        }
        if self.auth == AuthMethodKind::Password {
            host.set_credential_id(self.credential);
        }
        host.set_remember_secret(self.keeps_secret());
        host.set_startup_command(Some(self.startup.clone()));
    }
}

/// The reason a host form's keepalive numbers were refused, in the active language.
fn connection_refusal(field: ConnectionField, problem: &ConnectionInputError) -> String {
    let locale = crate::app::copy::Locale::current();
    let ux = crate::app::copy::ux_for(locale);
    let detail = connection_problem_text(problem, locale);
    format!("{}: {detail}", field.label(ux))
}

/// Localizes a domain SSH host validation error into the active window language.
fn localized_host_error(error: &shellune_core::HostValidationError) -> String {
    let ux = crate::app::copy::ux();
    match error {
        shellune_core::HostValidationError::EmptyName => ux.validation_name_empty.to_owned(),
        shellune_core::HostValidationError::EmptyAddress => ux.validation_address_empty.to_owned(),
        shellune_core::HostValidationError::AddressContainsWhitespace => {
            ux.validation_address_whitespace.to_owned()
        }
        shellune_core::HostValidationError::EmptyUser => ux.validation_user_empty.to_owned(),
        shellune_core::HostValidationError::PortOutOfRange { value } => {
            crate::app::copy::fill(ux.validation_port_range, &[("raw", &value.to_string())])
        }
        shellune_core::HostValidationError::ProxyConflict => proxy_conflict_text(),
        // A login script or trigger list the record refuses (R3).
        shellune_core::HostValidationError::Automation(problem) => {
            crate::app::copy::automation_problem_text(problem, crate::app::copy::Locale::current())
        }
        shellune_core::HostValidationError::TagTooLong { max } => {
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    format!("A tag is limited to {max} characters.")
                }
                crate::app::copy::Locale::Chinese => format!("标签最多 {max} 个字符。"),
            }
        }
        shellune_core::HostValidationError::InvalidTag => {
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    "A tag cannot contain control characters.".to_owned()
                }
                crate::app::copy::Locale::Chinese => "标签不能包含控制字符。".to_owned(),
            }
        }
        shellune_core::HostValidationError::TooManyTags { max } => {
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    format!("A host can carry at most {max} tags.")
                }
                crate::app::copy::Locale::Chinese => format!("每台主机最多 {max} 个标签。"),
            }
        }
    }
}

/// Why a host cannot keep both a proxy and a ProxyCommand (R5), in the window's language.
pub(crate) fn proxy_conflict_text() -> String {
    match crate::app::copy::Locale::current() {
        crate::app::copy::Locale::English => {
            "A host cannot use both a proxy and a ProxyCommand. Remove one of them.".to_owned()
        }
        crate::app::copy::Locale::Chinese => {
            "代理与 ProxyCommand 不能同时使用，请删除其中一项。".to_owned()
        }
    }
}

/// Localizes a group path parse error when the locale is not English, preserving
/// detailed English diagnostics in English mode.
fn localized_group_error(error: &impl std::fmt::Display) -> String {
    if crate::app::copy::Locale::current() == crate::app::copy::Locale::English {
        error.to_string()
    } else {
        crate::app::copy::ux().validation_group_invalid.to_owned()
    }
}

/// Parses the port field.
///
/// An empty field means the SSH default; anything else goes through the domain's
/// range check, which is the only place that decides whether a port is usable.
fn parse_port(text: &str) -> Result<Port, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Port::DEFAULT);
    }
    let ux = crate::app::copy::ux();
    let raw: u32 = text
        .parse()
        .map_err(|_| crate::app::copy::fill(ux.validation_port_not_number, &[("text", text)]))?;
    Port::new(raw)
        .map_err(|_| crate::app::copy::fill(ux.validation_port_range, &[("raw", &raw.to_string())]))
}

/// What the last action produced, in the words of the layer that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostsMessage {
    text: String,
    failed: bool,
}

impl HostsMessage {
    /// The text to show.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the action failed, which decides the tone.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.failed
    }
}

/// A snapshot of the connected panes offered when a host is open more than
/// once. Position in a changing list must never decide which pane gets focus.
#[derive(Debug)]
pub(crate) struct HostSessionChoice {
    pub host: HostId,
    pub panes: Vec<(shellune_core::SessionId, String)>,
    pub selected: usize,
}

/// Everything the hosts destination holds apart from the records themselves.
#[derive(Debug, Default)]
pub struct HostsPanel {
    pub(crate) session_choice: Option<HostSessionChoice>,
    view: HostView,
    /// Whether the home sidebar currently shows the vault workbench instead of the host list.
    vault: bool,
    search: String,
    /// Independent sidebar group locator query (R9): never alters host search or filters.
    group_query: String,
    draft: Option<HostDraft>,
    /// The form of a connection whose protocol is not SSH (R2, R18).
    ///
    /// One of the two drafts is open at a time: the SSH form is the one this build
    /// already had, and the other protocols have their own fields.
    protocol_draft: Option<ProtocolDraft>,
    pending_delete: Option<HostId>,
    pending_batch_delete: bool,
    message: Option<HostsMessage>,
    /// The group and status the list is narrowed to, beside the search phrase.
    filter: HostFilter,
    /// The order the list draws its records in.
    sort: HostSort,
    /// What the selection means while it grows: the current result or every host.
    scope: SelectionScope,
    /// The hosts the user picked, by identifier rather than by row (R18).
    selected: HostSelection,
    /// The groups the tree draws closed. A group starts open.
    collapsed: BTreeSet<GroupPath>,
    /// Whether the hosts without a group are drawn closed.
    ungrouped_collapsed: bool,
    /// The group being created, renamed, moved into or deleted, while its dialog is up.
    group_editor: Option<GroupEditor>,
}

impl HostsPanel {
    /// A panel showing every saved host.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current list view.
    #[must_use]
    pub fn view(&self) -> HostView {
        self.view
    }

    /// Switches the list view and clears a pending question, which belonged to what
    /// the user was looking at.
    pub fn select_view(&mut self, view: HostView) {
        if view == HostView::Recent {
            self.vault = false;
        }
        if self.view != view {
            self.view = view;
            self.pending_delete = None;
            self.pending_batch_delete = false;
        }
    }

    /// The sidebar place the list shows, read from the view and the filters.
    #[must_use]
    pub fn section(&self) -> HomeSection {
        if self.vault {
            HomeSection::Vault
        } else if self.view == HostView::Recent {
            HomeSection::Recent
        } else if let Some(group) = &self.filter.group {
            HomeSection::Group(group.clone())
        } else if self.filter.favorites {
            HomeSection::Favorites
        } else {
            HomeSection::All
        }
    }

    /// Shows one place of the sidebar: the view and the favourites and group filters
    /// are set for it together, so two places are never half-chosen at once. The
    /// status filter, the sort and the search stay as they were.
    pub fn set_section(&mut self, section: &HomeSection) {
        let (vault, view, favorites, group) = match section {
            HomeSection::All => (false, HostView::All, false, None),
            HomeSection::Favorites => (false, HostView::All, true, None),
            HomeSection::Recent => (false, HostView::Recent, false, None),
            HomeSection::Vault => (true, HostView::All, false, None),
            HomeSection::Group(path) => (false, HostView::All, false, Some(path.clone())),
        };
        self.vault = vault;
        self.select_view(view);
        self.set_favorites_filter(favorites);
        self.set_group_filter(group);
    }

    /// The order the list draws its records in.
    #[must_use]
    pub fn sort(&self) -> HostSort {
        self.sort
    }

    /// Chooses the order the list draws its records in.
    pub fn set_sort(&mut self, sort: HostSort) {
        self.sort = sort;
    }

    /// The current search phrase.
    #[must_use]
    pub fn search(&self) -> &str {
        &self.search
    }

    /// Sets the search phrase, which every view applies.
    pub fn set_search(&mut self, phrase: impl Into<String>) {
        self.search = phrase.into();
    }

    /// The independent sidebar group locator query (R9).
    #[must_use]
    pub fn group_query(&self) -> &str {
        &self.group_query
    }

    /// Sets the sidebar group locator query without touching host search, filters or sort.
    pub fn set_group_query(&mut self, query: impl Into<String>) {
        self.group_query = query.into();
    }

    /// The open form, if any.
    #[must_use]
    pub fn draft(&self) -> Option<&HostDraft> {
        self.draft.as_ref()
    }

    /// The open form, for the fields to write into.
    pub fn draft_mut(&mut self) -> Option<&mut HostDraft> {
        self.draft.as_mut()
    }

    /// Whether a form is open.
    #[cfg(test)]
    #[must_use]
    pub fn is_editing(&self) -> bool {
        self.draft.is_some()
    }

    /// Opens an empty form for a new host.
    /// Re-reads the numbers a form that inherits would be dialled with (R20).
    ///
    /// Called as the dialog opens, before anything is typed.
    pub fn apply_connection_defaults(&mut self, defaults: ConnectionDefaults) {
        if let Some(draft) = self.draft.as_mut() {
            draft.refresh_connection_defaults(defaults);
        }
    }

    pub fn open_create(&mut self) {
        self.draft = Some(HostDraft::create());
        self.protocol_draft = None;
        self.pending_delete = None;
        self.pending_batch_delete = false;
        self.clear_message();
    }

    /// Opens the form filled with a saved host.
    pub fn open_edit(&mut self, host: &HostConfig) {
        self.draft = Some(HostDraft::edit(host));
        self.protocol_draft = None;
        self.pending_delete = None;
        self.pending_batch_delete = false;
        self.clear_message();
    }

    /// The open connection form, if any.
    #[must_use]
    pub fn protocol_draft(&self) -> Option<&ProtocolDraft> {
        self.protocol_draft.as_ref()
    }

    /// The open connection form, for the fields to write into.
    pub fn protocol_draft_mut(&mut self) -> Option<&mut ProtocolDraft> {
        self.protocol_draft.as_mut()
    }

    /// Whether a form for a connection of another protocol is open.
    #[must_use]
    pub fn is_editing_connection(&self) -> bool {
        self.protocol_draft.is_some()
    }

    /// Opens the form filled with a saved connection.
    pub fn open_connection_edit(&mut self, record: &ConnectionRecord) {
        self.protocol_draft = Some(ProtocolDraft::edit(record));
        self.draft = None;
        self.pending_delete = None;
        self.clear_message();
    }

    /// Opens a copy of a saved connection as a new one (R9).
    ///
    /// The copy has a fresh identifier, no saved credential and no sign-in history; an
    /// SSH copy also drops any jump that named the copy itself.
    pub fn open_connection_copy(&mut self, record: &ConnectionRecord, suffix: &str) {
        let copy = record.duplicated();
        let name = format!("{}{suffix}", copy.name());
        match &copy {
            ConnectionRecord::Ssh(host) => {
                let mut draft = HostDraft::edit(host);
                draft.rename_for_copy(&name);
                self.draft = Some(draft);
                self.protocol_draft = None;
            }
            other => {
                let mut draft = ProtocolDraft::edit(other);
                draft.rename_for_copy(&name);
                self.protocol_draft = Some(draft);
                self.draft = None;
            }
        }
        self.pending_delete = None;
        self.clear_message();
    }

    /// Switches the open form to another protocol, keeping the name, group, address and user typed.
    ///
    /// A protocol decides which fields exist, so changing it builds the form for the
    /// new one instead of hiding fields the old one had.
    pub fn switch_protocol(&mut self, protocol: ProtocolKind) {
        let name = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.text(HostField::Name).to_owned(),
            (None, Some(draft)) => draft.text(ConnectionFormField::Name).to_owned(),
            (None, None) => String::new(),
        };
        let group = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.text(HostField::Group).to_owned(),
            (None, Some(draft)) => draft.text(ConnectionFormField::Group).to_owned(),
            (None, None) => String::new(),
        };
        let tags = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.text(HostField::Tags).to_owned(),
            (None, Some(draft)) => draft.text(ConnectionFormField::Tags).to_owned(),
            (None, None) => String::new(),
        };
        let address = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.text(HostField::Address).to_owned(),
            (None, Some(draft)) => draft.text(ConnectionFormField::Address).to_owned(),
            (None, None) => String::new(),
        };
        let user = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.text(HostField::User).to_owned(),
            (None, Some(draft)) => draft.text(ConnectionFormField::User).to_owned(),
            (None, None) => String::new(),
        };
        // The proxy is where the network is left, whichever protocol goes through it.
        let proxy = match (&self.draft, &self.protocol_draft) {
            (Some(draft), _) => draft.proxy().clone(),
            (None, Some(draft)) => draft.proxy().clone(),
            (None, None) => ProxyDraft::default(),
        };
        match protocol {
            ProtocolKind::Ssh => {
                let mut draft = HostDraft::create();
                draft.set_text(HostField::Name, name);
                draft.set_text(HostField::Group, group);
                draft.set_text(HostField::Tags, tags);
                draft.set_text(HostField::Address, address);
                draft.set_text(HostField::User, user);
                *draft.proxy_mut() = proxy;
                self.draft = Some(draft);
                self.protocol_draft = None;
            }
            other => {
                let mut draft = ProtocolDraft::create(other);
                draft.set_text(ConnectionFormField::Name, name);
                draft.set_text(ConnectionFormField::Group, group);
                draft.set_text(ConnectionFormField::Tags, tags);
                draft.set_text(ConnectionFormField::Address, address);
                draft.set_text(ConnectionFormField::User, user);
                *draft.proxy_mut() = proxy;
                self.protocol_draft = Some(draft);
                self.draft = None;
            }
        }
        self.clear_message();
    }

    /// Closes a connection form, keeping what was typed out of the records.
    pub fn close_connection_editor(&mut self) {
        self.protocol_draft = None;
    }

    /// Closes the form, keeping what was typed out of the records.
    pub fn close_editor(&mut self) {
        self.draft = None;
        self.protocol_draft = None;
    }

    /// The host the user is about to delete.
    #[must_use]
    pub fn pending_delete(&self) -> Option<HostId> {
        self.pending_delete
    }

    /// Asks the deletion question for one host.
    pub fn ask_delete(&mut self, id: HostId) {
        self.pending_delete = Some(id);
        self.draft = None;
    }

    /// Drops the deletion question without touching the records.
    pub fn cancel_delete(&mut self) {
        self.pending_delete = None;
    }

    /// Takes the confirmed deletion target.
    pub fn take_delete(&mut self) -> Option<HostId> {
        self.pending_delete.take()
    }

    /// Whether the selection's batch-deletion confirmation dialog is open.
    #[must_use]
    pub fn is_asking_batch_delete(&self) -> bool {
        self.pending_batch_delete && !self.selected.is_empty()
    }

    /// Asks the deletion question for all selected hosts.
    pub fn ask_batch_delete(&mut self) {
        if !self.selected.is_empty() {
            self.pending_batch_delete = true;
            self.pending_delete = None;
            self.draft = None;
            self.protocol_draft = None;
        }
    }

    /// Drops the batch-deletion question without touching any records.
    pub fn cancel_batch_delete(&mut self) {
        self.pending_batch_delete = false;
    }

    /// Takes the confirmed batch-deletion targets and clears the selection.
    pub fn take_batch_delete(&mut self) -> Vec<HostId> {
        if !std::mem::take(&mut self.pending_batch_delete) {
            return Vec::new();
        }
        let ids = self.selected.ids();
        self.selected.clear();
        ids
    }

    /// The last message, if any.
    #[must_use]
    pub fn message(&self) -> Option<&HostsMessage> {
        self.message.as_ref()
    }

    /// Records what the last action produced.
    pub fn set_message(&mut self, text: impl Into<String>, failed: bool) {
        self.message = Some(HostsMessage {
            text: text.into(),
            failed,
        });
    }

    /// Removes the last message.
    pub fn clear_message(&mut self) {
        self.message = None;
    }

    /// The group and status filters in force beside the search phrase.
    #[must_use]
    pub fn filter(&self) -> &HostFilter {
        &self.filter
    }

    /// Narrows the list to one group and everything inside it.
    ///
    /// The filter is a place in the tree, not a row: a group that is collapsed or
    /// hidden by the narrow layout still narrows the list, and dropping the filter is
    /// the only way back to every group.
    pub fn set_group_filter(&mut self, group: Option<GroupPath>) {
        if group.is_some() {
            self.vault = false;
        }
        if self.filter.group != group {
            self.filter.group = group;
            self.pending_delete = None;
        }
    }

    /// Narrows the list by the connection state this window already knows.
    pub fn set_status_filter(&mut self, status: HostStatusFilter) {
        if self.filter.status != status {
            self.filter.status = status;
            self.pending_delete = None;
        }
    }

    /// Narrows the list to one connection protocol, or drops that narrowing (R11).
    pub fn set_protocol_filter(&mut self, protocol: HostProtocolFilter) {
        if self.filter.protocol != protocol {
            self.filter.protocol = protocol;
            self.pending_delete = None;
        }
    }

    /// Narrows the list to hosts carrying one tag (case-insensitive), or clears it (R6).
    pub fn set_tag_filter(&mut self, tag: Option<String>) {
        let normalized = tag.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        if self.filter.tag != normalized {
            self.filter.tag = normalized;
            self.pending_delete = None;
        }
    }

    /// Narrows the list to the records marked as favourites, or drops that narrowing.
    ///
    /// It sits beside the group and the status rather than replacing either: "my
    /// favourites in Prod" is one question, and dropping the filters drops all three.
    pub fn set_favorites_filter(&mut self, favorites: bool) {
        if favorites {
            self.vault = false;
        }
        if self.filter.favorites != favorites {
            self.filter.favorites = favorites;
            self.pending_delete = None;
        }
    }

    /// Drops every narrowing filter, keeping the search phrase as it is.
    #[cfg(test)]
    pub fn clear_filters(&mut self) {
        self.filter = HostFilter::default();
    }

    /// What the selection covers while it grows.
    #[must_use]
    pub fn scope(&self) -> SelectionScope {
        self.scope
    }

    /// Chooses what a selection means: the current result, or every saved host.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_scope(&mut self, scope: SelectionScope) {
        self.scope = scope;
    }

    /// The hosts the user picked.
    #[must_use]
    pub fn selected(&self) -> &HostSelection {
        &self.selected
    }

    /// Adds or removes one host from the selection.
    ///
    /// Returns whether the host is selected afterwards.
    pub fn toggle_selected(&mut self, id: HostId) -> bool {
        self.selected.toggle(id)
    }

    /// Replaces the selection with the given hosts.
    pub fn select(&mut self, ids: impl IntoIterator<Item = HostId>) {
        self.selected.replace(ids);
    }

    /// Empties the selection.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// How many hosts are selected.
    #[must_use]
    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// Drops selected records the book no longer holds (across SSH, RDP, VNC, and Serial).
    pub fn retain_selected(&mut self, book: &HostBook) {
        let saved: Vec<HostId> = book
            .records()
            .into_iter()
            .map(|record| record.id())
            .collect();
        self.selected.retain(&saved);
    }

    /// Whether the tree draws one group open.
    #[must_use]
    pub fn is_expanded(&self, path: &GroupPath) -> bool {
        !self.collapsed.contains(path)
    }

    /// Opens or closes one group in the tree, changing only what is drawn.
    pub fn toggle_group(&mut self, path: &GroupPath) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.clone());
        }
    }

    /// Sets the tree's state for one group without toggling it.
    pub fn set_expanded(&mut self, path: &GroupPath, expanded: bool) {
        if expanded {
            self.collapsed.remove(path);
        } else {
            self.collapsed.insert(path.clone());
        }
    }

    /// The group change being asked about, while its dialog is open.
    #[must_use]
    pub fn group_editor(&self) -> Option<&GroupEditor> {
        self.group_editor.as_ref()
    }

    /// The group change being asked about, for the dialog's own fields.
    pub fn group_editor_mut(&mut self) -> Option<&mut GroupEditor> {
        self.group_editor.as_mut()
    }

    /// Opens the dialog for one group change.
    pub fn open_group_dialog(&mut self, action: GroupAction) {
        let name = match &action {
            GroupAction::Rename(path) => path.to_canonical(),
            GroupAction::CreateUnder(path) => format!("{}/", path.to_canonical()),
            GroupAction::Create => match self.section() {
                HomeSection::Group(path) => format!("{}/", path.to_canonical()),
                _ => String::new(),
            },
            _ => String::new(),
        };
        self.group_editor = Some(GroupEditor::new(action, name));
        self.draft = None;
        self.pending_delete = None;
        self.clear_message();
    }

    /// Closes the dialog, leaving the tree as it was.
    pub fn close_group_editor(&mut self) {
        self.group_editor = None;
    }

    /// The flattened rows the list draws, and the hosts the filters keep.
    ///
    /// The rows are the same for the wide window and the narrow one: the layout only
    /// decides where the group chooser is drawn. A collapsed group hides its rows but
    /// not its hosts, so the count in the header and the result the filters keep always
    /// agree.
    ///
    /// [open] reports whether this window already holds a live session for a host. It
    /// is a read of existing state, never a request: narrowing by "connected" cannot
    /// start a connection (R18).
    #[must_use]
    pub fn list(
        &self,
        book: &HostBook,
        groups: &GroupBook,
        open: &dyn Fn(HostId) -> bool,
    ) -> HostList {
        let all: Vec<HostId> = book.hosts().iter().map(HostConfig::id).collect();
        let mut matched: Vec<HostId> = book
            .hosts()
            .iter()
            .filter(|host| self.matches(book, host, open))
            .map(HostConfig::id)
            .collect();
        let kept: BTreeSet<HostId> = matched.iter().copied().collect();
        let searched: BTreeSet<HostId> = book
            .search_connections(&self.search)
            .iter()
            .map(ConnectionRecord::id)
            .collect();
        let mut connections: Vec<HostId> = book
            .connections()
            .iter()
            .filter(|record| self.matches_connection(book, record, &searched, open))
            .map(ConnectionRecord::id)
            .collect();
        let kept_connections: BTreeSet<HostId> = connections.iter().copied().collect();
        let mut rows = Vec::new();
        match self.view {
            HostView::All => {
                self.sort_ids(book, &mut matched, |id| {
                    book.host(id).map(|host| host.name().to_owned())
                });
                for id in &matched {
                    rows.push(HostListRow::Host(HostRow { id: *id }));
                }
                self.sort_ids(book, &mut connections, |id| {
                    book.connection(id).map(|record| record.name().to_owned())
                });
                for id in &connections {
                    rows.push(HostListRow::Connection(ConnectionRow { id: *id }));
                }
            }
            HostView::Recent => {
                // The recent view orders every reached record across SSH, RDP, VNC and
                // Serial newest first, while keeping `matched` scoped to SSH hosts for
                // SSH-only multi-select operations (R3, R18).
                let mut shown_hosts = Vec::new();
                let mut shown_connections = Vec::new();
                for (record, _, _) in book.recent_records() {
                    let id = record.id();
                    if record.protocol().is_ssh() {
                        if kept.contains(&id) {
                            shown_hosts.push(id);
                            rows.push(HostListRow::Host(HostRow { id }));
                        }
                    } else if kept_connections.contains(&id) {
                        shown_connections.push(id);
                        rows.push(HostListRow::Connection(ConnectionRow { id }));
                    }
                }
                matched = shown_hosts;
                connections = shown_connections;
            }
        }
        let _ = groups;
        if self.view == HostView::All && self.sort != HostSort::Saved {
            let row_id = |row: &HostListRow| match row {
                HostListRow::Host(host) => Some(host.id),
                HostListRow::Connection(conn) => Some(conn.id),
                HostListRow::Group(_) => None,
            };
            match self.sort {
                HostSort::Saved => {}
                HostSort::Name => {
                    rows.sort_by_cached_key(|row| {
                        row_id(row)
                            .and_then(|id| book.connection(id).map(|rec| rec.name().to_lowercase()))
                            .unwrap_or_default()
                    });
                }
                HostSort::LastConnected => {
                    rows.sort_by_key(|row| {
                        std::cmp::Reverse(
                            row_id(row)
                                .and_then(|id| book.recent_of(id))
                                .map_or(0, |recent| recent.last_connected_unix()),
                        )
                    });
                }
            }
        }
        let saved_connections = book.connections().len();
        let all_records: Vec<HostId> = book
            .records()
            .into_iter()
            .map(|record| record.id())
            .collect();
        let mut matched_records = Vec::with_capacity(matched.len() + connections.len());
        matched_records.extend_from_slice(&matched);
        matched_records.extend_from_slice(&connections);
        HostList {
            rows,
            matched,
            all,
            connections,
            saved_connections,
            matched_records,
            all_records,
        }
    }

    /// The group tree on its own, whatever view the list is in (R4, R18).
    ///
    /// The column that navigates the tree is not the list: it exists beside a flat view
    /// too, and it has to name the same groups with the same counts as the list would if
    /// it were grouped. That is why both are built from one function.
    #[must_use]
    pub fn group_tree(
        &self,
        book: &HostBook,
        groups: &GroupBook,
        open: &dyn Fn(HostId) -> bool,
    ) -> Vec<HostGroupRow> {
        // The tree is where the group filter is chosen, so it cannot be narrowed by it:
        // a tree that shows only the branch already chosen would leave no way to choose
        // another. The search and the status still count, because they say how much a
        // branch holds of what the rest of the page is looking at.
        //
        // A group holds every saved record that names it, of any protocol: a group that
        // only a desktop or serial connection names is still a place the sidebar has to
        // reach, and its count has to agree with the list it opens (R2, R7).
        let mut kept: BTreeSet<HostId> = book
            .hosts()
            .iter()
            .filter(|host| self.matches_without_group(book, host, open))
            .map(HostConfig::id)
            .collect();
        let searched: BTreeSet<HostId> = book
            .search_connections(&self.search)
            .iter()
            .map(ConnectionRecord::id)
            .collect();
        kept.extend(
            book.connections()
                .iter()
                .filter(|record| {
                    self.matches_connection_without_group(book, record, &searched, open)
                })
                .map(ConnectionRecord::id),
        );
        let narrow_search = !self.search.trim().is_empty();
        let mut rows = Vec::new();
        self.push_tree(&mut rows, book, groups, &kept, narrow_search);
        rows.into_iter()
            .filter_map(|row| match row {
                HostListRow::Group(group) => Some(group),
                HostListRow::Host(_) | HostListRow::Connection(_) => None,
            })
            .collect()
    }

    /// Sidebar group rows for the virtualized group tree (R9, R10).
    ///
    /// Runs in `O(G + H * depth)` using precomputed child maps and ancestor counts so
    /// hundreds of groups stay responsive. When `group_query` is non-empty, matches by
    /// segment name or full canonical path (case-insensitive), keeps all ancestors,
    /// auto-expands matched branches, ignores host-search hiding, and flags duplicate
    /// leaf names so the renderer shows their full canonical path.
    #[must_use]
    pub fn sidebar_group_rows(
        &self,
        book: &HostBook,
        groups: &GroupBook,
        open: &dyn Fn(HostId) -> bool,
    ) -> Vec<SidebarGroupRow> {
        let mut counts: std::collections::HashMap<GroupPath, usize> =
            std::collections::HashMap::new();
        for host in book.hosts() {
            if self.matches_without_group(book, host, open) {
                let mut current = host.group_path();
                while let Some(path) = current {
                    *counts.entry(path.clone()).or_insert(0) += 1;
                    current = path.parent();
                }
            }
        }
        let searched: BTreeSet<HostId> = book
            .search_connections(&self.search)
            .iter()
            .map(ConnectionRecord::id)
            .collect();
        for record in book.connections() {
            if self.matches_connection_without_group(book, record, &searched, open) {
                let mut current = record.group_path();
                while let Some(path) = current {
                    *counts.entry(path.clone()).or_insert(0) += 1;
                    current = path.parent();
                }
            }
        }

        let all_paths = drawn_paths(book, groups);
        let query = self.group_query.trim().to_lowercase();
        let query_active = !query.is_empty();
        let narrow_search = !query_active && !self.search.trim().is_empty();

        let (included, direct_matches, duplicate_leaves): (
            BTreeSet<GroupPath>,
            BTreeSet<GroupPath>,
            BTreeSet<String>,
        ) = if query_active {
            let mut direct = BTreeSet::new();
            let mut inc = BTreeSet::new();
            let mut leaf_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for path in &all_paths {
                let canonical = path.to_canonical().to_lowercase();
                if canonical.contains(&query) {
                    direct.insert(path.clone());
                    if let Some(leaf) = path.segments().last() {
                        *leaf_counts.entry(leaf.to_lowercase()).or_insert(0) += 1;
                    }
                    let mut cur = Some(path.clone());
                    while let Some(p) = cur {
                        cur = p.parent();
                        inc.insert(p);
                    }
                }
            }
            let dups = leaf_counts
                .into_iter()
                .filter(|(_, count)| *count > 1)
                .map(|(leaf, _)| leaf)
                .collect();
            (inc, direct, dups)
        } else {
            let inc: BTreeSet<GroupPath> = all_paths
                .into_iter()
                .filter(|path| !narrow_search || counts.get(path).copied().unwrap_or(0) > 0)
                .collect();
            (inc, BTreeSet::new(), BTreeSet::new())
        };

        let mut children_map: std::collections::HashMap<Option<GroupPath>, Vec<GroupPath>> =
            std::collections::HashMap::new();
        for path in &included {
            children_map
                .entry(path.parent())
                .or_default()
                .push(path.clone());
        }

        let mut rows = Vec::with_capacity(included.len());
        let mut stack: Vec<(GroupPath, usize)> = Vec::new();
        if let Some(roots) = children_map.get(&None) {
            for root in roots.iter().rev() {
                stack.push((root.clone(), 0));
            }
        }
        while let Some((path, depth)) = stack.pop() {
            let children = children_map.get(&Some(path.clone()));
            let has_children = children.is_some_and(|list| !list.is_empty());
            let expanded = query_active || self.is_expanded(&path);
            let matched = direct_matches.contains(&path);
            let show_full_path = query_active
                && matched
                && path
                    .segments()
                    .last()
                    .is_some_and(|leaf| duplicate_leaves.contains(&leaf.to_lowercase()));
            rows.push(SidebarGroupRow {
                hosts: counts.get(&path).copied().unwrap_or(0),
                path,
                depth,
                expanded,
                has_children,
                matched,
                show_full_path,
            });
            if expanded && let Some(children) = children {
                for child in children.iter().rev() {
                    stack.push((child.clone(), depth + 1));
                }
            }
        }
        rows
    }

    /// Writes the headers of the whole tree, in order.
    fn push_tree(
        &self,
        rows: &mut Vec<HostListRow>,
        book: &HostBook,
        groups: &GroupBook,
        kept: &BTreeSet<HostId>,
        narrow_search: bool,
    ) {
        let paths = drawn_paths(book, groups);
        for path in child_paths(&paths, None) {
            self.push_group(rows, &paths, book, kept, path, 0, narrow_search);
        }
        self.push_ungrouped(rows, book, kept);
    }

    /// Writes one group of the tree, its children and its own hosts.
    ///
    /// Seven arguments: the rows being written, the tree, the hosts, the ones the
    /// filters keep, the group, its depth, and whether a phrase is typed. Splitting them
    /// into a struct would only move the same fields behind a name.
    #[allow(clippy::too_many_arguments)]
    ///
    /// A group the search does not reach is left out while a phrase is typed, so the
    /// tree answers the search instead of listing every group with a zero beside it. A
    /// group that is only collapsed keeps its row and its count, because closing a
    /// group is a decision about what to see, not a filter.
    fn push_group(
        &self,
        rows: &mut Vec<HostListRow>,
        paths: &[GroupPath],
        book: &HostBook,
        kept: &BTreeSet<HostId>,
        path: GroupPath,
        depth: usize,
        narrow_search: bool,
    ) {
        let hosts = hosts_under(book, kept, &path);
        let connections = connections_under(book, kept, &path);
        if narrow_search && hosts.is_empty() && connections.is_empty() {
            return;
        }
        let expanded = self.is_expanded(&path);
        rows.push(HostListRow::Group(HostGroupRow {
            path: Some(path.clone()),
            depth,
            hosts: hosts.len() + connections.len(),
            expanded,
        }));
        if !expanded {
            return;
        }
        for child in child_paths(paths, Some(&path)) {
            self.push_group(rows, paths, book, kept, child, depth + 1, narrow_search);
        }
        for id in hosts {
            rows.push(HostListRow::Host(HostRow { id }));
        }
        for id in connections {
            rows.push(HostListRow::Connection(ConnectionRow { id }));
        }
    }

    /// Writes the hosts that belong to no group, under a header of their own.
    ///
    /// They are a real place in the list rather than a leftover: a host without a group
    /// has to be as reachable as one inside a group, and a bulk move has to be able to
    /// name them.
    fn push_ungrouped(
        &self,
        rows: &mut Vec<HostListRow>,
        book: &HostBook,
        kept: &BTreeSet<HostId>,
    ) {
        let hosts: Vec<HostId> = book
            .hosts()
            .iter()
            .filter(|host| kept.contains(&host.id()) && host.group_path().is_none())
            .map(HostConfig::id)
            .collect();
        if hosts.is_empty() {
            return;
        }
        let expanded = self.ungrouped_expanded();
        rows.push(HostListRow::Group(HostGroupRow {
            path: None,
            depth: 0,
            hosts: hosts.len(),
            expanded,
        }));
        if expanded {
            for id in hosts {
                rows.push(HostListRow::Host(HostRow { id }));
            }
        }
    }

    /// Whether the ungrouped bucket is drawn open.
    ///
    /// It has no path to store in the collapsed set, so the panel keeps its state as a
    /// flag next to the tree. It starts open, like every group.
    #[must_use]
    pub fn ungrouped_expanded(&self) -> bool {
        !self.ungrouped_collapsed
    }

    /// Opens or closes the ungrouped bucket.
    pub fn toggle_ungrouped(&mut self) {
        self.ungrouped_collapsed = !self.ungrouped_collapsed;
    }

    /// Puts the records of one kind in the order the sort asks for.
    ///
    /// The sorts are stable, so records that compare equal keep the order they were
    /// saved in: two hosts named alike, or two never reached, never swap places from one
    /// frame to the next.
    fn sort_ids(
        &self,
        book: &HostBook,
        ids: &mut [HostId],
        name: impl Fn(HostId) -> Option<String>,
    ) {
        match self.sort {
            HostSort::Saved => {}
            HostSort::Name => {
                ids.sort_by_cached_key(|id| name(*id).unwrap_or_default().to_lowercase());
            }
            HostSort::LastConnected => {
                ids.sort_by_key(|id| {
                    std::cmp::Reverse(
                        book.recent_of(*id)
                            .map_or(0, |recent| recent.last_connected_unix()),
                    )
                });
            }
        }
    }

    /// Whether one host answers the search phrase: the book's own matcher over the
    /// name, the address, the user and the group, or what the host would dial, so a
    /// typed `user@host` finds the host saved at that address (ADR-3).
    fn search_hits(&self, host: &HostConfig) -> bool {
        let needle = self.search.trim().to_lowercase();
        host_matches(host, &self.search)
            || ssh_address(host).to_lowercase().contains(&needle)
            || (!needle.is_empty()
                && host
                    .tags()
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&needle)))
    }

    /// Whether one host survives the search phrase, the group, tag and status.
    fn matches(&self, book: &HostBook, host: &HostConfig, open: &dyn Fn(HostId) -> bool) -> bool {
        if !self.search_hits(host) {
            return false;
        }
        if let Some(wanted) = &self.filter.group {
            match host.group_path() {
                Some(path) if path.starts_with(wanted) => {}
                _ => return false,
            }
        }
        self.matches_favorite(book, host.id())
            && self.matches_protocol(ProtocolKind::Ssh)
            && self.matches_tag(host)
            && self.matches_status(book, host, open)
    }

    /// Whether one host carries the active tag filter (R6).
    fn matches_tag(&self, host: &HostConfig) -> bool {
        let Some(wanted) = self.filter.tag.as_deref() else {
            return true;
        };
        host.tags()
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(wanted))
    }

    /// Whether one record survives the favourites filter: every record does while it
    /// is off, and only a marked one while it is on.
    fn matches_favorite(&self, book: &HostBook, id: HostId) -> bool {
        !self.filter.favorites || book.is_favorite(id)
    }

    /// Whether a protocol survives the protocol filter.
    fn matches_protocol(&self, protocol: ProtocolKind) -> bool {
        self.filter.protocol.matches(protocol)
    }

    /// Whether one host survives everything but the group, for the tree that chooses it.
    fn matches_without_group(
        &self,
        book: &HostBook,
        host: &HostConfig,
        open: &dyn Fn(HostId) -> bool,
    ) -> bool {
        self.search_hits(host)
            && self.matches_favorite(book, host.id())
            && self.matches_protocol(ProtocolKind::Ssh)
            && self.matches_tag(host)
            && self.matches_status(book, host, open)
    }

    /// Whether one connection of another protocol survives the search and the filters.
    ///
    /// The phrase is matched against the name, the protocol and what the connection
    /// would reach, which is what makes "rdp" or "10.0.0.9:3389" find the same row. The
    /// status filter keeps its SSH meaning: a connection of another protocol has no
    /// sign-in history yet, so it is only ever "never connected".
    fn matches_connection(
        &self,
        book: &HostBook,
        record: &ConnectionRecord,
        searched: &BTreeSet<HostId>,
        open: &dyn Fn(HostId) -> bool,
    ) -> bool {
        if let Some(wanted) = &self.filter.group {
            match record.group_path() {
                Some(path) if path.starts_with(wanted) => {}
                _ => return false,
            }
        }
        self.matches_connection_without_group(book, record, searched, open)
    }

    /// Whether one connection of another protocol survives everything but the group,
    /// for the tree that chooses it.
    fn matches_connection_without_group(
        &self,
        book: &HostBook,
        record: &ConnectionRecord,
        searched: &BTreeSet<HostId>,
        open: &dyn Fn(HostId) -> bool,
    ) -> bool {
        // The phrase is matched by the book, which is the one matcher over names,
        // protocols, tags and targets; this list only applies it to the records it draws.
        if !searched.contains(&record.id())
            || !self.matches_favorite(book, record.id())
            || !self.matches_protocol(record.protocol())
        {
            return false;
        }
        if let Some(wanted) = self.filter.tag.as_deref() {
            let wanted_lower = wanted.to_lowercase();
            if !record
                .tags()
                .iter()
                .any(|tag| tag.to_lowercase() == wanted_lower)
            {
                return false;
            }
        }
        match self.filter.status {
            HostStatusFilter::Any => true,
            HostStatusFilter::Connected => open(record.id()),
            HostStatusFilter::Recent => book.recent_of(record.id()).is_some(),
            HostStatusFilter::NeverConnected => book.recent_of(record.id()).is_none(),
        }
    }

    /// Whether one host survives the status filter.
    fn matches_status(
        &self,
        book: &HostBook,
        host: &HostConfig,
        open: &dyn Fn(HostId) -> bool,
    ) -> bool {
        match self.filter.status {
            HostStatusFilter::Any => true,
            HostStatusFilter::Connected => open(host.id()),
            HostStatusFilter::Recent => book.recent_of(host.id()).is_some(),
            HostStatusFilter::NeverConnected => book.recent_of(host.id()).is_none(),
        }
    }
}

/// Where an import reads from (R4): an SSH configuration, or the saved sessions of
/// another client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSource {
    /// An OpenSSH configuration file, chosen host by host.
    SshConfig,
    /// Another client's sessions, chosen row by row.
    Client(ImportClient),
}

impl ImportSource {
    /// Every source, in the order the chooser lists them.
    pub const ALL: [Self; 6] = [
        Self::SshConfig,
        Self::Client(ImportClient::Putty),
        Self::Client(ImportClient::Xshell),
        Self::Client(ImportClient::MobaXterm),
        Self::Client(ImportClient::SecureCrt),
        Self::Client(ImportClient::Csv),
    ];

    /// The stable part of the selectors that name this source.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::SshConfig => "ssh",
            Self::Client(ImportClient::Putty) => "putty",
            Self::Client(ImportClient::Xshell) => "xshell",
            Self::Client(ImportClient::MobaXterm) => "mobaxterm",
            Self::Client(ImportClient::SecureCrt) => "securecrt",
            Self::Client(ImportClient::Csv) => "csv",
        }
    }

    /// The client, when the source is one.
    #[must_use]
    pub fn client(self) -> Option<ImportClient> {
        match self {
            Self::SshConfig => None,
            Self::Client(client) => Some(client),
        }
    }

    /// Whether the source is usually a folder of session files rather than one file.
    #[must_use]
    pub fn reads_folders(self) -> bool {
        matches!(
            self,
            Self::Client(ImportClient::Xshell | ImportClient::SecureCrt)
        )
    }

    /// Whether an empty path reads this computer's own store of the client's sessions
    /// (PuTTY's registry, on Windows).
    #[must_use]
    pub fn reads_registry_when_empty(self) -> bool {
        cfg!(windows) && self == Self::Client(ImportClient::Putty)
    }
}

/// The import panel: which source to read, and what reading it showed.
///
/// The panel holds the result of one read rather than a live view of the file.
/// Changing the source or the path drops the previous result, so the hosts that can be
/// applied are always the ones that were shown for that source; the file itself is
/// never opened for writing, which is why nothing here has a save path of its own.
///
/// An SSH configuration is read into an [`ImportPreview`] with one [`SshImportRow`] per
/// host. The sessions of another client are read into an [`ImportReview`]. Either way
/// the rows are chosen one by one, and a row that repeats a saved connection (by name,
/// or by address, port and user) or an earlier row starts unchosen (R4).
#[derive(Debug)]
pub struct ImportPanel {
    open: bool,
    source: ImportSource,
    path: String,
    preview: Option<ImportPreview>,
    /// What was decided about each host of `preview`, in the same order.
    ssh_rows: Vec<SshImportRow>,
    review: Option<ImportReview>,
    error: Option<String>,
    /// The phrase the preview is narrowed by (R18).
    ///
    /// A configuration file can describe thousands of hosts, and the dialog has to be
    /// readable at that size: the same "search a list" idea the servers page uses.
    search: String,
}

impl Default for ImportPanel {
    fn default() -> Self {
        Self {
            open: false,
            source: ImportSource::SshConfig,
            path: DEFAULT_CONFIG_TEXT.to_owned(),
            preview: None,
            ssh_rows: Vec::new(),
            review: None,
            error: None,
            search: String::new(),
        }
    }
}

impl ImportPanel {
    /// A closed panel pointing at the file the platform's ssh reads.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the panel is on screen.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the panel on a path, dropping whatever the previous path showed.
    pub fn open(&mut self, path: impl Into<String>) {
        self.open = true;
        self.path = path.into();
        self.drop_result();
    }

    /// Opens the panel on a source and a path, dropping whatever was shown before.
    pub fn open_on(&mut self, source: ImportSource, path: impl Into<String>) {
        self.source = source;
        self.open(path);
    }

    /// Closes the panel. The path is kept for the next time it is opened.
    pub fn close(&mut self) {
        self.open = false;
        self.drop_result();
    }

    fn drop_result(&mut self) {
        self.preview = None;
        self.ssh_rows.clear();
        self.review = None;
        self.error = None;
    }

    /// Where the panel reads from.
    #[must_use]
    pub fn source(&self) -> ImportSource {
        self.source
    }

    /// Switches to another source with its own path, dropping the previous result.
    /// Returns whether the source changed.
    pub fn set_source(&mut self, source: ImportSource, path: impl Into<String>) -> bool {
        if source == self.source {
            return false;
        }
        self.source = source;
        self.path = path.into();
        self.search.clear();
        self.drop_result();
        true
    }

    /// The path the user typed.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Replaces the path, dropping a result that belongs to the previous one.
    pub fn set_path(&mut self, path: impl Into<String>) {
        let path = path.into();
        if path != self.path {
            self.path = path;
            self.drop_result();
        }
    }

    /// What the last read of an SSH configuration showed.
    #[must_use]
    pub fn preview(&self) -> Option<&ImportPreview> {
        self.preview.as_ref()
    }

    /// Adopts a preview as the result to show, laid over the saved connections: every
    /// importable host starts chosen except the ones that repeat a saved connection or
    /// an earlier host of the file.
    pub fn set_preview(&mut self, preview: ImportPreview, book: &HostBook) {
        self.ssh_rows = ssh_import_rows(&preview, book);
        self.preview = Some(preview);
        self.review = None;
        self.error = None;
    }

    /// What was decided about each host of the SSH configuration, in file order.
    #[must_use]
    pub fn ssh_rows(&self) -> &[SshImportRow] {
        &self.ssh_rows
    }

    /// How many rows are chosen, for the source on screen: the number the import
    /// button shows.
    #[must_use]
    pub fn selected_count(&self) -> usize {
        match &self.review {
            Some(review) => review.selected_count(),
            // A host imported only because a chosen one jumps through it is a record
            // the import writes, so the button counts it too.
            None => self.ssh_rows.iter().filter(|row| row.is_chosen()).count(),
        }
    }

    /// Whether every row that can be chosen is chosen.
    #[must_use]
    pub fn every_row_chosen(&self) -> bool {
        match (&self.review, &self.preview) {
            (Some(review), _) => review
                .rows()
                .iter()
                .filter(|row| row.is_selectable())
                .all(ReviewRow::is_selected),
            (None, Some(preview)) => preview
                .hosts()
                .iter()
                .zip(&self.ssh_rows)
                .filter(|(host, _)| host.is_importable())
                .all(|(_, row)| row.is_chosen()),
            (None, None) => false,
        }
    }

    /// What importing the chosen hosts of the SSH configuration would add to `book`.
    ///
    /// A host left out gets no record and no rule; the jump hosts a chosen host needs
    /// are still created (see [`ImportPreview::plan_chosen`]).
    #[must_use]
    pub fn ssh_plan(&self, book: &HostBook) -> Option<ImportPlan> {
        let preview = self.preview.as_ref()?;
        let chosen: BTreeSet<String> = preview
            .hosts()
            .iter()
            .zip(&self.ssh_rows)
            .filter(|(_, row)| row.selected)
            .map(|(host, _)| host.alias().to_lowercase())
            .collect();
        Some(preview.plan_chosen(book, |alias| chosen.contains(&alias.to_lowercase())))
    }

    /// What the last read of another client's sessions showed, with the rows chosen.
    #[must_use]
    pub fn review(&self) -> Option<&ImportReview> {
        self.review.as_ref()
    }

    /// Adopts a review of another client's sessions as the result to show.
    pub fn set_review(&mut self, review: ImportReview) {
        self.review = Some(review);
        self.preview = None;
        self.error = None;
    }

    /// Chooses or leaves out one row - a session of the review, or a host of the SSH
    /// configuration. A row that cannot be imported stays out. Returns whether it is
    /// now chosen.
    pub fn toggle_row(&mut self, row: usize) -> bool {
        if let Some(review) = self.review.as_mut() {
            let chosen = review.rows().get(row).is_some_and(ReviewRow::is_selected);
            return review.set_selected(row, !chosen);
        }
        let Some(preview) = &self.preview else {
            return false;
        };
        let importable = preview
            .hosts()
            .get(row)
            .is_some_and(ImportedHost::is_importable);
        let Some(state) = self.ssh_rows.get(row) else {
            return false;
        };
        // A jump host a chosen host needs stays in while that host does: leaving it
        // out would only break the chain the chosen host dials through.
        if state.jump {
            return true;
        }
        let selected = !state.selected && importable;
        self.ssh_rows[row].selected = selected;
        mark_jump_rows(preview.hosts(), &mut self.ssh_rows);
        selected
    }

    /// Chooses every importable row, duplicates included, or leaves every row out.
    pub fn select_all_rows(&mut self, chosen: bool) {
        if let Some(review) = self.review.as_mut() {
            if chosen {
                review.select_all();
            } else {
                review.select_none();
            }
            return;
        }
        if let Some(preview) = &self.preview {
            for (host, row) in preview.hosts().iter().zip(self.ssh_rows.iter_mut()) {
                row.selected = chosen && host.is_importable();
            }
            mark_jump_rows(preview.hosts(), &mut self.ssh_rows);
        }
    }

    /// Why the file could not be read or parsed.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The phrase the preview is narrowed by.
    #[must_use]
    pub fn search(&self) -> &str {
        &self.search
    }

    /// Narrows the preview to the hosts the phrase names.
    pub fn set_search(&mut self, phrase: impl Into<String>) {
        self.search = phrase.into();
    }

    /// The hosts of the preview the phrase keeps, with the position they were read at.
    ///
    /// The position is what the row's selector is built from, so a narrowed list keeps
    /// the identity of the line the file holds.
    #[must_use]
    pub fn matching(&self) -> Vec<(usize, &ImportedHost)> {
        let Some(preview) = &self.preview else {
            return Vec::new();
        };
        preview
            .hosts()
            .iter()
            .enumerate()
            .filter(|(_, host)| import_matches(host, &self.search))
            .collect()
    }

    /// The rows of the review the phrase keeps, with their position in the source.
    #[must_use]
    pub fn matching_rows(&self) -> Vec<(usize, &ReviewRow)> {
        let Some(review) = &self.review else {
            return Vec::new();
        };
        review
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| candidate_matches(row.candidate(), &self.search))
            .collect()
    }

    /// Reports a read or parse failure, which no preview can survive.
    pub fn set_error(&mut self, reason: impl Into<String>) {
        self.error = Some(reason.into());
        self.preview = None;
        self.ssh_rows.clear();
        self.review = None;
    }

    /// Reports a failure that happened after the file was read.
    ///
    /// The preview stays on screen because it is still a true reading of the file, and
    /// the reason says why the hosts could not be written instead.
    pub fn set_apply_error(&mut self, reason: impl Into<String>) {
        self.error = Some(reason.into());
    }

    /// Whether the reason on screen belongs to a read that did produce a preview.
    #[must_use]
    pub fn keeps_preview(&self) -> bool {
        self.preview.is_some() || self.review.is_some()
    }
}

/// What the import panel decided about one host of an SSH configuration (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshImportRow {
    duplicate: Option<Duplicate>,
    selected: bool,
    /// Left out by itself, but a chosen host jumps through it (directly or through
    /// another jump), so the import creates it anyway and the row stays chosen.
    jump: bool,
}

impl SshImportRow {
    /// What the host repeats, when it repeats something.
    #[must_use]
    pub fn duplicate(&self) -> Option<&Duplicate> {
        self.duplicate.as_ref()
    }

    /// Whether the host was chosen itself (a jump host it is imported as is not).
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Whether the host is imported only as the jump host of a chosen one: its box is
    /// ticked and cannot be cleared while that host is chosen.
    #[must_use]
    pub fn is_jump(&self) -> bool {
        self.jump
    }

    /// Whether the import creates this host: chosen, or needed as a jump.
    #[must_use]
    pub fn is_chosen(&self) -> bool {
        self.selected || self.jump
    }
}

/// Marks the rows the chosen rows reach through `ProxyJump` and that are not chosen
/// themselves (R4).
///
/// It follows the jump chain the way [`ImportPreview::plan_chosen`] does, so the rows
/// marked are exactly the hosts the import creates without being chosen: a hop is a
/// host of the file that can be imported, reached from a chosen host directly or
/// through another hop. A hop a saved host already has the name of is not created -
/// the saved one is dialled through - and only the first row of a name is.
fn mark_jump_rows(hosts: &[ImportedHost], rows: &mut [SshImportRow]) {
    let picked: BTreeSet<String> = hosts
        .iter()
        .zip(rows.iter())
        .filter(|(host, row)| row.selected && host.is_importable())
        .map(|(host, _)| host.alias().to_lowercase())
        .collect();
    let mut included = picked.clone();
    let mut pending: Vec<String> = picked.iter().cloned().collect();
    while let Some(alias) = pending.pop() {
        let Some(host) = hosts
            .iter()
            .find(|host| host.alias().eq_ignore_ascii_case(&alias))
        else {
            continue;
        };
        for jump in host.jumps() {
            let Some(hop) = jump.alias() else {
                continue;
            };
            let hop = hop.to_lowercase();
            let importable = hosts
                .iter()
                .any(|host| host.is_importable() && host.alias().eq_ignore_ascii_case(&hop));
            if importable && included.insert(hop.clone()) {
                pending.push(hop);
            }
        }
    }
    let mut marked: BTreeSet<String> = BTreeSet::new();
    for (host, row) in hosts.iter().zip(rows.iter_mut()) {
        let name = host.alias().to_lowercase();
        row.jump = host.is_importable()
            && !row.selected
            && !picked.contains(&name)
            && included.contains(&name)
            && !matches!(row.duplicate, Some(Duplicate::Name { .. }))
            && marked.insert(name);
    }
}

/// What an SSH host reaches, for duplicate detection: the address (without case), the
/// port and the user. A host missing the address or the user has none.
fn ssh_endpoint(host: &ImportedHost) -> Option<(String, u16, &str)> {
    Some((host.address()?.to_lowercase(), host.port(), host.user()?))
}

/// Lays the hosts of an SSH configuration over the saved connections, as a client
/// review does (R4): an importable host whose name a saved SSH host has, whose
/// address, port and user a saved SSH host reaches, or that repeats an earlier
/// importable host of the file by either, is marked and starts unchosen. Every other
/// importable host starts chosen; a host that cannot be imported is never chosen. A
/// host a chosen host jumps through is marked as its jump (see [`SshImportRow::is_jump`]).
#[must_use]
pub fn ssh_import_rows(preview: &ImportPreview, book: &HostBook) -> Vec<SshImportRow> {
    // The names the import plan skips by: saved SSH hosts, the only records an SSH
    // configuration's host can be taken for (see [`ImportPreview::plan_chosen`]).
    let saved = book.hosts();
    let hosts = preview.hosts();
    let mut rows: Vec<SshImportRow> = Vec::with_capacity(hosts.len());
    for (index, host) in hosts.iter().enumerate() {
        if !host.is_importable() {
            rows.push(SshImportRow {
                duplicate: None,
                selected: false,
                jump: false,
            });
            continue;
        }
        let name = host.alias().to_lowercase();
        let endpoint = ssh_endpoint(host);
        let duplicate = if let Some(record) = saved
            .iter()
            .find(|record| record.name().to_lowercase() == name)
        {
            Some(Duplicate::Name {
                existing: record.name().to_owned(),
            })
        } else if let Some(saved) = saved.iter().find(|saved| {
            endpoint.as_ref().is_some_and(|(address, port, user)| {
                saved.address().to_lowercase() == *address
                    && saved.port().get() == *port
                    && saved.user() == *user
            })
        }) {
            Some(Duplicate::Endpoint {
                existing: saved.name().to_owned(),
            })
        } else {
            hosts[..index]
                .iter()
                .position(|earlier| {
                    earlier.is_importable()
                        && (earlier.alias().to_lowercase() == name
                            || (endpoint.is_some() && ssh_endpoint(earlier) == endpoint))
                })
                .map(|row| Duplicate::EarlierRow { row })
        };
        let selected = duplicate.is_none();
        rows.push(SshImportRow {
            duplicate,
            selected,
            jump: false,
        });
    }
    mark_jump_rows(hosts, &mut rows);
    rows
}

/// Whether one session of another client survives the phrase typed into the import
/// dialog: its name, its target, its group and where it was found, as the row shows them.
#[must_use]
pub fn candidate_matches(candidate: &ImportCandidate, phrase: &str) -> bool {
    let phrase = phrase.trim().to_lowercase();
    if phrase.is_empty() {
        return true;
    }
    candidate.name().to_lowercase().contains(&phrase)
        || candidate.target().to_lowercase().contains(&phrase)
        || candidate
            .group()
            .is_some_and(|group| group.to_string().to_lowercase().contains(&phrase))
        || candidate.origin().to_lowercase().contains(&phrase)
}

/// Whether a session will have no credential once imported (R4).
///
/// Passwords are never imported. A session that dials a protocol which signs in with a
/// secret (SSH, RDP, VNC) and has no private key that exists here, or whose source
/// held a password that was left behind, arrives without a way to sign in: the
/// preview marks it, so nobody expects the source's saved password to come along.
/// `key_missing` answers whether a key path names no file here (the window's cached
/// [`KeyPresence`], so a long list does not ask the file system every frame).
#[must_use]
pub fn import_credential_missing(
    candidate: &ImportCandidate,
    key_missing: &dyn Fn(&str) -> bool,
) -> bool {
    if !candidate.is_importable() {
        return false;
    }
    if candidate.credential_dropped() {
        return true;
    }
    match candidate.protocol() {
        ProtocolKind::Ssh => candidate.identity_file().is_none_or(key_missing),
        ProtocolKind::Rdp | ProtocolKind::Vnc => true,
        ProtocolKind::Telnet | ProtocolKind::Serial => false,
    }
}

/// Whether a host of an SSH configuration will have no credential once imported (R4):
/// it names no key file, or one that is not on this computer. `key_missing` is as for
/// [`import_credential_missing`].
#[must_use]
pub fn imported_host_credential_missing(
    host: &ImportedHost,
    key_missing: &dyn Fn(&str) -> bool,
) -> bool {
    host.is_importable() && host.identity_file().is_none_or(key_missing)
}

/// Whether a saved SSH host has no stored way to sign in (R4).
///
/// The host form always records a sign-in method, so an SSH host without one, with
/// no key file, no vault key or password and nothing in the system store came in by
/// an import (or had its vault binding removed). Such a host asks for a password on
/// connecting, and the host list says so until a credential is added. A key file
/// that is not on this computer has a chip of its own and is not counted here.
#[must_use]
pub fn host_credential_missing(host: &HostConfig) -> bool {
    host.auth().is_none()
        && host.identity_file().is_none()
        && host.credential_id().is_none()
        && host.managed_key_id().is_none()
        && !host.remembers_secret()
}

/// Whether a saved connection has no stored way to sign in (R4).
///
/// SSH answers as [`host_credential_missing`]. A remote desktop with no vault
/// password and nothing in the system store asks for its password on every
/// connection. Telnet signs in at the prompt and a serial line not at all, so
/// neither is ever marked.
#[must_use]
pub fn record_credential_missing(record: &ConnectionRecord) -> bool {
    match record {
        ConnectionRecord::Ssh(host) => host_credential_missing(host),
        ConnectionRecord::Rdp(_) | ConnectionRecord::Vnc(_) => {
            record.credential_id().is_none() && !record.remembers_secret()
        }
        ConnectionRecord::Telnet(_) | ConnectionRecord::Serial(_) => false,
    }
}

/// How many rows of an import preview are built at once.
///
/// A row carries every reason the importer wrote for that host, so its height differs
/// from its neighbours' and the list cannot be a uniform one. The bound is the second
/// best answer: a file of thousands builds a bounded number of rows, the search narrows
/// what is left, and the count above the list says both numbers (R18).
pub const IMPORT_ROW_LIMIT: usize = 200;

/// Whether one host of a preview survives the phrase typed into the import dialog.
///
/// The alias and the summary are what the row shows; matching text a person cannot see
/// on the row would find hosts for a reason nobody could confirm.
#[must_use]
pub fn import_matches(host: &ImportedHost, phrase: &str) -> bool {
    let phrase = phrase.trim().to_lowercase();
    if phrase.is_empty() {
        return true;
    }
    host.alias().to_lowercase().contains(&phrase) || host.summary().to_lowercase().contains(&phrase)
}

/// Hosts the preview did not save, each with the reason the preview or the plan gave.
///
/// Blocked hosts and hosts missing a field never enter the plan. A name that is
/// already saved, or a jump that could not be linked, is listed on the plan instead.
#[must_use]
pub fn unimported_hosts(preview: &ImportPreview, plan: &ImportPlan) -> Vec<(String, String)> {
    let mut withheld = Vec::new();
    for host in preview.hosts() {
        if host.is_importable() {
            continue;
        }
        let reason = host
            .notes()
            .iter()
            .map(|note| note.reason())
            .collect::<Vec<_>>()
            .join("; ");
        let reason = if reason.is_empty() {
            match host.outcome() {
                ImportOutcome::Blocked => "Blocked".to_owned(),
                _ => "missing fields".to_owned(),
            }
        } else {
            reason
        };
        withheld.push((host.alias().to_owned(), reason));
    }
    for skipped in plan.skipped() {
        if withheld
            .iter()
            .any(|(alias, _)| alias.eq_ignore_ascii_case(skipped.alias()))
        {
            continue;
        }
        withheld.push((skipped.alias().to_owned(), skipped.reason().to_owned()));
    }
    withheld
}

/// The message an applied import leaves behind, and whether it is a failure.
///
/// The counts say what was written, what needs a look and what was skipped. Every
/// host that was not imported is named with its reason. That list makes the result
/// a failure: a count line on its own would read as a complete import.
#[must_use]
pub fn import_message(
    strings: &Strings,
    imported: usize,
    review: usize,
    skipped: usize,
    withheld: &[(String, String)],
) -> (String, bool) {
    // A count that is zero says nothing worth reading: "need review 0 · skipped 0"
    // after a clean import is noise in front of the one number that matters.
    let noun = if imported == 1 {
        strings.count_host_one
    } else {
        strings.count_hosts
    };
    let mut message = format!("{} {imported} {noun}", strings.import_applied);
    if review > 0 {
        message.push_str(&format!(" · {} {review}", strings.import_review_count));
    }
    if skipped > 0 {
        message.push_str(&format!(" · {} {skipped}", strings.import_skipped));
    }
    if withheld.is_empty() {
        return (message, false);
    }
    message.push_str(" · ");
    message.push_str(strings.import_not_offered);
    for (alias, reason) in withheld {
        message.push(' ');
        message.push_str(alias);
        message.push_str(": ");
        message.push_str(reason);
        message.push(';');
    }
    (message, true)
}

/// The message an import from another client leaves behind, and whether it is a
/// failure (R4).
///
/// It names the client and how many connections were written, then what a person has
/// to know about them: the ones saved under another name, the ones that will ask for a
/// credential, and every chosen row that could not be saved, with its reason. A chosen
/// row that was not saved makes the result a failure, like the SSH import's.
#[must_use]
pub fn client_import_message(
    strings: &crate::app::copy::ImportStrings,
    client: ImportClient,
    imported: usize,
    renamed: usize,
    credentials: usize,
    skipped: &[shellune_storage::SkippedSession],
) -> (String, bool) {
    use crate::app::copy::fill;
    let mut message = fill(
        strings.result,
        &[("count", &imported.to_string()), ("client", client.label())],
    );
    if renamed > 0 {
        message.push_str(" · ");
        message.push_str(&fill(
            strings.result_renamed,
            &[("count", &renamed.to_string())],
        ));
    }
    if credentials > 0 {
        message.push_str(" · ");
        message.push_str(&fill(
            strings.result_credentials,
            &[("count", &credentials.to_string())],
        ));
    }
    if skipped.is_empty() {
        return (message, false);
    }
    let list: Vec<String> = skipped
        .iter()
        .map(|row| {
            fill(
                strings.skipped_line,
                &[("name", row.name()), ("reason", row.reason())],
            )
        })
        .collect();
    message.push_str(" · ");
    message.push_str(&fill(strings.result_skipped, &[("list", &list.join("; "))]));
    (message, true)
}

/// Whether the private key files hosts name exist on this computer (R9).
///
/// A host that came from another machine - through a backup or a sync - keeps the key
/// path it was saved with, and that path may name a file this computer does not have.
/// The record is kept as it is; the list says so on the row until the file is there or
/// the path is changed. A list is drawn every frame, so the answers are kept for a few
/// seconds instead of asking the file system for every row of every frame; a new path is
/// asked about at once, and a file that appears is noticed on the next check.
#[derive(Debug, Default)]
pub struct KeyPresence {
    known: std::cell::RefCell<std::collections::HashMap<String, (bool, std::time::Instant)>>,
}

impl KeyPresence {
    /// How long one answer is trusted.
    const FRESH: std::time::Duration = std::time::Duration::from_secs(5);

    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `path` (as a host saves it: `~` expanded, relative to the home folder)
    /// names a file that is missing on this computer.
    #[must_use]
    pub fn missing(&self, path: &str) -> bool {
        let path = path.trim();
        if path.is_empty() {
            return false;
        }
        let now = std::time::Instant::now();
        if let Some((exists, at)) = self.known.borrow().get(path)
            && now.duration_since(*at) < Self::FRESH
        {
            return !exists;
        }
        let exists = shellune_storage::resolve_path(path).exists();
        self.known
            .borrow_mut()
            .insert(path.to_owned(), (exists, now));
        !exists
    }

    /// Forgets every answer, so the next draw asks again (after data was replaced).
    pub fn forget(&self) {
        self.known.borrow_mut().clear();
    }
}

/// Formats a Unix timestamp as UTC, without pulling a date library into the shell.
///
/// The recent view has to say *when* a host was reached, and a stored integer is not
/// an answer a user can read. The conversion is the standard civil-from-days
/// algorithm, and the tests pin it to known instants.
#[must_use]
pub fn format_unix(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let time = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        time / 3600,
        (time % 3600) / 60
    )
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's civil_from_days).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// What a batch selection covers while it grows (R18).
///
/// The two answers are kept apart on purpose: "every host the search keeps" and "every
/// saved host" produce different moves, and a count without its scope would let a
/// filtered list look like the whole book.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionScope {
    /// The hosts the current search and filters keep, whether or not they are in view.
    #[default]
    CurrentResults,
    /// Every saved host, whatever the filters say.
    AllHosts,
}

impl SelectionScope {
    /// Both scopes, in the order the control shows them.
    pub const ALL: [Self; 2] = [Self::CurrentResults, Self::AllHosts];

    /// Label of the scope, in the language of the window.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::CurrentResults => ux.hosts_scope_current,
            Self::AllHosts => ux.hosts_scope_all,
        }
    }

    /// Debug selector of the scope control, used by the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::CurrentResults => "hosts.scope.current",
            Self::AllHosts => "hosts.scope.all",
        }
    }
}

/// The connection state a host list is narrowed by (R4, R18).
///
/// Every answer is read from data this window already holds: the sessions it has open
/// and the recent-connection log the host file carries. None of them asks a server
/// anything, so narrowing a list of five thousand hosts cannot start five thousand
/// connections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostStatusFilter {
    /// Every host, connected or not.
    #[default]
    Any,
    /// A host this window has an open session to.
    Connected,
    /// A host that was reached before, whether or not it is open now.
    Recent,
    /// A host the book has never recorded a connection for.
    NeverConnected,
}

impl HostStatusFilter {
    /// Every status, in the order the control shows them.
    pub const ALL: [Self; 4] = [
        Self::Any,
        Self::Connected,
        Self::Recent,
        Self::NeverConnected,
    ];

    /// Label of the status, in the language of the window.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::Any => ux.hosts_status_any,
            Self::Connected => ux.hosts_status_connected,
            Self::Recent => ux.hosts_status_recent,
            Self::NeverConnected => ux.hosts_status_never,
        }
    }

    /// Debug selector of the status entry, used by the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Any => "hosts.status.any",
            Self::Connected => "hosts.status.connected",
            Self::Recent => "hosts.status.recent",
            Self::NeverConnected => "hosts.status.never",
        }
    }
}

/// The connection protocol a host list is narrowed by (R11).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostProtocolFilter {
    /// Every protocol (SSH, RDP, VNC, Serial and Telnet).
    #[default]
    All,
    /// SSH hosts only.
    Ssh,
    /// RDP connections only.
    Rdp,
    /// VNC connections only.
    Vnc,
    /// Serial connections only.
    Serial,
    /// Telnet connections only (R6).
    Telnet,
}

impl HostProtocolFilter {
    /// Every protocol filter option, in menu order.
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Ssh,
        Self::Rdp,
        Self::Vnc,
        Self::Serial,
        Self::Telnet,
    ];

    /// Label of the protocol filter, in the active language.
    #[must_use]
    pub fn label(self, ux: &UxStrings) -> &'static str {
        match self {
            Self::All => ux.hosts_protocol_all,
            Self::Ssh => ProtocolKind::Ssh.label(),
            Self::Rdp => ProtocolKind::Rdp.label(),
            Self::Vnc => ProtocolKind::Vnc.label(),
            Self::Serial => ProtocolKind::Serial.label(),
            Self::Telnet => ProtocolKind::Telnet.label(),
        }
    }

    /// Debug selector of the protocol filter entry, used by the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::All => "hosts.protocol.all",
            Self::Ssh => "hosts.protocol.ssh",
            Self::Rdp => "hosts.protocol.rdp",
            Self::Vnc => "hosts.protocol.vnc",
            Self::Serial => "hosts.protocol.serial",
            Self::Telnet => "hosts.protocol.telnet",
        }
    }

    /// Whether a record of `protocol` passes this filter.
    #[must_use]
    pub fn matches(self, protocol: ProtocolKind) -> bool {
        match self {
            Self::All => true,
            Self::Ssh => protocol == ProtocolKind::Ssh,
            Self::Rdp => protocol == ProtocolKind::Rdp,
            Self::Vnc => protocol == ProtocolKind::Vnc,
            Self::Serial => protocol == ProtocolKind::Serial,
            Self::Telnet => protocol == ProtocolKind::Telnet,
        }
    }
}

/// The narrowing the list applies beside the search phrase.
///
/// A group filter is a place in the tree and includes everything inside it, so picking
/// a parent is a way to see a whole branch without opening it row by row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostFilter {
    group: Option<GroupPath>,
    status: HostStatusFilter,
    protocol: HostProtocolFilter,
    /// Active tag filter (case-insensitive match against `HostConfig::tags`, R6).
    tag: Option<String>,
    /// Whether only the records marked as favourites are kept.
    favorites: bool,
}

impl HostFilter {
    /// The group the list is narrowed to, when it is.
    #[must_use]
    pub fn group(&self) -> Option<&GroupPath> {
        self.group.as_ref()
    }

    /// The connection state the list is narrowed to.
    #[must_use]
    pub fn status(&self) -> HostStatusFilter {
        self.status
    }

    /// The connection protocol the list is narrowed to (R11).
    #[must_use]
    pub fn protocol(&self) -> HostProtocolFilter {
        self.protocol
    }

    /// The tag the list is narrowed to, when one is chosen (R6).
    #[must_use]
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    /// Whether only the favourite records are kept.
    #[cfg(test)]
    #[must_use]
    pub fn favorites(&self) -> bool {
        self.favorites
    }

    /// Whether any filter narrows anything.
    #[cfg(test)]
    #[must_use]
    pub fn is_narrowing(&self) -> bool {
        self.group.is_some()
            || self.status != HostStatusFilter::Any
            || self.protocol != HostProtocolFilter::All
            || self.tag.is_some()
            || self.favorites
    }
}

/// Splits a comma/semicolon-separated tag field into trimmed non-empty strings (R6).
#[must_use]
pub fn parse_host_tags_input(raw: &str) -> Vec<String> {
    raw.split([',', '，', ';', '；'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Collects every unique tag across all saved connections (all 5 protocols),
/// sorted alphabetically (R3, R6).
#[must_use]
pub fn all_host_tags(book: &HostBook) -> Vec<String> {
    let mut tags = std::collections::BTreeMap::<String, String>::new();
    for host in book.hosts() {
        for tag in host.tags() {
            tags.entry(tag.to_lowercase())
                .or_insert_with(|| tag.clone());
        }
    }
    for conn in book.connections() {
        for tag in conn.tags() {
            tags.entry(tag.to_lowercase())
                .or_insert_with(|| tag.clone());
        }
    }
    tags.into_values().collect()
}

// ---------------------------------------------------------------------------
// The home dashboard (R1)
// ---------------------------------------------------------------------------

/// The pasteable SSH endpoint. Brackets keep a non-default port separate
/// from the last component of an IPv6 address.
pub(crate) fn ssh_address(host: &HostConfig) -> String {
    if host.address().contains(':') && !host.address().starts_with('[') {
        format!("{}@[{}]:{}", host.user(), host.address(), host.port())
    } else {
        host.target()
    }
}

/// An address typed into the home page's quick-connect bar: `user@host[:port]`.
///
/// It is what the bar offers to dial when no saved record matches. Nothing here is
/// saved: the connection it starts is the same unsaved one the quick-connection form
/// prepares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickTarget {
    /// The user to sign in as.
    pub user: String,
    /// The host name or address.
    pub host: String,
    /// The port, when one was typed.
    pub port: Option<u16>,
}

impl QuickTarget {
    /// The target as the bar shows it back: `user@host`, `user@host:port`, or `user@[ipv6]:port`.
    #[must_use]
    pub fn label(&self) -> String {
        match self.port {
            Some(port) if self.host.contains(':') => {
                format!("{}@[{}]:{port}", self.user, self.host)
            }
            Some(port) => format!("{}@{}:{port}", self.user, self.host),
            None => format!("{}@{}", self.user, self.host),
        }
    }
}

/// Why an explicit `ssh://` or `ssh ...` quick-connect string was rejected (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickTargetRejectReason {
    /// Contains shell metacharacters or command-injection tokens (`;`, `|`, `&&`, `` ` ``, `$(`, etc.).
    ShellInjection,
    /// Uses an SSH option outside the safe whitelist (`-p`, `-l`).
    UnsupportedOption(String),
    /// Appends extra remote command tokens after the target host.
    RemoteCommandNotAllowed,
    /// Specifies a missing, duplicate, or out-of-range port number.
    InvalidPort,
    /// Missing a valid user or host target.
    MissingUserOrHost,
    /// Specifies conflicting users via both `-l` and `user@host`.
    ConflictingUser,
}

impl QuickTargetRejectReason {
    /// Human-readable bilingual explanation of why the quick-connect string was blocked.
    #[must_use]
    pub fn message(&self, locale: crate::app::copy::Locale) -> String {
        let zh = locale == crate::app::copy::Locale::Chinese;
        match self {
            Self::ShellInjection => if zh {
                "检测到 Shell 控制符或命令注入片段（如 ; | && ` $()），已拒绝连接。"
            } else {
                "Blocked shell metacharacters or command-injection syntax (e.g. ; | && ` $())."
            }
            .to_owned(),
            Self::UnsupportedOption(flag) => if zh {
                format!("仅允许安全的连接参数（-p、-l），已拒绝未知或高危选项：{flag}")
            } else {
                format!("Only safe target options (-p, -l) are accepted; refused option: {flag}")
            },
            Self::RemoteCommandNotAllowed => if zh {
                "临时直连仅接受目标地址，已拒绝附带的远端执行命令片段。"
            } else {
                "Quick connect only accepts a connection target; trailing remote commands are blocked."
            }
            .to_owned(),
            Self::InvalidPort => if zh {
                "端口号无效或重复，请提供 1–65535 之间的端口。"
            } else {
                "Port is missing, duplicated, or outside 1–65535."
            }
            .to_owned(),
            Self::MissingUserOrHost => if zh {
                "请提供完整的用户名和主机名（例如 ssh://user@host:2222 或 ssh -p 2200 user@host）。"
            } else {
                "Provide both user and host (for example ssh://user@host:2222 or ssh -p 2200 user@host)."
            }
            .to_owned(),
            Self::ConflictingUser => if zh {
                "-l 指定的用户名与 user@host 不一致，请只保留一个用户名。"
            } else {
                "Conflicting usernames given via -l and user@host."
            }
            .to_owned(),
        }
    }
}

/// Detailed result of parsing a quick-connect bar / command string (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickTargetParse {
    /// Ordinary search text, not an SSH quick-connect string.
    NotQuickTarget,
    /// Parsed safely into a temporary SSH target.
    Valid(QuickTarget),
    /// Looks like an explicit `ssh` / `ssh://` command but failed safety or syntax checks.
    Rejected(QuickTargetRejectReason),
}

fn contains_shell_injection(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() || matches!(ch, ';' | '|' | '&' | '`' | '>' | '<' | '"' | '\''))
        || text.contains("$(")
}

fn parse_port_strict(port: &str) -> Option<u16> {
    if port.is_empty() || !port.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|port| *port != 0)
}

fn parse_host_and_optional_port(rest: &str) -> Option<(String, Option<u16>)> {
    if rest.is_empty() || rest.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_open) = rest.strip_prefix('[') {
        let (host, after_close) = after_open.split_once(']')?;
        if host.is_empty() || !host.contains(':') {
            return None;
        }
        if after_close.is_empty() {
            (host, None)
        } else {
            let port_str = after_close.strip_prefix(':')?;
            (host, Some(parse_port_strict(port_str)?))
        }
    } else {
        match rest.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => {
                if host.is_empty() {
                    return None;
                }
                (host, Some(parse_port_strict(port)?))
            }
            _ => (rest, None),
        }
    };
    if host.is_empty()
        || host.contains('/')
        || host.contains('[')
        || host.contains(']')
        || host.starts_with('-')
    {
        return None;
    }
    Some((host.to_owned(), port))
}

fn parse_ssh_command_tokens(rest: &str) -> QuickTargetParse {
    if contains_shell_injection(rest) {
        return QuickTargetParse::Rejected(QuickTargetRejectReason::ShellInjection);
    }
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
    }
    let mut port: Option<u16> = None;
    let mut flag_user: Option<String> = None;
    let mut target_token: Option<&str> = None;
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        if token == "-p" {
            if port.is_some() || i + 1 >= tokens.len() {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
            }
            let Some(parsed) = parse_port_strict(tokens[i + 1]) else {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
            };
            port = Some(parsed);
            i += 2;
        } else if let Some(inline_port) = token.strip_prefix("-p") {
            if port.is_some() {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
            }
            let Some(parsed) = parse_port_strict(inline_port) else {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
            };
            port = Some(parsed);
            i += 1;
        } else if token == "-l" {
            if flag_user.is_some() || i + 1 >= tokens.len() {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
            }
            let user = tokens[i + 1];
            if user.is_empty() || user.starts_with('-') || user.contains('@') {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
            }
            flag_user = Some(user.to_owned());
            i += 2;
        } else if let Some(inline_user) = token.strip_prefix("-l") {
            if flag_user.is_some() || inline_user.is_empty() || inline_user.contains('@') {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
            }
            flag_user = Some(inline_user.to_owned());
            i += 1;
        } else if token.starts_with('-') {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::UnsupportedOption(
                token.to_owned(),
            ));
        } else if target_token.is_none() {
            target_token = Some(token);
            i += 1;
        } else {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::RemoteCommandNotAllowed);
        }
    }

    let Some(raw_target) = target_token else {
        return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
    };
    let raw_target = if raw_target
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://"))
    {
        &raw_target[6..]
    } else {
        raw_target
    };
    let (inline_user, host_part) = match raw_target.split_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || rest.is_empty() || rest.contains('@') {
                return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
            }
            (Some(user.to_owned()), rest)
        }
        None => (None, raw_target),
    };
    let user = match (flag_user, inline_user) {
        (Some(a), Some(b)) if a != b => {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::ConflictingUser);
        }
        (Some(u), _) | (None, Some(u)) => u,
        (None, None) => {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
        }
    };
    let Some((host, inline_port)) = parse_host_and_optional_port(host_part) else {
        return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
    };
    let final_port = match (port, inline_port) {
        (Some(_), Some(_)) => {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
        }
        (Some(p), None) | (None, Some(p)) => Some(p),
        (None, None) => None,
    };
    QuickTargetParse::Valid(QuickTarget {
        user,
        host,
        port: final_port,
    })
}

/// Parses a quick-connect string with strict whitelist validation and explicit
/// security rejection reasons for malformed or injected `ssh` / `ssh://` strings (R6).
#[must_use]
pub fn parse_quick_target_detailed(text: &str) -> QuickTargetParse {
    let text = text.trim();
    if text.is_empty() {
        return QuickTargetParse::NotQuickTarget;
    }
    // `ssh ...` command string (requires whitespace immediately after `ssh` so
    // ordinary search phrases like "ssh测试" stay normal searches).
    if text
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh"))
        && text
            .as_bytes()
            .get(3)
            .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        return parse_ssh_command_tokens(&text[3..]);
    }
    // Explicit `ssh://...` URI.
    if text
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ssh://"))
    {
        if contains_shell_injection(text) {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::ShellInjection);
        }
        if text.chars().any(char::is_whitespace) {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::RemoteCommandNotAllowed);
        }
        let body = &text[6..];
        let Some((user, rest)) = body.split_once('@') else {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
        };
        if user.is_empty() || rest.is_empty() || rest.contains('@') {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::MissingUserOrHost);
        }
        if rest.contains('/') {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::RemoteCommandNotAllowed);
        }
        let Some((host, port)) = parse_host_and_optional_port(rest) else {
            return QuickTargetParse::Rejected(QuickTargetRejectReason::InvalidPort);
        };
        return QuickTargetParse::Valid(QuickTarget {
            user: user.to_owned(),
            host,
            port,
        });
    }
    // Plain `user@host[:port]` or `user@[ipv6][:port]`.
    if text.chars().any(char::is_whitespace) || contains_shell_injection(text) {
        return QuickTargetParse::NotQuickTarget;
    }
    let Some((user, rest)) = text.split_once('@') else {
        return QuickTargetParse::NotQuickTarget;
    };
    if user.is_empty() || rest.is_empty() || rest.contains('@') {
        return QuickTargetParse::NotQuickTarget;
    }
    let Some((host, port)) = parse_host_and_optional_port(rest) else {
        return QuickTargetParse::NotQuickTarget;
    };
    QuickTargetParse::Valid(QuickTarget {
        user: user.to_owned(),
        host,
        port,
    })
}

/// Reads `user@host[:port]`, `ssh://user@host[:port]`, `user@[ipv6][:port]`, or a
/// whitelisted `ssh [-p port] [-l user] [user@]host` string out of what was typed
/// into the quick-connect bar or command palette (R6).
#[must_use]
pub fn parse_quick_target(text: &str) -> Option<QuickTarget> {
    match parse_quick_target_detailed(text) {
        QuickTargetParse::Valid(target) => Some(target),
        QuickTargetParse::NotQuickTarget | QuickTargetParse::Rejected(_) => None,
    }
}

/// One group header of the flattened list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostGroupRow {
    /// The group, or nothing for the hosts that belong to no group.
    pub path: Option<GroupPath>,
    /// How deep in the tree the header sits, counted from zero.
    pub depth: usize,
    /// How many records, of any protocol, the current filters keep inside it and its
    /// children.
    pub hosts: usize,
    /// Whether its rows are drawn under it.
    pub expanded: bool,
}

/// One row of the virtualized sidebar group tree (R9, R10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarGroupRow {
    /// The canonical group path.
    pub path: GroupPath,
    /// Depth in the tree, starting at 0.
    pub depth: usize,
    /// Number of kept records (any protocol) inside this group and its descendants.
    pub hosts: usize,
    /// Whether this branch is currently expanded.
    pub expanded: bool,
    /// Whether this group has children in the current tree (independent of collapse state).
    pub has_children: bool,
    /// Whether this row directly matched an active `group_query`.
    pub matched: bool,
    /// Whether to display the full canonical path to distinguish duplicate leaf names.
    pub show_full_path: bool,
}

/// One saved host of the flattened list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostRow {
    /// The host, by identifier: a row is never identified by its position (R18).
    pub id: HostId,
}

/// One saved connection whose protocol is not SSH, in the flattened list (R2, R18).
///
/// The row carries the identifier only: name, protocol and what the connection would
/// reach are read from the book, so a row can never show a stale copy of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionRow {
    /// The saved connection, by identifier.
    pub id: HostId,
}

/// One row of the list the window draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostListRow {
    /// A group header, which opens and closes its branch.
    Group(HostGroupRow),
    /// A saved SSH host.
    Host(HostRow),
    /// A saved connection of another protocol.
    Connection(ConnectionRow),
}

/// The flattened list: the rows to draw and the hosts the filters keep.
#[derive(Clone, Debug, Default)]
pub struct HostList {
    rows: Vec<HostListRow>,
    matched: Vec<HostId>,
    all: Vec<HostId>,
    /// The connections of another protocol the filters keep, in saved order.
    ///
    /// Kept apart from «matched» because a selection, a group move and a batch target
    /// are SSH operations: only a host may be one of those, and a desktop connection
    /// is only listed and edited.
    connections: Vec<HostId>,
    /// How many connections of another protocol are saved at all.
    saved_connections: usize,
    /// All matched records across SSH, RDP, VNC, and Serial (R11).
    matched_records: Vec<HostId>,
    /// All saved records across SSH, RDP, VNC, and Serial (R11).
    all_records: Vec<HostId>,
}

impl HostList {
    /// The rows to draw, in order.
    #[must_use]
    pub fn rows(&self) -> &[HostListRow] {
        &self.rows
    }

    /// How many rows there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the list has no row at all.
    ///
    /// A closed group keeps its header, so this is the emptiness of what is drawn, not
    /// of what the filters kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// How many rows the current search and filters keep: hosts and connections.
    #[must_use]
    pub fn matched_len(&self) -> usize {
        self.matched.len() + self.connections.len()
    }

    /// How many saved records the list is drawn from: hosts and connections.
    #[must_use]
    pub fn total(&self) -> usize {
        self.all.len() + self.saved_connections
    }

    /// Every record one scope covers across SSH, RDP, VNC, and Serial (R11).
    #[must_use]
    pub fn ids_in_scope(&self, scope: SelectionScope) -> &[HostId] {
        match scope {
            SelectionScope::CurrentResults => &self.matched_records,
            SelectionScope::AllHosts => &self.all_records,
        }
    }

    /// Only SSH hosts one scope covers (used by SSH-only batch runs).
    #[must_use]
    pub fn ssh_ids_in_scope(&self, scope: SelectionScope) -> &[HostId] {
        match scope {
            SelectionScope::CurrentResults => &self.matched,
            SelectionScope::AllHosts => &self.all,
        }
    }
}

/// The hosts the user picked, by identifier (R18).
///
/// Identifiers survive a search, a filter, a collapse and a reload, so a selection made
/// in one view means the same hosts in the next one. Nothing here is positional, which
/// is what keeps a move from using the row numbers of a list that has since changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSelection {
    ids: BTreeSet<HostId>,
}

impl HostSelection {
    /// Whether a host is selected.
    #[must_use]
    pub fn contains(&self, id: HostId) -> bool {
        self.ids.contains(&id)
    }

    /// Adds or removes one host; returns whether it is selected afterwards.
    pub fn toggle(&mut self, id: HostId) -> bool {
        if self.ids.remove(&id) {
            false
        } else {
            self.ids.insert(id);
            true
        }
    }

    /// Replaces the selection with the given hosts.
    pub fn replace(&mut self, ids: impl IntoIterator<Item = HostId>) {
        self.ids = ids.into_iter().collect();
    }

    /// Empties the selection.
    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// Drops every host that is not in the allowed list.
    pub fn retain(&mut self, allowed: &[HostId]) {
        self.ids.retain(|id| allowed.contains(id));
    }

    /// How many hosts are selected.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether nothing is selected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// The selected hosts, in identifier order, for a caller that has to send them on.
    #[must_use]
    pub fn ids(&self) -> Vec<HostId> {
        self.ids.iter().copied().collect()
    }
}

/// The group change a dialog is asking about (R18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupAction {
    /// Create a new group (under the current one when viewing a group).
    Create,
    /// Create a new subgroup under a named parent group.
    CreateUnder(GroupPath),
    /// Rename a group and everything inside it.
    Rename(GroupPath),
    /// Move the selected hosts into a group.
    Move,
    /// Move one saved record of any protocol into a group.
    MoveSingle(HostId),
    /// Delete a group, first moving its hosts somewhere else.
    Delete(GroupPath),
}

impl GroupAction {
    /// Debug selector of the dialog, used by the tests.
    #[must_use]
    pub fn debug_selector(&self) -> &'static str {
        match self {
            Self::Create | Self::CreateUnder(_) => "hosts.group.create",
            Self::Rename(_) => "hosts.group.rename",
            Self::Move | Self::MoveSingle(_) => "hosts.group.move",
            Self::Delete(_) => "hosts.group.delete",
        }
    }
}

/// What a group dialog holds while it is open.
///
/// The name and the destination stay text until the tree accepts them, so a refused
/// path is shown in the field that produced it instead of being silently rewritten.
#[derive(Clone, Debug)]
pub struct GroupEditor {
    action: GroupAction,
    name: String,
    destination: String,
    error: Option<String>,
}

impl GroupEditor {
    /// A dialog for one change, with the name it starts from.
    #[must_use]
    pub fn new(action: GroupAction, name: impl Into<String>) -> Self {
        Self {
            action,
            name: name.into(),
            destination: String::new(),
            error: None,
        }
    }

    /// The change being asked about.
    #[must_use]
    pub fn action(&self) -> &GroupAction {
        &self.action
    }

    /// The group name as typed.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Replaces the typed name.
    pub fn set_name(&mut self, name: impl Into<String>) {
        let next = name.into();
        if self.name != next {
            self.name = next;
            self.error = None;
        }
    }

    /// Where the hosts go: a group path, or blank for "no group".
    #[must_use]
    pub fn destination(&self) -> &str {
        &self.destination
    }

    /// Replaces the typed destination.
    pub fn set_destination(&mut self, destination: impl Into<String>) {
        let next = destination.into();
        if self.destination != next {
            self.destination = next;
            self.error = None;
        }
    }

    /// Why the tree refused the change.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Records a refusal.
    pub fn set_error(&mut self, reason: impl Into<String>) {
        self.error = Some(reason.into());
    }
}

/// A deterministic set of saved hosts, for the scale tests and the capture (R18).
///
/// Names, addresses, users and groups are derived from the position, so the same count
/// always produces the same list to search, filter and scroll. The identifiers are the
/// ones the domain generates: nothing here compares them across runs, and a capture that
/// needs a stable identifier builds its own records from the same fields.
#[cfg(test)]
#[must_use]
pub fn deterministic_hosts(count: usize) -> Vec<HostConfig> {
    (0..count)
        .map(|index| {
            let shape = scale_host_shape(index);
            let mut host = HostConfig::new(shape.name, shape.address, 22, shape.user)
                .expect("a valid fixture host");
            host.set_group_path(shape.group.and_then(|path| GroupPath::parse(path).ok()));
            host
        })
        .collect()
}

/// What one host of the scale fixture holds, at a position.
///
/// The name, the address, the user and the group all come from the position, so a test
/// and a capture describe the same five thousand hosts. The capture also writes the
/// identifier, because the list tints a row from it; the tests do not, because they never
/// compare identifiers across runs.
#[cfg(any(test, feature = "ui-capture"))]
#[derive(Clone, Debug)]
pub struct HostShape {
    /// The display name.
    pub name: String,
    /// The address.
    pub address: String,
    /// The login user.
    pub user: &'static str,
    /// The group path, when the host is in one.
    pub group: Option<&'static str>,
}

/// The shape of one host of the scale fixture.
#[cfg(any(test, feature = "ui-capture"))]
#[must_use]
pub fn scale_host_shape(index: usize) -> HostShape {
    HostShape {
        name: format!("node-{:04}", index + 1),
        address: format!(
            "10.{}.{}.{}",
            10 + (index / 1024) % 40,
            (index / 32) % 32,
            index % 32 + 1
        ),
        user: if index.is_multiple_of(5) {
            "ops"
        } else {
            "deploy"
        },
        group: match index % 5 {
            0 => Some("Prod/Web"),
            1 => Some("Prod/DB"),
            2 => Some("Prod/Edge"),
            3 => Some("Staging"),
            _ => None,
        },
    }
}

/// Reads a group path from what the user typed.
///
/// Blank means "no group": a destination of nothing is how a deletion says the hosts
/// stay saved and leave the tree. Anything else has to be a path the model accepts, and
/// the refusal is the model's own sentence, which names the segment to change.
///
/// # Errors
///
/// Returns the sentence of the path parser when the text is not a path.
pub fn group_path_from_text(text: &str) -> Result<Option<GroupPath>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    GroupPath::parse(text)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Every group path worth drawing: the saved tree, plus the parents of any path a
/// record of any protocol names.
///
/// A host can carry a path whose parents were never saved by an older build or a hand
/// edit, and the form of a desktop or serial connection names its group as text without
/// adding it to the tree; drawing either under a parent that does not exist, or not at
/// all, would hide it, so the paths are added here instead of being invented again by
/// the renderer (R2, R7).
pub(crate) fn drawn_paths(book: &HostBook, groups: &GroupBook) -> Vec<GroupPath> {
    let mut paths: BTreeSet<GroupPath> = groups.paths().iter().cloned().collect();
    let named = book
        .hosts()
        .iter()
        .map(HostConfig::group_path)
        .chain(book.connections().iter().map(ConnectionRecord::group_path));
    for mut current in named {
        while let Some(path) = current {
            current = path.parent();
            paths.insert(path);
        }
    }
    paths.into_iter().collect()
}

/// Saved group paths narrowed case-insensitively by what the user typed in the form's
/// group field (R12). Empty input returns every saved group path in canonical order.
#[must_use]
pub(crate) fn filtered_group_paths(
    book: &HostBook,
    groups: &GroupBook,
    query: &str,
) -> Vec<GroupPath> {
    let query = query.trim().to_lowercase();
    let paths = drawn_paths(book, groups);
    if query.is_empty() {
        return paths;
    }
    // Every word must appear; the closest matches come first - the path itself, then
    // a path that starts with what was typed, then one with a part that does - and
    // the saved order breaks ties, so a long list narrows to what was meant.
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut ranked: Vec<(u8, GroupPath)> = paths
        .into_iter()
        .filter_map(|path| {
            let text = path.to_canonical().to_lowercase();
            if !words.iter().all(|word| text.contains(word)) {
                return None;
            }
            let rank = if text == query {
                0
            } else if text.starts_with(&query) {
                1
            } else if path
                .segments()
                .iter()
                .any(|part| part.to_lowercase().starts_with(words[0]))
            {
                2
            } else {
                3
            };
            Some((rank, path))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, path)| path).collect()
}

/// How many saved records sit in one group or anywhere inside it.
#[must_use]
pub(crate) fn records_under(book: &HostBook, path: &GroupPath) -> usize {
    let hosts = book
        .hosts()
        .iter()
        .filter(|host| {
            host.group_path()
                .is_some_and(|group| group.starts_with(path))
        })
        .count();
    let connections = book
        .connections()
        .iter()
        .filter(|record| {
            record
                .group_path()
                .is_some_and(|group| group.starts_with(path))
        })
        .count();
    hosts + connections
}

/// The paths directly inside one parent, in order.
fn child_paths(paths: &[GroupPath], parent: Option<&GroupPath>) -> Vec<GroupPath> {
    paths
        .iter()
        .filter(|path| path.parent().as_ref() == parent)
        .cloned()
        .collect()
}

/// The kept hosts of one group and everything inside it, in saved order.
fn hosts_under(book: &HostBook, kept: &BTreeSet<HostId>, path: &GroupPath) -> Vec<HostId> {
    book.hosts()
        .iter()
        .filter(|host| kept.contains(&host.id()))
        .filter(|host| host.group_path().is_some_and(|host| host.starts_with(path)))
        .map(HostConfig::id)
        .collect()
}

/// The kept connections of another protocol in one group and everything inside it, in
/// saved order.
fn connections_under(book: &HostBook, kept: &BTreeSet<HostId>, path: &GroupPath) -> Vec<HostId> {
    book.connections()
        .iter()
        .filter(|record| kept.contains(&record.id()))
        .filter(|record| {
            record
                .group_path()
                .is_some_and(|record| record.starts_with(path))
        })
        .map(ConnectionRecord::id)
        .collect()
}

// ---------------------------------------------------------------------------
// The form of a connection that is not an SSH host (R2, R18)
// ---------------------------------------------------------------------------
//
// A protocol decides which fields exist. The SSH form keeps the fields it already had,
// jumps and forwarding included; a desktop or serial connection has its own, and none
// of the SSH-only ones appear for it.

/// One field of a connection form whose protocol is not SSH.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionFormField {
    /// The display name.
    Name,
    /// The optional group path.
    Group,
    /// Optional tags for filtering and organization (R3).
    Tags,
    /// The address a desktop connection dials.
    Address,
    /// The TCP port of a desktop connection.
    Port,
    /// The user a RDP connection signs in as.
    User,
    /// The Windows domain that user belongs to.
    Domain,
    /// The password a desktop connection signs in with.
    ///
    /// Typed here rather than only asked for at the start: a RDP or VNC server refuses
    /// an attempt that arrives without one, and the record has nowhere to keep it.
    Secret,
    /// What a RDP connection does with an untrusted certificate.
    Certificate,
    /// How much a VNC connection insists on encryption.
    Security,
    /// Whether a desktop connection shares the clipboard with this computer.
    Clipboard,
    /// Whether a desktop connection plays remote audio locally (R8).
    Audio,
    /// The local folder a RDP connection offers the remote desktop as a drive.
    DriveFolder,
    /// The device a serial connection opens.
    Device,
    /// The line speed.
    Baud,
    /// How many data bits one frame carries.
    DataBits,
    /// How a frame carries parity.
    Parity,
    /// How many stop bits end a frame.
    StopBits,
    /// How the port paces its bytes.
    Flow,
    /// Whether typed characters are echoed locally.
    LocalEcho,
    /// The address of the proxy a desktop connection is carried through (R5).
    ProxyHost,
    /// The port of that proxy.
    ProxyPort,
    /// The user that signs in to that proxy.
    ProxyUser,
}

impl ConnectionFormField {
    /// Every field, once.
    pub const ALL: [Self; 23] = [
        Self::Name,
        Self::Group,
        Self::Tags,
        Self::Address,
        Self::Port,
        Self::User,
        Self::Domain,
        Self::Secret,
        Self::Certificate,
        Self::Security,
        Self::Clipboard,
        Self::Audio,
        Self::DriveFolder,
        Self::Device,
        Self::Baud,
        Self::DataBits,
        Self::Parity,
        Self::StopBits,
        Self::Flow,
        Self::LocalEcho,
        Self::ProxyHost,
        Self::ProxyPort,
        Self::ProxyUser,
    ];

    /// Every field of one protocol, in form order.
    ///
    /// The proxy fields of a desktop connection are drawn as one sub-section and only
    /// while a proxy type is chosen (R5).
    #[must_use]
    pub fn of_protocol(protocol: ProtocolKind) -> &'static [Self] {
        match protocol {
            // SSH has the form this build already had, so it is not described here.
            ProtocolKind::Ssh => &[],
            ProtocolKind::Rdp => &[
                Self::Address,
                Self::Port,
                Self::User,
                Self::Domain,
                Self::Secret,
                Self::Certificate,
                Self::Clipboard,
                Self::Audio,
                Self::DriveFolder,
                Self::ProxyHost,
                Self::ProxyPort,
                Self::ProxyUser,
                Self::Name,
                Self::Group,
                Self::Tags,
            ],
            ProtocolKind::Vnc => &[
                Self::Address,
                Self::Port,
                Self::User,
                Self::Secret,
                Self::Security,
                Self::Clipboard,
                Self::Audio,
                Self::ProxyHost,
                Self::ProxyPort,
                Self::ProxyUser,
                Self::Name,
                Self::Group,
                Self::Tags,
            ],
            ProtocolKind::Serial => &[
                Self::Device,
                Self::Baud,
                Self::DataBits,
                Self::Parity,
                Self::StopBits,
                Self::Flow,
                Self::LocalEcho,
                Self::Name,
                Self::Group,
                Self::Tags,
            ],
            // Where, who and what to call it, then where the connection leaves this
            // computer through (R5, R6). The jump hosts are drawn with the proxy.
            ProtocolKind::Telnet => &[
                Self::Address,
                Self::Port,
                Self::User,
                Self::ProxyHost,
                Self::ProxyPort,
                Self::ProxyUser,
                Self::Name,
                Self::Group,
                Self::Tags,
            ],
        }
    }

    /// Label shown in front of the field.
    #[must_use]
    pub fn label(self, strings: &Strings) -> &'static str {
        match self {
            Self::Name => strings.host_field_name,
            Self::Group => strings.host_field_group,
            Self::Tags => {
                crate::app::copy::terminal_ops_ux::terminal_ops_ux_for(
                    crate::app::copy::Locale::current(),
                )
                .host_tags_label
            }
            Self::Address => strings.host_field_address,
            Self::Port => strings.host_field_port,
            Self::User => strings.host_field_user,
            Self::Domain => strings.connection_field_domain,
            Self::Secret => strings.auth_password,
            Self::Certificate => strings.connection_field_certificate,
            Self::Security => strings.connection_field_security,
            Self::Clipboard => strings.connection_field_clipboard,
            Self::Audio => {
                crate::app::copy::monitor_ux::monitor_ux_for(crate::app::copy::Locale::current())
                    .desktop_audio_field
            }
            Self::DriveFolder => strings.connection_field_drive_folder,
            Self::Device => strings.connection_field_device,
            Self::Baud => strings.connection_field_baud,
            Self::DataBits => strings.connection_field_data_bits,
            Self::Parity => strings.connection_field_parity,
            Self::StopBits => strings.connection_field_stop_bits,
            Self::Flow => strings.connection_field_flow,
            Self::LocalEcho => strings.connection_field_local_echo,
            Self::ProxyHost => crate::app::copy::proxy().host_label,
            Self::ProxyPort => crate::app::copy::proxy().port_label,
            Self::ProxyUser => crate::app::copy::proxy().user_label,
        }
    }

    /// The proxy field this form field is, when it is one.
    #[must_use]
    pub fn proxy_field(self) -> Option<ProxyField> {
        match self {
            Self::ProxyHost => Some(ProxyField::Host),
            Self::ProxyPort => Some(ProxyField::Port),
            Self::ProxyUser => Some(ProxyField::User),
            _ => None,
        }
    }

    /// Debug selector of the field, used by the tests.
    #[must_use]
    pub fn debug_selector(self) -> &'static str {
        match self {
            Self::Name => "connection.field.name",
            Self::Group => "connection.field.group",
            Self::Tags => "connection.field.tags",
            Self::Address => "connection.field.address",
            Self::Port => "connection.field.port",
            Self::User => "connection.field.user",
            Self::Domain => "connection.field.domain",
            Self::Secret => "connection.field.secret",
            Self::Certificate => "connection.field.certificate",
            Self::Security => "connection.field.security",
            Self::Clipboard => "connection.field.clipboard",
            Self::Audio => "connection.field.audio",
            Self::DriveFolder => "connection.field.drive_folder",
            Self::Device => "connection.field.device",
            Self::Baud => "connection.field.baud",
            Self::DataBits => "connection.field.data_bits",
            Self::Parity => "connection.field.parity",
            Self::StopBits => "connection.field.stop_bits",
            Self::Flow => "connection.field.flow",
            Self::LocalEcho => "connection.field.local_echo",
            Self::ProxyHost => "connection.field.proxy_host",
            Self::ProxyPort => "connection.field.proxy_port",
            Self::ProxyUser => "connection.field.proxy_user",
        }
    }

    /// Whether the field is typed into, as opposed to chosen from a fixed set.
    #[must_use]
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Name
                | Self::Group
                | Self::Tags
                | Self::Address
                | Self::Port
                | Self::User
                | Self::Domain
                | Self::Secret
                | Self::DriveFolder
                | Self::Device
                | Self::Baud
                | Self::DataBits
                | Self::ProxyHost
                | Self::ProxyPort
                | Self::ProxyUser
        )
    }

    /// Whether the form draws the field in its first group - where, who and what to
    /// call it - rather than among the choices the protocol offers (ADR-7).
    ///
    /// Tab walks the first group before the second, so the keyboard visits the fields
    /// in the order they appear on screen.
    #[must_use]
    pub fn is_basic(self) -> bool {
        match self {
            Self::Name
            | Self::Group
            | Self::Tags
            | Self::Address
            | Self::Port
            | Self::User
            | Self::Domain
            | Self::Secret
            | Self::Device
            | Self::Baud => true,
            Self::Certificate
            | Self::Security
            | Self::Clipboard
            | Self::Audio
            | Self::DriveFolder
            | Self::DataBits
            | Self::Parity
            | Self::StopBits
            | Self::Flow
            | Self::LocalEcho
            | Self::ProxyHost
            | Self::ProxyPort
            | Self::ProxyUser => false,
        }
    }
}

/// A connection form built for the protocol it names.
///
/// Values stay text until the form is saved, so a port or a baud rate the domain
/// refuses is still visible in the field that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolDraft {
    protocol: ProtocolKind,
    editing: Option<HostId>,
    name: String,
    group: String,
    tags: String,
    address: String,
    port: String,
    user: String,
    domain: String,
    /// The password typed for this connection, never part of the record.
    secret: String,
    /// The shared credential of the vault this connection names, when it names
    /// one. A desktop sign-in is a password, so the choice replaces the typed
    /// field rather than sitting beside a method the way the host form's does.
    credential: Option<CredentialId>,
    certificate: RdpCertificatePolicy,
    security: VncSecurity,
    /// Whether the clipboard is shared; on unless the record turned it off.
    clipboard: bool,
    /// Whether remote desktop audio playback is enabled; off by default (R8).
    audio: bool,
    /// The local folder offered to a RDP desktop; blank maps nothing.
    drive_folder: String,
    /// Whether the system store already holds this connection's password, so a form
    /// left blank in the field keeps it instead of forgetting it.
    has_saved_secret: bool,
    device: String,
    baud: String,
    data_bits: String,
    parity: SerialParity,
    stop_bits: SerialStopBits,
    flow: SerialFlow,
    local_echo: bool,
    remember: bool,
    /// The proxy a desktop connection is carried through (R5).
    proxy: ProxyDraft,
    /// The SSH jump hosts a Telnet connection travels through, in order (R6).
    jumps: Vec<HostId>,
    /// The Telnet record the form was opened on: what the form does not show - its
    /// reconnect override and the answered clear-text question - is kept exactly as
    /// it was saved.
    telnet_base: Option<TelnetConfig>,
    /// The login script of a Telnet or serial connection (R3).
    login_script: Vec<shellune_core::LoginStep>,
    /// The own triggers of a Telnet or serial connection (R3).
    triggers: Vec<shellune_core::Trigger>,
}

impl ProtocolDraft {
    /// An empty form for a new connection of one protocol.
    #[must_use]
    pub fn create(protocol: ProtocolKind) -> Self {
        let port = protocol
            .default_port()
            .map(|port| port.to_string())
            .unwrap_or_default();
        Self {
            protocol,
            editing: None,
            name: String::new(),
            group: String::new(),
            tags: String::new(),
            address: String::new(),
            port,
            user: String::new(),
            domain: String::new(),
            secret: String::new(),
            credential: None,
            certificate: RdpCertificatePolicy::default(),
            security: VncSecurity::default(),
            clipboard: true,
            audio: false,
            drive_folder: String::new(),
            has_saved_secret: false,
            device: String::new(),
            baud: shellune_core::DEFAULT_SERIAL_BAUD.to_string(),
            data_bits: shellune_core::MAX_SERIAL_DATA_BITS.to_string(),
            parity: SerialParity::default(),
            stop_bits: SerialStopBits::default(),
            flow: SerialFlow::default(),
            local_echo: false,
            // Matches SSH's default: a password typed on a new connection is kept unless
            // the user unticks "Remember password" (R4).
            remember: true,
            proxy: ProxyDraft::default(),
            jumps: Vec::new(),
            telnet_base: None,
            login_script: Vec::new(),
            triggers: Vec::new(),
        }
    }

    /// Whether this kind of connection runs a login script and triggers (R3): the
    /// character sessions do, a remote desktop does not.
    #[must_use]
    pub fn has_automation(&self) -> bool {
        matches!(self.protocol, ProtocolKind::Telnet | ProtocolKind::Serial)
    }

    /// The login script the form holds (R3).
    #[must_use]
    pub fn login_script(&self) -> &[shellune_core::LoginStep] {
        &self.login_script
    }

    /// Replaces the login script; returns whether it changed.
    pub fn set_login_script(&mut self, steps: Vec<shellune_core::LoginStep>) -> bool {
        let changed = self.login_script != steps;
        self.login_script = steps;
        changed
    }

    /// The connection's own triggers the form holds (R3).
    #[must_use]
    pub fn triggers(&self) -> &[shellune_core::Trigger] {
        &self.triggers
    }

    /// Replaces the connection's own triggers; returns whether they changed.
    pub fn set_triggers(&mut self, triggers: Vec<shellune_core::Trigger>) -> bool {
        let changed = self.triggers != triggers;
        self.triggers = triggers;
        changed
    }

    /// A form filled with a saved connection.
    ///
    /// # Panics
    ///
    /// Never: an SSH record has the host form, so it is not passed here. The fallback
    /// keeps that rule from becoming a panic in the window.
    #[must_use]
    pub fn edit(record: &ConnectionRecord) -> Self {
        match record {
            ConnectionRecord::Rdp(config) => {
                let mut draft = Self::create(ProtocolKind::Rdp);
                draft.editing = Some(config.id());
                draft.name = config.name().to_owned();
                draft.group = config
                    .group_path()
                    .map(|path| path.to_string())
                    .or_else(|| config.group().map(str::to_owned))
                    .unwrap_or_default();
                draft.tags = config.tags().join(", ");
                draft.address = config.address().to_owned();
                draft.port = config.port().to_string();
                draft.user = config.user().unwrap_or_default().to_owned();
                draft.domain = config.domain().unwrap_or_default().to_owned();
                draft.certificate = config.certificate();
                draft.clipboard = config.clipboard();
                draft.audio = config.audio();
                draft.drive_folder = config.drive_folder().unwrap_or_default().to_owned();
                draft.remember = config.remembers_secret();
                draft.has_saved_secret = config.remembers_secret();
                draft.credential = config.credential_id();
                draft.proxy = ProxyDraft::of(config.proxy());
                draft
            }
            ConnectionRecord::Vnc(config) => {
                let mut draft = Self::create(ProtocolKind::Vnc);
                draft.editing = Some(config.id());
                draft.name = config.name().to_owned();
                draft.group = config
                    .group_path()
                    .map(|path| path.to_string())
                    .or_else(|| config.group().map(str::to_owned))
                    .unwrap_or_default();
                draft.tags = config.tags().join(", ");
                draft.address = config.address().to_owned();
                draft.port = config.port().to_string();
                draft.user = config.user().unwrap_or_default().to_owned();
                draft.security = config.security();
                draft.clipboard = config.clipboard();
                draft.audio = config.audio();
                draft.remember = config.remembers_secret();
                draft.has_saved_secret = config.remembers_secret();
                draft.credential = config.credential_id();
                draft.proxy = ProxyDraft::of(config.proxy());
                draft
            }
            ConnectionRecord::Serial(config) => {
                let mut draft = Self::create(ProtocolKind::Serial);
                draft.editing = Some(config.id());
                draft.name = config.name().to_owned();
                draft.group = config
                    .group_path()
                    .map(|path| path.to_string())
                    .or_else(|| config.group().map(str::to_owned))
                    .unwrap_or_default();
                draft.tags = config.tags().join(", ");
                draft.device = config.device().to_owned();
                draft.baud = config.baud().to_string();
                draft.data_bits = config.data_bits().to_string();
                draft.parity = config.parity();
                draft.stop_bits = config.stop_bits();
                draft.flow = config.flow();
                draft.local_echo = config.local_echo();
                draft.login_script = config.login_script().to_vec();
                draft.triggers = config.triggers().to_vec();
                draft
            }
            ConnectionRecord::Telnet(config) => {
                let mut draft = Self::create(ProtocolKind::Telnet);
                draft.editing = Some(config.id());
                draft.name = config.name().to_owned();
                draft.group = config
                    .group_path()
                    .map(|path| path.to_string())
                    .or_else(|| config.group().map(str::to_owned))
                    .unwrap_or_default();
                draft.tags = config.tags().join(", ");
                draft.address = config.address().to_owned();
                draft.port = config.port().to_string();
                draft.user = config.user().unwrap_or_default().to_owned();
                draft.proxy = ProxyDraft::of(config.proxy());
                draft.jumps = config.jumps().to_vec();
                draft.telnet_base = Some(config.clone());
                draft.login_script = config.login_script().to_vec();
                draft.triggers = config.triggers().to_vec();
                draft
            }
            ConnectionRecord::Ssh(host) => {
                let mut draft = Self::create(ProtocolKind::Serial);
                draft.editing = Some(host.id());
                draft.name = host.name().to_owned();
                draft
            }
        }
    }

    /// Which protocol this form is for.
    #[must_use]
    pub fn protocol(&self) -> ProtocolKind {
        self.protocol
    }

    /// The record being edited, when the form was opened on one.
    #[must_use]
    pub fn editing(&self) -> Option<HostId> {
        self.editing
    }

    /// The fields this protocol has, in form order.
    #[must_use]
    pub fn fields(&self) -> &'static [ConnectionFormField] {
        ConnectionFormField::of_protocol(self.protocol)
    }

    /// The text of one typed field.
    #[must_use]
    pub fn text(&self, field: ConnectionFormField) -> &str {
        match field {
            ConnectionFormField::Name => &self.name,
            ConnectionFormField::Group => &self.group,
            ConnectionFormField::Tags => &self.tags,
            ConnectionFormField::Address => &self.address,
            ConnectionFormField::Port => &self.port,
            ConnectionFormField::User => &self.user,
            ConnectionFormField::Domain => &self.domain,
            ConnectionFormField::Secret => &self.secret,
            ConnectionFormField::DriveFolder => &self.drive_folder,
            ConnectionFormField::Device => &self.device,
            ConnectionFormField::Baud => &self.baud,
            ConnectionFormField::DataBits => &self.data_bits,
            ConnectionFormField::ProxyHost => self.proxy.text(ProxyField::Host),
            ConnectionFormField::ProxyPort => self.proxy.text(ProxyField::Port),
            ConnectionFormField::ProxyUser => self.proxy.text(ProxyField::User),
            ConnectionFormField::Certificate
            | ConnectionFormField::Security
            | ConnectionFormField::Clipboard
            | ConnectionFormField::Audio
            | ConnectionFormField::Parity
            | ConnectionFormField::StopBits
            | ConnectionFormField::Flow
            | ConnectionFormField::LocalEcho => "",
        }
    }

    /// The proxy the form holds.
    #[must_use]
    pub fn proxy(&self) -> &ProxyDraft {
        &self.proxy
    }

    /// The proxy, to be changed by the form.
    pub fn proxy_mut(&mut self) -> &mut ProxyDraft {
        &mut self.proxy
    }

    /// Writes the text of one typed field, returning whether it changed.
    pub fn set_text(&mut self, field: ConnectionFormField, text: impl Into<String>) -> bool {
        if let Some(proxy) = field.proxy_field() {
            return self.proxy.set_text(proxy, text);
        }
        let text = text.into();
        let slot = match field {
            ConnectionFormField::Name => &mut self.name,
            ConnectionFormField::Group => &mut self.group,
            ConnectionFormField::Tags => &mut self.tags,
            ConnectionFormField::Address => &mut self.address,
            ConnectionFormField::Port => &mut self.port,
            ConnectionFormField::User => &mut self.user,
            ConnectionFormField::Domain => &mut self.domain,
            ConnectionFormField::Secret => &mut self.secret,
            ConnectionFormField::DriveFolder => &mut self.drive_folder,
            ConnectionFormField::Device => &mut self.device,
            ConnectionFormField::Baud => &mut self.baud,
            ConnectionFormField::DataBits => &mut self.data_bits,
            ConnectionFormField::ProxyHost
            | ConnectionFormField::ProxyPort
            | ConnectionFormField::ProxyUser => return false,
            ConnectionFormField::Certificate
            | ConnectionFormField::Security
            | ConnectionFormField::Clipboard
            | ConnectionFormField::Audio
            | ConnectionFormField::Parity
            | ConnectionFormField::StopBits
            | ConnectionFormField::Flow
            | ConnectionFormField::LocalEcho => return false,
        };
        if *slot == text {
            return false;
        }
        *slot = text;
        true
    }

    /// The certificate policy the form holds.
    #[must_use]
    pub fn certificate(&self) -> RdpCertificatePolicy {
        self.certificate
    }

    /// Chooses the certificate policy.
    pub fn set_certificate(&mut self, policy: RdpCertificatePolicy) -> bool {
        if self.certificate == policy {
            return false;
        }
        self.certificate = policy;
        true
    }

    /// The security policy the form holds.
    #[must_use]
    pub fn security(&self) -> VncSecurity {
        self.security
    }

    /// Chooses the security policy.
    pub fn set_security(&mut self, security: VncSecurity) -> bool {
        if self.security == security {
            return false;
        }
        self.security = security;
        true
    }

    /// Whether the form shares the clipboard with the remote desktop.
    #[must_use]
    pub fn clipboard(&self) -> bool {
        self.clipboard
    }

    /// Chooses whether the clipboard is shared with the remote desktop.
    pub fn set_clipboard(&mut self, clipboard: bool) -> bool {
        if self.clipboard == clipboard {
            return false;
        }
        self.clipboard = clipboard;
        true
    }

    /// Whether remote desktop audio playback is enabled (R8).
    #[must_use]
    pub fn audio(&self) -> bool {
        self.audio
    }

    /// Chooses whether remote desktop audio playback is enabled (R8).
    pub fn set_audio(&mut self, audio: bool) -> bool {
        if self.audio == audio {
            return false;
        }
        self.audio = audio;
        true
    }

    /// The parity the form holds.
    #[must_use]
    pub fn parity(&self) -> SerialParity {
        self.parity
    }

    /// Chooses the parity.
    pub fn set_parity(&mut self, parity: SerialParity) -> bool {
        if self.parity == parity {
            return false;
        }
        self.parity = parity;
        true
    }

    /// The number of stop bits the form holds.
    #[must_use]
    pub fn stop_bits(&self) -> SerialStopBits {
        self.stop_bits
    }

    /// Chooses the number of stop bits.
    pub fn set_stop_bits(&mut self, stop_bits: SerialStopBits) -> bool {
        if self.stop_bits == stop_bits {
            return false;
        }
        self.stop_bits = stop_bits;
        true
    }

    /// The flow control the form holds.
    #[must_use]
    pub fn flow(&self) -> SerialFlow {
        self.flow
    }

    /// Chooses the flow control.
    pub fn set_flow(&mut self, flow: SerialFlow) -> bool {
        if self.flow == flow {
            return false;
        }
        self.flow = flow;
        true
    }

    /// Whether typed characters would be echoed locally.
    #[must_use]
    pub fn local_echo(&self) -> bool {
        self.local_echo
    }

    /// Chooses whether typed characters are echoed locally.
    pub fn set_local_echo(&mut self, echo: bool) -> bool {
        if self.local_echo == echo {
            return false;
        }
        self.local_echo = echo;
        true
    }

    /// The SSH jump hosts of a Telnet connection, in the order they are visited.
    #[must_use]
    pub fn jumps(&self) -> &[HostId] {
        &self.jumps
    }

    /// Adds a jump host at the end of the chain; a host already in it is not added
    /// twice. Returns whether the chain changed.
    pub fn add_jump(&mut self, id: HostId) -> bool {
        if self.protocol != ProtocolKind::Telnet || self.jumps.contains(&id) {
            return false;
        }
        self.jumps.push(id);
        true
    }

    /// Removes the jump host at `index`. Returns whether the chain changed.
    pub fn remove_jump(&mut self, index: usize) -> bool {
        if index >= self.jumps.len() {
            return false;
        }
        self.jumps.remove(index);
        true
    }

    /// Moves the jump host at `index` one place up or down, the way the SSH host form
    /// reorders its chain. Returns whether the chain changed: a first hop does not go
    /// up, nor a last one down.
    pub fn move_jump(&mut self, index: usize, up: bool) -> bool {
        let next = if up {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        };
        match next {
            Some(next) if index < self.jumps.len() && next < self.jumps.len() => {
                self.jumps.swap(index, next);
                true
            }
            _ => false,
        }
    }

    /// The saved SSH hosts that can still be added as jumps, in saved order.
    #[must_use]
    pub fn jump_candidates(&self, saved: &[HostConfig]) -> Vec<HostId> {
        saved
            .iter()
            .map(HostConfig::id)
            .filter(|id| !self.jumps.contains(id))
            .collect()
    }

    /// Whether this form is for a desktop protocol, whose sign-in is a password.
    fn is_desktop(&self) -> bool {
        matches!(self.protocol, ProtocolKind::Rdp | ProtocolKind::Vnc)
    }

    /// The shared vault credential this connection signs in with, when it names
    /// one.
    ///
    /// Only a desktop protocol keeps the choice: a serial port signs in with
    /// nothing, and an SSH connection is edited by the host form.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.is_desktop().then_some(self.credential).flatten()
    }

    /// Chooses the shared vault credential this connection signs in with, or
    /// clears it for a typed password.
    ///
    /// Ignored for a protocol that cannot name one, so a stale choice cannot
    /// survive a protocol change.
    pub fn set_credential(&mut self, id: Option<CredentialId>) -> bool {
        if !self.is_desktop() {
            return false;
        }
        let changed = self.credential != id;
        self.credential = id;
        changed
    }

    /// Whether this form asks for a password of its own.
    ///
    /// A shared credential of the vault is not a gap in the form: the vault holds
    /// the password, so nothing is typed and nothing is remembered in the system
    /// store.
    #[must_use]
    pub fn needs_secret(&self) -> bool {
        self.credential.is_none()
    }

    /// Whether the password typed here is to be kept in the system store.
    #[must_use]
    pub fn remember(&self) -> bool {
        self.remember
    }

    /// Chooses whether the password is kept.
    pub fn set_remember(&mut self, remember: bool) -> bool {
        if self.remember == remember {
            return false;
        }
        self.remember = remember;
        true
    }

    /// Whether the form will keep a password in the system store when saved.
    ///
    /// Only when there is one to keep: a password typed now, or one already saved. A
    /// connection saved with the box ticked and nothing typed has nothing to keep, so
    /// the record does not claim the store holds one. A shared credential of the
    /// vault keeps the password out of the system store entirely, the way the host
    /// form's does.
    #[must_use]
    pub fn keeps_secret(&self) -> bool {
        self.credential.is_none()
            && self.remember
            && (!self.secret.is_empty() || self.has_saved_secret)
    }

    /// The password typed in this form, when one was typed.
    ///
    /// The record never carries it: it goes to the pane that dials, and to the
    /// system store only when the box is ticked.
    #[must_use]
    pub fn typed_secret(&self) -> Option<&str> {
        (!self.secret.is_empty()).then_some(self.secret.as_str())
    }

    /// Forgets the typed password, once it has been handed on.
    pub fn clear_secret(&mut self) {
        self.secret.clear();
    }

    /// Splits a desktop address pasted as `user@host:port` or `host:port` into its
    /// fields, returning whether it did (R4).
    ///
    /// User and port are only filled when their fields still hold their starting values,
    /// and unbracketed IPv6 literals are left untouched.
    pub fn split_address(&mut self) -> bool {
        if !self.is_desktop() && self.protocol != ProtocolKind::Telnet {
            return false;
        }
        let text = self.address.trim().to_owned();
        let (user, rest) = match text.split_once('@') {
            Some((user, rest)) if !user.is_empty() && !rest.is_empty() => {
                (Some(user.to_owned()), rest.to_owned())
            }
            _ => (None, text.clone()),
        };
        let (host, port) = if rest.starts_with('[') {
            match rest.rsplit_once("]:") {
                Some((bracketed, port))
                    if !bracketed[1..].is_empty()
                        && !port.is_empty()
                        && port.chars().all(|ch| ch.is_ascii_digit()) =>
                {
                    (format!("{bracketed}]"), Some(port.to_owned()))
                }
                _ => (rest, None),
            }
        } else {
            match rest.rsplit_once(':') {
                Some((host, port))
                    if !host.contains(':')
                        && !host.is_empty()
                        && !port.is_empty()
                        && port.chars().all(|ch| ch.is_ascii_digit()) =>
                {
                    (host.to_owned(), Some(port.to_owned()))
                }
                _ => (rest, None),
            }
        };
        let default_port = self
            .protocol
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default();
        let can_apply_port = port.as_ref().is_some_and(|typed| {
            self.port.trim().is_empty()
                || self.port == default_port
                || self.port.trim() == typed.as_str()
        });
        if user.is_none() && !can_apply_port {
            return false;
        }
        self.address = host;
        if let Some(user) = user
            && self.user.trim().is_empty()
        {
            self.user = user;
        }
        if let Some(port) = port
            && can_apply_port
        {
            self.port = port;
        }
        true
    }

    /// Turns this form into a copy of a saved connection (R9).
    pub fn rename_for_copy(&mut self, name: &str) {
        self.editing = None;
        self.name = name.to_owned();
        self.secret.clear();
        self.has_saved_secret = false;
    }

    /// The record this form would save, or the reason it cannot be saved.
    ///
    /// Nothing is dialled, opened or written here: this builds the record the caller
    /// stores, and the connection it describes is still something the user has to start.
    ///
    /// # Errors
    ///
    /// Returns the sentence of the domain that refused a field, so the dialog keeps what
    /// was typed and names the field to change.
    pub fn build(&self) -> Result<ConnectionEdit, ConnectionProblem> {
        let protocol = self.protocol;
        let name = self.name.trim();
        // Only a desktop connection carries a proxy from this form; its fields are
        // checked after the connection's own, in the order the form draws them (R5).
        let proxy = || {
            self.proxy
                .build()
                .map_err(|(field, reason)| ConnectionProblem::new(field.connection_field(), reason))
        };
        let (record, group) = match protocol {
            ProtocolKind::Rdp => {
                if self.address.trim().is_empty() {
                    return Err(problem_of(
                        shellune_core::ConnectionValidationError::EmptyAddress,
                    ));
                }
                let (address, port) =
                    desktop_endpoint(&self.address, &self.port, shellune_core::DEFAULT_RDP_PORT)?;
                let name = default_name(name, &address);
                let mut config =
                    RdpConfig::new(name, address, Some(self.user.trim())).map_err(problem_of)?;
                config.set_port(port.get().into()).map_err(problem_of)?;
                let group = group_path_from_text(&self.group)
                    .map_err(|reason| ConnectionProblem::new(ConnectionFormField::Group, reason))?;
                let domain = self.domain.trim();
                config.set_domain((!domain.is_empty()).then_some(domain.to_owned()));
                config.set_certificate(self.certificate);
                config.set_clipboard(self.clipboard);
                config.set_audio(self.audio);
                // A blank folder turns the mapping off; the domain trims it and
                // refuses a control character on the folder field.
                config
                    .set_drive_folder(Some(self.drive_folder.as_str()))
                    .map_err(problem_of)?;
                config.set_credential_id(self.credential_id());
                config.set_remember_secret(self.keeps_secret());
                config.set_proxy(proxy()?);
                config
                    .set_tags(parse_host_tags_input(&self.tags))
                    .map_err(problem_of)?;
                (ConnectionRecord::Rdp(config), group)
            }
            ProtocolKind::Vnc => {
                if self.address.trim().is_empty() {
                    return Err(problem_of(
                        shellune_core::ConnectionValidationError::EmptyAddress,
                    ));
                }
                let (address, port) =
                    desktop_endpoint(&self.address, &self.port, shellune_core::DEFAULT_VNC_PORT)?;
                let name = default_name(name, &address);
                let mut config = VncConfig::new(name, address).map_err(problem_of)?;
                config.set_port(port.get().into()).map_err(problem_of)?;
                config
                    .set_user(Some(self.user.trim()))
                    .map_err(problem_of)?;
                let group = group_path_from_text(&self.group)
                    .map_err(|reason| ConnectionProblem::new(ConnectionFormField::Group, reason))?;
                config.set_security(self.security);
                config.set_clipboard(self.clipboard);
                config.set_audio(self.audio);
                config.set_credential_id(self.credential_id());
                config.set_remember_secret(self.keeps_secret());
                config.set_proxy(proxy()?);
                config
                    .set_tags(parse_host_tags_input(&self.tags))
                    .map_err(problem_of)?;
                (ConnectionRecord::Vnc(config), group)
            }
            ProtocolKind::Serial => {
                let device = self.device.trim();
                if device.is_empty() {
                    return Err(problem_of(
                        shellune_core::ConnectionValidationError::EmptyDevice,
                    ));
                }
                let baud = parse_baud(&self.baud)?;
                let name = default_name(name, device);
                let mut config = SerialConfig::new(name, device).map_err(problem_of)?;
                config.set_baud(baud).map_err(problem_of)?;
                let group = group_path_from_text(&self.group)
                    .map_err(|reason| ConnectionProblem::new(ConnectionFormField::Group, reason))?;
                config
                    .set_data_bits(parse_data_bits(&self.data_bits)?)
                    .map_err(problem_of)?;
                config.set_parity(self.parity);
                config.set_stop_bits(self.stop_bits).map_err(problem_of)?;
                config.set_flow(self.flow);
                config.set_local_echo(self.local_echo);
                config
                    .set_login_script(self.login_script.clone())
                    .map_err(|problem| automation_problem(&problem))?;
                config
                    .set_triggers(self.triggers.clone())
                    .map_err(|problem| automation_problem(&problem))?;
                config
                    .set_tags(parse_host_tags_input(&self.tags))
                    .map_err(problem_of)?;
                (ConnectionRecord::Serial(config), group)
            }
            ProtocolKind::Ssh => {
                return Err(ConnectionProblem::new(
                    ConnectionFormField::Name,
                    "an SSH connection is edited as a host",
                ));
            }
            ProtocolKind::Telnet => {
                if self.address.trim().is_empty() {
                    return Err(problem_of(
                        shellune_core::ConnectionValidationError::EmptyAddress,
                    ));
                }
                let (address, port) = desktop_endpoint(
                    &self.address,
                    &self.port,
                    shellune_core::DEFAULT_TELNET_PORT,
                )?;
                let name = default_name(name, &address);
                // An edit starts from the saved record, so what the form does not
                // show - the login script, the triggers, the reconnect override and
                // the answered clear-text question - is kept as it was (R3, R6).
                let mut config = match &self.telnet_base {
                    Some(base) => {
                        let mut config = base.clone();
                        config.set_name(name).map_err(problem_of)?;
                        config.set_address(address).map_err(problem_of)?;
                        config.set_group_path(None);
                        config
                    }
                    None => TelnetConfig::new(name, address).map_err(problem_of)?,
                };
                config.set_port(port.get().into()).map_err(problem_of)?;
                config
                    .set_user(Some(self.user.trim()))
                    .map_err(problem_of)?;
                let group = group_path_from_text(&self.group)
                    .map_err(|reason| ConnectionProblem::new(ConnectionFormField::Group, reason))?;
                config.set_jumps(self.jumps.iter().copied());
                config.set_proxy(proxy()?);
                config
                    .set_login_script(self.login_script.clone())
                    .map_err(|problem| automation_problem(&problem))?;
                config
                    .set_triggers(self.triggers.clone())
                    .map_err(|problem| automation_problem(&problem))?;
                config
                    .set_tags(parse_host_tags_input(&self.tags))
                    .map_err(problem_of)?;
                (ConnectionRecord::Telnet(config), group)
            }
        };
        let record = match group {
            Some(path) => match record {
                ConnectionRecord::Rdp(mut config) => {
                    config.set_group_path(Some(path));
                    ConnectionRecord::Rdp(config)
                }
                ConnectionRecord::Vnc(mut config) => {
                    config.set_group_path(Some(path));
                    ConnectionRecord::Vnc(config)
                }
                ConnectionRecord::Serial(mut config) => {
                    config.set_group_path(Some(path));
                    ConnectionRecord::Serial(config)
                }
                ConnectionRecord::Telnet(mut config) => {
                    config.set_group_path(Some(path));
                    ConnectionRecord::Telnet(config)
                }
                ssh => ssh,
            },
            None => record,
        };
        // The identifier belongs to the record it was opened on, so an edit keeps the
        // identity the credential store and the workspace already know.
        let record = match self.editing {
            Some(id) => record.reidentified(id),
            // A copy of a saved Telnet record starts from that record, and is a new
            // connection: it gets an identity of its own.
            None if self.telnet_base.is_some() => record.reidentified(HostId::new()),
            None => record,
        };
        Ok(ConnectionEdit {
            record,
            replaces: self.editing,
        })
    }
}

/// A login script or trigger list the record refused, shown on the name line: the
/// step and trigger editors refuse every single bad entry before it gets here.
fn automation_problem(problem: &shellune_core::AutomationProblem) -> ConnectionProblem {
    ConnectionProblem::new(
        ConnectionFormField::Name,
        crate::app::copy::automation_problem_text(problem, crate::app::copy::Locale::current()),
    )
}

/// The name a blank field falls back to, which is what the connection reaches.
fn default_name(name: &str, target: &str) -> String {
    if name.is_empty() {
        target.to_owned()
    } else {
        name.to_owned()
    }
}

/// Why a connection form could not be saved, and which field to change.
///
/// The sentence is the domain's own, so the dialog can show it under the field that
/// produced it instead of one generic failure over the whole form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionProblem {
    field: ConnectionFormField,
    reason: String,
}

impl ConnectionProblem {
    fn new(field: ConnectionFormField, reason: impl Into<String>) -> Self {
        Self {
            field,
            reason: reason.into(),
        }
    }

    /// The field the domain refused.
    #[must_use]
    pub fn field(&self) -> ConnectionFormField {
        self.field
    }

    /// What the domain said about it.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl std::fmt::Display for ConnectionProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Formatter::write_str(formatter, &self.reason)
    }
}

/// Names the field a domain refusal belongs to, with a localized message.
fn problem_of(error: shellune_core::ConnectionValidationError) -> ConnectionProblem {
    use shellune_core::ConnectionValidationError as Refusal;
    let ux = crate::app::copy::ux();
    let (field, reason) = match error {
        Refusal::EmptyAddress => (
            ConnectionFormField::Address,
            ux.validation_address_empty.to_owned(),
        ),
        Refusal::AddressContainsWhitespace => (
            ConnectionFormField::Address,
            ux.validation_address_whitespace.to_owned(),
        ),
        Refusal::EmptyName => (
            ConnectionFormField::Name,
            ux.validation_name_empty.to_owned(),
        ),
        Refusal::PortOutOfRange { value } => (
            ConnectionFormField::Port,
            crate::app::copy::fill(ux.validation_port_range, &[("raw", &value.to_string())]),
        ),
        Refusal::EmptyUser => (
            ConnectionFormField::User,
            ux.validation_user_empty.to_owned(),
        ),
        Refusal::UserContainsWhitespace => (
            ConnectionFormField::User,
            ux.validation_user_whitespace.to_owned(),
        ),
        Refusal::EmptyDevice => (
            ConnectionFormField::Device,
            ux.validation_device_empty.to_owned(),
        ),
        Refusal::DeviceContainsControlCharacter => (
            ConnectionFormField::Device,
            ux.validation_control_char.to_owned(),
        ),
        Refusal::DriveFolderContainsControlCharacter => (
            ConnectionFormField::DriveFolder,
            ux.validation_control_char.to_owned(),
        ),
        Refusal::BaudOutOfRange { value } => (
            ConnectionFormField::Baud,
            crate::app::copy::fill(ux.validation_baud_range, &[("value", &value.to_string())]),
        ),
        Refusal::DataBitsOutOfRange { value } => (
            ConnectionFormField::DataBits,
            crate::app::copy::fill(
                ux.validation_data_bits_range,
                &[("value", &value.to_string())],
            ),
        ),
        Refusal::InvalidSerialFraming => (
            ConnectionFormField::DataBits,
            ux.validation_serial_framing.to_owned(),
        ),
        Refusal::ProxyConflict => (ConnectionFormField::Address, proxy_conflict_text()),
        Refusal::Automation(problem) => (
            ConnectionFormField::Name,
            crate::app::copy::automation_problem_text(
                &problem,
                crate::app::copy::Locale::current(),
            ),
        ),
        Refusal::TagTooLong { max } => (
            ConnectionFormField::Tags,
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    format!("A tag is limited to {max} characters.")
                }
                crate::app::copy::Locale::Chinese => format!("标签最多 {max} 个字符。"),
            },
        ),
        Refusal::InvalidTag => (
            ConnectionFormField::Tags,
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    "A tag cannot contain control characters.".to_owned()
                }
                crate::app::copy::Locale::Chinese => "标签不能包含控制字符。".to_owned(),
            },
        ),
        Refusal::TooManyTags { max } => (
            ConnectionFormField::Tags,
            match crate::app::copy::Locale::current() {
                crate::app::copy::Locale::English => {
                    format!("A host can carry at most {max} tags.")
                }
                crate::app::copy::Locale::Chinese => format!("每台主机最多 {max} 个标签。"),
            },
        ),
    };
    ConnectionProblem::new(field, reason)
}

/// Reads the port of a connection, falling back to the protocol's own default.
fn connection_port(text: &str) -> Result<Port, ConnectionProblem> {
    let text = text.trim();
    if text.is_empty() {
        // A blank field means "the port this protocol uses", which the form already
        // filled in; reaching here is the same answer rather than a refusal.
        return Ok(Port::DEFAULT);
    }
    let ux = crate::app::copy::ux();
    let raw: u32 = text.parse().map_err(|_| {
        ConnectionProblem::new(
            ConnectionFormField::Port,
            crate::app::copy::fill(ux.validation_port_not_number, &[("text", text)]),
        )
    })?;
    Port::new(raw).map_err(|_| {
        ConnectionProblem::new(
            ConnectionFormField::Port,
            crate::app::copy::fill(ux.validation_port_range, &[("raw", &raw.to_string())]),
        )
    })
}

/// The address and port a desktop connection dials.
///
/// People paste `host:port` into the address field, as every other client takes it.
/// That port is used when the port field still holds the protocol's default (or is
/// blank, or says the same number), so the record never stores `host:3389` and then
/// dials `host:3389:3389`. Two different ports are refused on the address field,
/// rather than one of them being dropped silently. A blank port field is the
/// protocol's own port. IPv6 literals (several colons, or brackets) are left alone.
fn desktop_endpoint(
    address: &str,
    port_text: &str,
    default_port: u16,
) -> Result<(String, Port), ConnectionProblem> {
    let address = address.trim();
    let field_port = if port_text.trim().is_empty() {
        Port::new(u32::from(default_port)).unwrap_or(Port::DEFAULT)
    } else {
        connection_port(port_text)?
    };
    let Some((host, typed)) = address.rsplit_once(':') else {
        return Ok((address.to_owned(), field_port));
    };
    let plain = !host.is_empty()
        && !host.contains(':')
        && !host.starts_with('[')
        && !typed.is_empty()
        && typed.chars().all(|ch| ch.is_ascii_digit());
    if !plain {
        return Ok((address.to_owned(), field_port));
    }
    let ux = crate::app::copy::ux();
    let typed_port = typed
        .parse::<u32>()
        .ok()
        .and_then(|raw| Port::new(raw).ok())
        .ok_or_else(|| {
            ConnectionProblem::new(
                ConnectionFormField::Address,
                crate::app::copy::fill(ux.validation_port_range, &[("raw", typed)]),
            )
        })?;
    if field_port.get() == default_port || field_port == typed_port {
        return Ok((host.to_owned(), typed_port));
    }
    Err(ConnectionProblem::new(
        ConnectionFormField::Address,
        crate::app::copy::fill(
            ux.validation_address_port_conflict,
            &[
                ("typed", &typed_port.get().to_string()),
                ("field", &field_port.get().to_string()),
            ],
        ),
    ))
}

/// Reads a line speed, refusing anything the platform could not be asked for.
fn parse_baud(text: &str) -> Result<u32, ConnectionProblem> {
    let text = text.trim();
    let ux = crate::app::copy::ux();
    let value: u32 = text.parse().map_err(|_| {
        ConnectionProblem::new(
            ConnectionFormField::Baud,
            crate::app::copy::fill(ux.validation_baud_not_number, &[("text", text)]),
        )
    })?;
    if !(shellune_core::MIN_SERIAL_BAUD..=shellune_core::MAX_SERIAL_BAUD).contains(&value) {
        return Err(ConnectionProblem::new(
            ConnectionFormField::Baud,
            crate::app::copy::fill(ux.validation_baud_range, &[("value", &value.to_string())]),
        ));
    }
    Ok(value)
}

/// Reads how many data bits one frame carries.
fn parse_data_bits(text: &str) -> Result<u8, ConnectionProblem> {
    let text = text.trim();
    let ux = crate::app::copy::ux();
    let value: u8 = text.parse().map_err(|_| {
        ConnectionProblem::new(
            ConnectionFormField::DataBits,
            crate::app::copy::fill(ux.validation_data_bits_not_number, &[("text", text)]),
        )
    })?;
    if !(shellune_core::MIN_SERIAL_DATA_BITS..=shellune_core::MAX_SERIAL_DATA_BITS).contains(&value)
    {
        return Err(ConnectionProblem::new(
            ConnectionFormField::DataBits,
            crate::app::copy::fill(
                ux.validation_data_bits_range,
                &[("value", &value.to_string())],
            ),
        ));
    }
    Ok(value)
}

/// One change to the saved connections, before it is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionEdit {
    record: ConnectionRecord,
    replaces: Option<HostId>,
}

impl ConnectionEdit {
    /// The record to store.
    #[must_use]
    pub fn record(&self) -> &ConnectionRecord {
        &self.record
    }

    /// The connection this one replaces, when the form was opened on a saved one.
    #[must_use]
    pub fn replaces(&self) -> Option<HostId> {
        self.replaces
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_path_is_missing_until_the_file_is_there_and_the_answer_is_asked_again() {
        let dir =
            std::env::temp_dir().join(format!("shellune-key-presence-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let key = dir.join("id_ed25519");
        let path = key.display().to_string();
        let presence = KeyPresence::new();
        assert!(presence.missing(&path), "no file yet");
        assert!(!presence.missing("  "), "no path is not a missing file");
        std::fs::write(&key, "key").expect("written");
        assert!(presence.missing(&path), "the answer is kept for a moment");
        presence.forget();
        assert!(!presence.missing(&path), "and asked again once forgotten");
        let _ = std::fs::remove_dir_all(dir);
    }

    // -----------------------------------------------------------------------
    // Connections of another protocol (R2, R9, R18)
    // -----------------------------------------------------------------------

    fn rdp_record(name: &str, address: &str, user: &str) -> ConnectionRecord {
        let mut config = RdpConfig::new(name, address, Some(user)).expect("a valid RDP record");
        config.set_domain(Some("CORP"));
        ConnectionRecord::Rdp(config)
    }

    fn serial_record(name: &str, device: &str) -> ConnectionRecord {
        ConnectionRecord::Serial(SerialConfig::new(name, device).expect("a valid serial record"))
    }

    #[test]
    fn a_protocol_form_shows_only_the_fields_its_protocol_has() {
        let ssh = ConnectionFormField::of_protocol(ProtocolKind::Ssh);
        assert!(
            ssh.is_empty(),
            "an SSH connection keeps the host form this build already had"
        );

        let rdp = ConnectionFormField::of_protocol(ProtocolKind::Rdp);
        assert!(rdp.contains(&ConnectionFormField::Domain));
        assert!(rdp.contains(&ConnectionFormField::Certificate));
        assert!(
            rdp.contains(&ConnectionFormField::Secret),
            "a RDP server asks for a password"
        );
        for withheld in [
            ConnectionFormField::Device,
            ConnectionFormField::Baud,
            ConnectionFormField::Parity,
            ConnectionFormField::Security,
        ] {
            assert!(!rdp.contains(&withheld), "RDP has no {withheld:?}");
        }

        let vnc = ConnectionFormField::of_protocol(ProtocolKind::Vnc);
        assert!(vnc.contains(&ConnectionFormField::Security));
        assert!(
            vnc.contains(&ConnectionFormField::Secret),
            "a VNC server can ask for a password too"
        );
        assert!(
            vnc.contains(&ConnectionFormField::User),
            "a VNC server can ask for a user name too"
        );
        for withheld in [
            ConnectionFormField::Domain,
            ConnectionFormField::Certificate,
            ConnectionFormField::Device,
        ] {
            assert!(!vnc.contains(&withheld), "VNC has no {withheld:?}");
        }

        let serial = ConnectionFormField::of_protocol(ProtocolKind::Serial);
        for field in [
            ConnectionFormField::Device,
            ConnectionFormField::Baud,
            ConnectionFormField::DataBits,
            ConnectionFormField::Parity,
            ConnectionFormField::StopBits,
            ConnectionFormField::Flow,
            ConnectionFormField::LocalEcho,
        ] {
            assert!(serial.contains(&field), "serial offers {field:?}");
        }
        for withheld in [
            ConnectionFormField::Address,
            ConnectionFormField::Port,
            ConnectionFormField::Certificate,
            ConnectionFormField::Security,
            ConnectionFormField::Secret,
        ] {
            assert!(
                !serial.contains(&withheld),
                "a serial port has no {withheld:?}"
            );
        }

        // A selector is what the tests and the manifest point at, so two fields cannot
        // share one.
        let mut selectors: Vec<&str> = ConnectionFormField::ALL
            .iter()
            .map(|field| field.debug_selector())
            .collect();
        selectors.sort_unstable();
        let count = selectors.len();
        selectors.dedup();
        assert_eq!(selectors.len(), count, "every field has its own selector");
    }

    #[test]
    fn a_telnet_form_builds_its_record_and_keeps_what_it_does_not_show() {
        let jump = HostConfig::new("bastion", "203.0.113.5", 22, "ops").expect("host");
        let mut draft = ProtocolDraft::create(ProtocolKind::Telnet);
        assert_eq!(draft.text(ConnectionFormField::Port), "23");
        draft.set_text(ConnectionFormField::Address, "admin@10.0.0.7:2323");
        assert!(draft.split_address(), "a pasted user@host:port is split");
        assert!(draft.add_jump(jump.id()));
        assert!(!draft.add_jump(jump.id()), "a jump host is listed once");
        assert!(
            draft
                .jump_candidates(std::slice::from_ref(&jump))
                .is_empty()
        );
        let edit = draft.build().expect("a valid Telnet form");
        let ConnectionRecord::Telnet(config) = edit.record().clone() else {
            panic!("a Telnet record");
        };
        assert_eq!(config.address(), "10.0.0.7");
        assert_eq!(config.port().get(), 2323);
        assert_eq!(config.user(), Some("admin"));
        assert_eq!(config.jumps(), [jump.id()]);
        assert_eq!(config.name(), "10.0.0.7");

        // An edit keeps the answered question and the reconnect override, which the
        // form does not show, and the record's identity.
        let mut saved = config.clone();
        saved.set_plaintext_confirmed(true);
        saved.set_auto_reconnect(Some(shellune_core::AutoReconnectConfig {
            enabled: true,
            ..shellune_core::AutoReconnectConfig::default()
        }));
        let mut draft = ProtocolDraft::edit(&ConnectionRecord::Telnet(saved.clone()));
        draft.set_text(ConnectionFormField::Name, "core switch");
        assert!(draft.remove_jump(0));
        assert!(!draft.move_jump(0, true), "an empty chain does not move");
        let ConnectionRecord::Telnet(edited) = draft.build().expect("valid").record().clone()
        else {
            panic!("a Telnet record");
        };
        assert_eq!(edited.id(), saved.id());
        assert_eq!(edited.name(), "core switch");
        assert!(edited.jumps().is_empty());
        assert!(edited.plaintext_confirmed());
        assert!(edited.auto_reconnect().is_some_and(|config| config.enabled));

        // A copy is a new connection.
        let mut copy = ProtocolDraft::edit(&ConnectionRecord::Telnet(saved.clone()));
        copy.rename_for_copy("switch copy");
        let copied = copy.build().expect("valid");
        assert_ne!(copied.record().id(), saved.id());
        assert_eq!(copied.replaces(), None);

        let empty = ProtocolDraft::create(ProtocolKind::Telnet);
        assert_eq!(
            empty.build().expect_err("no address").field(),
            ConnectionFormField::Address
        );
    }

    #[test]
    fn desktop_protocol_draft_audio_defaults_off_and_round_trips() {
        for protocol in [ProtocolKind::Rdp, ProtocolKind::Vnc] {
            let fields = ConnectionFormField::of_protocol(protocol);
            assert!(fields.contains(&ConnectionFormField::Audio));
            assert!(!ConnectionFormField::Audio.is_text());

            let mut draft = ProtocolDraft::create(protocol);
            assert!(!draft.audio(), "{protocol:?} audio must default to off");
            draft.set_text(ConnectionFormField::Address, "10.0.0.42");
            assert!(draft.set_audio(true));
            assert!(!draft.set_audio(true));

            let built = draft.build().expect("valid desktop config");
            let target =
                crate::app::desktop::DesktopTarget::of_record(built.record()).expect("target");
            assert!(target.audio());

            let reopened = ProtocolDraft::edit(built.record());
            assert!(reopened.audio(), "audio flag must survive edit round-trip");
        }
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_form_builds_a_record_with_its_own_fields() {
        let mut draft = ProtocolDraft::create(ProtocolKind::Rdp);
        assert_eq!(
            draft.text(ConnectionFormField::Port),
            "3389",
            "a new RDP connection starts on the port the protocol uses"
        );
        draft.set_text(ConnectionFormField::Address, "10.0.0.9");
        draft.set_text(ConnectionFormField::User, "alice");
        draft.set_text(ConnectionFormField::Domain, "CORP");
        draft.set_text(ConnectionFormField::Group, "Prod/East");
        assert!(draft.set_certificate(RdpCertificatePolicy::Reject));

        let edit = draft.build().expect("a valid RDP connection");
        assert_eq!(edit.replaces(), None, "a new connection replaces nothing");
        let ConnectionRecord::Rdp(config) = edit.record() else {
            panic!("the form built the protocol it was opened for");
        };
        assert_eq!(config.name(), "10.0.0.9", "a blank name is what it reaches");
        assert_eq!(config.address(), "10.0.0.9");
        assert_eq!(config.user(), Some("alice"));
        assert_eq!(config.domain(), Some("CORP"));
        assert_eq!(config.certificate(), RdpCertificatePolicy::Reject);
        assert_eq!(config.port().get(), 3389);
        assert_eq!(
            config.group_path().map(|path| path.to_string()),
            Some("Prod/East".to_owned())
        );
        assert!(edit.record().as_ssh().is_none(), "it is not an SSH host");
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_form_keeps_its_password_out_of_the_record() {
        let mut draft = ProtocolDraft::create(ProtocolKind::Vnc);
        assert!(
            draft.remember(),
            "new desktop connections default to remembering passwords like SSH"
        );
        draft.set_text(ConnectionFormField::Address, "10.0.0.7");
        draft.set_text(ConnectionFormField::Secret, "pw");
        assert_eq!(draft.typed_secret(), Some("pw"));
        assert!(draft.keeps_secret());
        let edit = draft.build().expect("a valid VNC connection");
        assert!(edit.record().remembers_secret());
        let record = edit.record().clone();

        // Unticking the box drops the kept flag.
        draft.set_remember(false);
        assert!(!draft.keeps_secret());
        let unkept = draft.build().expect("a valid VNC connection");
        assert!(!unkept.record().remembers_secret());

        // Reopened for an edit, the password is not put back in the field, and a blank
        // field keeps what the store holds.
        let reopened = ProtocolDraft::edit(&record);
        assert_eq!(
            reopened.text(ConnectionFormField::Secret),
            "",
            "the password is never shown back"
        );
        assert!(reopened.keeps_secret(), "a blank field keeps the saved one");
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_form_carries_the_clipboard_switch_and_the_mapped_folder() {
        let rdp = ConnectionFormField::of_protocol(ProtocolKind::Rdp);
        assert!(rdp.contains(&ConnectionFormField::Clipboard));
        assert!(rdp.contains(&ConnectionFormField::DriveFolder));
        let vnc = ConnectionFormField::of_protocol(ProtocolKind::Vnc);
        assert!(vnc.contains(&ConnectionFormField::Clipboard));
        assert!(
            !vnc.contains(&ConnectionFormField::DriveFolder),
            "VNC has no drive to map a folder to"
        );
        assert!(ConnectionFormField::DriveFolder.is_text());
        assert!(!ConnectionFormField::Clipboard.is_text());
        assert!(rdp.contains(&ConnectionFormField::Audio));
        assert!(vnc.contains(&ConnectionFormField::Audio));
        assert!(!ConnectionFormField::Audio.is_text());

        // A new RDP form shares the clipboard and maps nothing.
        let mut draft = ProtocolDraft::create(ProtocolKind::Rdp);
        assert!(
            draft.clipboard(),
            "the clipboard is shared unless turned off"
        );
        assert_eq!(draft.text(ConnectionFormField::DriveFolder), "");
        draft.set_text(ConnectionFormField::Address, "10.0.0.9");
        let edit = draft.build().expect("a valid RDP connection");
        let ConnectionRecord::Rdp(config) = edit.record() else {
            panic!("an RDP form builds an RDP record");
        };
        assert!(config.clipboard());
        assert_eq!(config.drive_folder(), None, "a blank folder maps nothing");

        // Both choices survive a save and come back when the form is opened again.
        assert!(draft.set_clipboard(false));
        assert!(
            !draft.set_clipboard(false),
            "the same choice is not a change"
        );
        draft.set_text(ConnectionFormField::DriveFolder, r"  D:\Shared  ");
        let edit = draft.build().expect("a valid RDP connection");
        let ConnectionRecord::Rdp(config) = edit.record() else {
            panic!("an RDP form builds an RDP record");
        };
        assert!(!config.clipboard());
        assert_eq!(
            config.drive_folder(),
            Some(r"D:\Shared"),
            "the path is trimmed"
        );
        let again = ProtocolDraft::edit(edit.record());
        assert!(!again.clipboard());
        assert_eq!(again.text(ConnectionFormField::DriveFolder), r"D:\Shared");

        // Clearing the folder turns the mapping off again.
        let mut cleared = again.clone();
        cleared.set_text(ConnectionFormField::DriveFolder, "   ");
        let edit = cleared.build().expect("a valid RDP connection");
        let ConnectionRecord::Rdp(config) = edit.record() else {
            panic!("an RDP form builds an RDP record");
        };
        assert_eq!(config.drive_folder(), None);

        // A folder no person can choose is refused on the folder field itself.
        let mut broken = ProtocolDraft::create(ProtocolKind::Rdp);
        broken.set_text(ConnectionFormField::Address, "10.0.0.9");
        broken.set_text(ConnectionFormField::DriveFolder, "D:\\a\u{7}b");
        let problem = broken
            .build()
            .expect_err("a control character is not a path");
        assert_eq!(problem.field(), ConnectionFormField::DriveFolder);

        // A VNC form has the switch and nothing else new.
        let mut vnc = ProtocolDraft::create(ProtocolKind::Vnc);
        vnc.set_text(ConnectionFormField::Address, "10.0.0.41");
        assert!(vnc.set_clipboard(false));
        let edit = vnc.build().expect("a valid VNC connection");
        let ConnectionRecord::Vnc(config) = edit.record() else {
            panic!("a VNC form builds a VNC record");
        };
        assert!(!config.clipboard());
        assert!(!ProtocolDraft::edit(edit.record()).clipboard());
    }

    #[test]
    fn a_serial_form_refuses_a_value_the_device_cannot_use() {
        let mut draft = ProtocolDraft::create(ProtocolKind::Serial);
        assert_eq!(draft.text(ConnectionFormField::Baud), "115200");
        draft.set_text(ConnectionFormField::Device, "COM3");
        draft.set_text(ConnectionFormField::Baud, "0");
        let reason = draft.build().expect_err("zero baud is not a line speed");
        assert_eq!(reason.field(), ConnectionFormField::Baud);
        assert!(reason.reason().contains('0'), "{reason}");

        draft.set_text(ConnectionFormField::Baud, "1");
        assert!(
            draft.build().is_ok(),
            "minimum baud rate 1 aligns with core and serial crates"
        );

        draft.set_text(ConnectionFormField::Baud, "9600");
        draft.set_text(ConnectionFormField::DataBits, "9");
        assert!(draft.build().is_err(), "nine data bits do not exist");

        // 5 data bits paired with 2 stop bits is refused before building a record.
        draft.set_text(ConnectionFormField::DataBits, "5");
        assert!(draft.set_stop_bits(SerialStopBits::Two));
        let framing = draft
            .build()
            .expect_err("5 data bits + 2 stop bits is invalid");
        assert_eq!(framing.field(), ConnectionFormField::DataBits);
        assert_eq!(
            framing.reason(),
            crate::app::copy::ux().validation_serial_framing
        );

        draft.set_text(ConnectionFormField::DataBits, "7");
        assert!(draft.set_parity(SerialParity::Even));
        assert!(draft.set_flow(SerialFlow::Hardware));
        assert!(draft.set_local_echo(true));
        let edit = draft.build().expect("a usable frame");
        let ConnectionRecord::Serial(config) = edit.record() else {
            panic!("the form built the protocol it was opened for");
        };
        assert_eq!(config.device(), "COM3");
        assert_eq!(config.baud(), 9_600);
        assert_eq!(config.data_bits(), 7);
        assert_eq!(config.frame(), "7E2");
        assert_eq!(config.flow(), SerialFlow::Hardware);
        assert!(config.local_echo());
        assert_eq!(config.name(), "COM3");
    }

    #[test]
    fn editing_a_connection_keeps_its_identifier_and_a_copy_does_not() {
        let saved = rdp_record("Office", "10.0.0.9", "alice");
        let id = saved.id();
        let mut draft = ProtocolDraft::edit(&saved);
        assert_eq!(draft.editing(), Some(id));
        assert_eq!(draft.text(ConnectionFormField::Domain), "CORP");
        draft.set_text(ConnectionFormField::Address, "10.0.0.10");
        let edit = draft.build().expect("a valid edit");
        assert_eq!(edit.replaces(), Some(id));
        assert_eq!(edit.record().id(), id, "the identity survives an edit");

        draft.rename_for_copy("Office (copy)");
        assert_eq!(draft.editing(), None, "a copy is a new record");
        assert_eq!(draft.text(ConnectionFormField::Name), "Office (copy)");
        let copy = draft.build().expect("a valid copy").record().clone();
        assert_ne!(copy.id(), id);
        assert_eq!(copy.name(), "Office (copy)");
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_desktop_address_with_a_port_is_split_instead_of_doubled() {
        let target = |kind, address: &str, port: &str| {
            let mut draft = ProtocolDraft::create(kind);
            draft.set_text(ConnectionFormField::Address, address);
            draft.set_text(ConnectionFormField::Port, port);
            draft.build().map(|edit| edit.record().target())
        };
        let rdp = target(ProtocolKind::Rdp, "10.0.0.40:3390", "3389").expect("split");
        assert!(rdp.ends_with("10.0.0.40:3390"), "{rdp}");
        let same = target(ProtocolKind::Rdp, "10.0.0.40:3389", "3389").expect("split");
        assert!(
            same.ends_with("10.0.0.40:3389") && !same.contains("3389:3389"),
            "{same}"
        );
        let blank = target(ProtocolKind::Vnc, "desk", "").expect("default port");
        assert!(
            blank.ends_with("desk:5900"),
            "a blank port is the protocol's: {blank}"
        );
        let vnc = target(ProtocolKind::Vnc, "desk:5901", "5900").expect("split");
        assert!(vnc.ends_with("desk:5901"), "{vnc}");
        let clash = target(ProtocolKind::Rdp, "desk:3390", "4000").expect_err("two ports");
        assert!(clash.to_string().contains("3390"));
        let ipv6 = target(ProtocolKind::Rdp, "fe80::1", "3389").expect("ipv6 kept");
        assert!(ipv6.contains("fe80::1"), "{ipv6}");
    }

    #[test]
    fn a_refused_value_names_the_field_it_came_from() {
        let mut desktop = ProtocolDraft::create(ProtocolKind::Rdp);
        desktop.set_text(ConnectionFormField::Address, "10.0.0.9");
        desktop.set_text(ConnectionFormField::Port, "0");
        let problem = desktop.build().expect_err("zero is not a port");
        assert_eq!(problem.field(), ConnectionFormField::Port);
        assert!(problem.reason().contains('0'), "{}", problem.reason());
        assert_eq!(problem.to_string(), problem.reason());

        desktop.set_text(ConnectionFormField::Port, "3389");
        desktop.set_text(ConnectionFormField::User, "ali ce");
        let problem = desktop.build().expect_err("a user has no space in it");
        assert_eq!(problem.field(), ConnectionFormField::User);

        let mut console = ProtocolDraft::create(ProtocolKind::Serial);
        console.set_text(ConnectionFormField::Device, "COM3");
        console.set_text(ConnectionFormField::DataBits, "9");
        let problem = console.build().expect_err("nine data bits do not exist");
        assert_eq!(problem.field(), ConnectionFormField::DataBits);
        assert_eq!(
            problem.field().debug_selector(),
            "connection.field.data_bits"
        );

        console.set_text(ConnectionFormField::DataBits, "8");
        console.set_text(ConnectionFormField::Group, "   ");
        assert!(
            console.build().is_ok(),
            "a blank group is no group, not a refusal"
        );
    }

    #[test]
    fn a_serial_row_names_the_device_and_its_line_speed() {
        let mut config = SerialConfig::new("Console", "COM3").expect("a valid record");
        config.set_baud(9_600).expect("a common speed");
        let record = ConnectionRecord::Serial(config);
        assert_eq!(record.target(), "COM3@9600 8N1");
        assert!(
            record.target().contains('@'),
            "the device and its speed are what the row shows: {}",
            record.target()
        );
    }
    #[test]
    fn a_copied_connection_comes_back_as_a_form_for_a_new_record() {
        let mut book = HostBook::new();
        let saved = serial_record("Console", "COM3");
        book.insert_connection(saved.clone()).expect("inserted");
        let mut panel = HostsPanel::new();

        panel.open_connection_copy(&saved, " (copy)");
        let draft = panel
            .protocol_draft()
            .expect("the copy opens the protocol form");
        assert_eq!(draft.protocol(), ProtocolKind::Serial);
        assert_eq!(draft.editing(), None, "saving writes a new connection");
        assert_eq!(draft.text(ConnectionFormField::Name), "Console (copy)");
        assert_eq!(draft.text(ConnectionFormField::Device), "COM3");
        assert_eq!(
            book.connections().len(),
            1,
            "opening a copy saves nothing by itself"
        );
    }

    #[test]
    fn an_ssh_copy_never_names_itself_in_its_own_jump_chain() {
        let gateway = host("gateway", "10.0.0.1", 22, "deploy", None);
        let mut web = host("web", "10.0.0.5", 22, "deploy", None);
        web.set_jumps([gateway.id()]);
        let record = ConnectionRecord::Ssh(web.clone());
        let copy = record.duplicated();
        let copied = copy.as_ssh().expect("still an SSH record");
        assert_ne!(copied.id(), web.id());
        assert_eq!(
            copied.jumps(),
            [gateway.id()],
            "the reference to another host is kept"
        );
        assert!(
            !copied.jumps().contains(&copied.id()),
            "a copy never names itself"
        );

        let mut panel = HostsPanel::new();
        panel.open_connection_copy(&record, " (copy)");
        let draft = panel.draft().expect("an SSH copy keeps the host form");
        assert!(draft.editing().is_none(), "saving writes a new host");
        assert_eq!(draft.text(HostField::Name), "web (copy)");
    }

    #[test]
    fn switching_the_form_to_another_protocol_keeps_what_was_typed() {
        let mut panel = HostsPanel::new();
        panel.open_create();
        panel
            .draft_mut()
            .expect("the SSH form is open")
            .set_text(HostField::Name, "rack 4");
        panel.switch_protocol(ProtocolKind::Serial);
        let draft = panel.protocol_draft().expect("the serial form is open");
        assert!(panel.draft().is_none(), "one form is open at a time");
        assert_eq!(draft.text(ConnectionFormField::Name), "rack 4");
        assert_eq!(draft.protocol(), ProtocolKind::Serial);

        panel.switch_protocol(ProtocolKind::Ssh);
        assert!(panel.protocol_draft().is_none());
        assert_eq!(
            panel
                .draft()
                .expect("the SSH form is back")
                .text(HostField::Name),
            "rack 4"
        );
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn the_list_carries_desktop_and_serial_connections_beside_the_hosts() {
        let server = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
        let mut book = HostBook::from_hosts(vec![server.clone()]).expect("one host");
        let office = rdp_record("Office", "10.0.0.9", "alice");
        let console = serial_record("Console", "COM3");
        book.insert_connection(office.clone()).expect("inserted");
        book.insert_connection(console.clone()).expect("inserted");
        let groups = GroupBook::new();
        let no_sessions = |_: HostId| false;

        let mut panel = HostsPanel::new();
        let list = panel.list(&book, &groups, &no_sessions);
        assert_eq!(list.matched_len(), 3, "one host and two connections");
        assert_eq!(list.total(), 3);
        let listed: Vec<HostId> = list
            .rows()
            .iter()
            .filter_map(|row| match row {
                HostListRow::Connection(row) => Some(row.id),
                HostListRow::Host(host) => Some(host.id),
                HostListRow::Group(_) => None,
            })
            .collect();
        assert!(listed.contains(&server.id()));
        assert!(listed.contains(&office.id()));
        assert!(listed.contains(&console.id()));

        // The selection is an SSH operation, so it never picks up a connection.
        assert_eq!(list.ids_in_scope(SelectionScope::AllHosts), [server.id()]);

        // The recent view is a sign-in history, which a connection has none of yet.
        panel.select_view(HostView::Recent);
        let recent = panel.list(&book, &groups, &no_sessions);
        assert!(
            !recent
                .rows()
                .iter()
                .any(|row| matches!(row, HostListRow::Connection(_))),
            "a connection is not in the recent view"
        );
    }

    #[test]
    fn a_search_finds_a_connection_by_its_protocol_or_its_target() {
        let mut book = HostBook::from_hosts(vec![host("web", "10.0.0.5", 22, "deploy", None)])
            .expect("one host");
        let office = rdp_record("Office", "10.0.0.9", "alice");
        let console = serial_record("Console", "COM3");
        book.insert_connection(office.clone()).expect("inserted");
        book.insert_connection(console.clone()).expect("inserted");
        let groups = GroupBook::new();
        let no_sessions = |_: HostId| false;
        let mut panel = HostsPanel::new();

        let names = |panel: &HostsPanel| -> Vec<HostId> {
            panel
                .list(&book, &groups, &no_sessions)
                .rows()
                .iter()
                .filter_map(|row| match row {
                    HostListRow::Connection(row) => Some(row.id),
                    HostListRow::Host(host) => Some(host.id),
                    HostListRow::Group(_) => None,
                })
                .collect()
        };

        panel.set_search("rdp");
        assert_eq!(names(&panel), [office.id()]);
        panel.set_search("COM3");
        assert_eq!(names(&panel), [console.id()]);
        panel.set_search("alice@10.0.0.9");
        assert_eq!(names(&panel), [office.id()]);
        panel.set_search("web");
        assert_eq!(names(&panel), [book.hosts()[0].id()]);
        panel.set_search("warehouse");
        assert!(names(&panel).is_empty());
        panel.set_search("");

        // The status filter keeps its SSH meaning: a connection has no sign-in yet.
        panel.set_status_filter(HostStatusFilter::NeverConnected);
        assert_eq!(names(&panel).len(), 3);
        panel.set_status_filter(HostStatusFilter::Recent);
        assert!(
            !names(&panel).contains(&office.id()),
            "a connection is not a recent sign-in"
        );
    }
    #[test]
    fn an_address_typed_like_ssh_fills_the_user_and_the_port() {
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Address, "deploy@10.0.0.12:2222");
        assert!(draft.split_address());
        assert_eq!(draft.text(HostField::Address), "10.0.0.12");
        assert_eq!(draft.text(HostField::User), "deploy");
        assert_eq!(draft.text(HostField::Port), "2222");

        // A user typed on purpose is not overwritten by a paste.
        let mut typed = HostDraft::create();
        typed.set_text(HostField::User, "ada");
        typed.set_text(HostField::Address, "root@example.com");
        assert!(typed.split_address());
        assert_eq!(typed.text(HostField::User), "ada");
        assert_eq!(typed.text(HostField::Address), "example.com");

        // A plain host and an IPv6 literal are left alone.
        let mut plain = HostDraft::create();
        plain.set_text(HostField::Address, "example.com");
        assert!(!plain.split_address());
        let mut six = HostDraft::create();
        six.set_text(HostField::Address, "fe80::1");
        assert!(!six.split_address());
        assert_eq!(six.text(HostField::Address), "fe80::1");
    }

    #[test]
    fn a_new_host_signs_in_automatically_and_is_named_after_its_address() {
        let mut draft = HostDraft::create();
        assert_eq!(draft.auth(), AuthMethodKind::Auto);
        assert!(!draft.has_advanced(), "a new host folds nothing it uses");
        draft.set_text(HostField::Address, "10.0.0.12");
        draft.set_text(HostField::User, "root");
        let edit = draft.build(None).expect("a valid host");
        let host = edit.host();
        assert!(edit.replaces().is_none(), "a new host is created");
        assert_eq!(host.name(), "10.0.0.12");
        assert_eq!(host.auth(), Some(AuthMethodKind::Auto));
    }
    use crate::app::copy::{CHINESE, ENGLISH};
    use shellune_storage::HostBook;

    fn host(name: &str, address: &str, port: u16, user: &str, group: Option<&str>) -> HostConfig {
        let mut host = HostConfig::new(name, address, port, user).expect("a valid host");
        host.set_group(group);
        host
    }

    #[test]
    fn the_connection_page_keeps_the_numbers_it_reads_back() {
        let defaults = ConnectionDefaults::new(45, 4, 12).expect("valid defaults");
        let draft = ConnectionDraft::of(defaults);
        assert_eq!(draft.resolve(), Ok(defaults));
        assert_eq!(draft.text(ConnectionField::KeepaliveInterval), "45");
        assert_eq!(draft.error(), None);
        assert_eq!(
            draft.detection_window_secs(),
            Some(180),
            "45 s times 4 probes is when the link is given up on"
        );
    }

    #[test]
    fn zero_switches_keepalive_off_and_is_not_a_refusal() {
        let mut draft = ConnectionDraft::of(ConnectionDefaults::default());
        assert!(draft.keepalive_on());
        draft.set_keepalive(false);
        assert_eq!(draft.text(ConnectionField::KeepaliveInterval), "0");
        assert!(!draft.keepalive_on());
        assert_eq!(draft.error(), None, "zero is a value, not a mistake");
        assert_eq!(draft.detection_window_secs(), None);
        let written = draft.resolve().expect("zero is a usable interval");
        assert_eq!(written.keepalive_interval_secs(), 0);
        assert!(written.policy().keepalive().is_none());

        // Switching it back on restores what the user last chose rather than the
        // documented default.
        let mut chosen = ConnectionDraft::of(ConnectionDefaults::new(90, 3, 20).expect("valid"));
        chosen.set_keepalive(false);
        chosen.set_keepalive(true);
        assert_eq!(chosen.text(ConnectionField::KeepaliveInterval), "90");
    }

    #[test]
    fn an_unusable_number_is_refused_in_its_own_field() {
        let mut draft = ConnectionDraft::of(ConnectionDefaults::default());
        draft.set_text(ConnectionField::KeepaliveMisses, "0");
        let (field, problem) = draft.error().expect("zero probes is refused");
        assert_eq!(field, ConnectionField::KeepaliveMisses);
        assert!(
            matches!(problem, ConnectionInputError::Refused(_)),
            "the domain refused the range, got {problem:?}"
        );
        assert_eq!(
            draft.text(ConnectionField::KeepaliveMisses),
            "0",
            "the refused text stays in the field the user typed it into"
        );
        assert!(
            draft.resolve().is_err(),
            "an unusable number is not written to the file"
        );

        draft.set_text(ConnectionField::KeepaliveMisses, "-3");
        let (field, problem) = draft.error().expect("a negative count is refused");
        assert_eq!(field, ConnectionField::KeepaliveMisses);
        assert_eq!(
            problem,
            &ConnectionInputError::Negative {
                text: "-3".to_owned()
            }
        );

        draft.set_text(ConnectionField::KeepaliveMisses, "soon");
        assert_eq!(
            draft.error().map(|(field, _)| field),
            Some(ConnectionField::KeepaliveMisses)
        );

        // A number above the supported interval is refused rather than clamped.
        draft.set_text(ConnectionField::KeepaliveInterval, "99999");
        assert_eq!(
            draft.error().map(|(field, _)| field),
            Some(ConnectionField::KeepaliveInterval)
        );

        // Fixing the numbers clears the reason, wherever it pointed.
        draft.set_text(ConnectionField::KeepaliveInterval, "30");
        draft.set_text(ConnectionField::KeepaliveMisses, "3");
        assert_eq!(draft.error(), None);
        assert_eq!(draft.resolve(), Ok(ConnectionDefaults::default()));
    }

    #[test]
    fn the_sentence_about_a_refusal_names_the_limit_in_both_languages() {
        let problem =
            ConnectionInputError::Refused(ConnectionValueError::KeepaliveMaxMissesOutOfRange {
                value: 0,
                max: MAX_KEEPALIVE_MAX_MISSES,
            });
        let english = connection_problem_text(&problem, crate::app::copy::Locale::English);
        assert!(english.contains("100"), "{english}");
        assert!(english.contains("dead link"), "{english}");
        let chinese = connection_problem_text(&problem, crate::app::copy::Locale::Chinese);
        assert!(chinese.contains("100"), "{chinese}");
        assert!(chinese.contains("判定断开"), "{chinese}");
    }

    #[test]
    fn a_host_says_inherit_off_or_its_own_numbers() {
        let defaults = ConnectionDefaults::new(45, 4, 12).expect("valid defaults");

        // A host saved before the choice existed inherits, and its form starts from the
        // numbers it would really be dialled with.
        let mut draft = HostDraft::create();
        draft.refresh_connection_defaults(defaults);
        assert_eq!(draft.connection().choice(), ConnectionChoice::Inherit);
        assert_eq!(
            draft.connection().text(ConnectionField::KeepaliveInterval),
            "45"
        );
        assert_eq!(draft.connection().resolve(), Ok(None));

        // Override states all three, and they are what the record keeps.
        let mut overriding = HostDraft::create();
        overriding.refresh_connection_defaults(defaults);
        overriding
            .connection_mut()
            .set_choice(ConnectionChoice::Override);
        overriding
            .connection_mut()
            .set_text(ConnectionField::KeepaliveInterval, "15");
        overriding
            .connection_mut()
            .set_text(ConnectionField::KeepaliveMisses, "2");
        overriding
            .connection_mut()
            .set_text(ConnectionField::ConnectTimeout, "9");
        assert_eq!(overriding.connection().detection_window_secs(), Some(30));
        let record = overriding
            .connection()
            .resolve()
            .expect("valid numbers")
            .expect("an override states a record");
        assert_eq!(record.keepalive_interval_secs(), Some(15));
        assert_eq!(record.keepalive_max_misses(), Some(2));
        assert_eq!(record.connect_timeout_secs(), Some(9));

        // Off is the switch, and it is not the same as inheriting.
        let mut off = HostDraft::create();
        off.refresh_connection_defaults(defaults);
        off.connection_mut().set_choice(ConnectionChoice::Off);
        let record = off
            .connection()
            .resolve()
            .expect("off needs no numbers")
            .expect("off is a record");
        assert_eq!(record.keepalive_interval_secs(), Some(0));
        assert!(
            defaults.policy_for(Some(record)).keepalive().is_none(),
            "the host is dialled without a probe even though the default has one"
        );
    }

    #[test]
    fn a_host_form_refuses_an_unusable_override_and_keeps_the_typed_text() {
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Name, "web");
        draft.set_text(HostField::Address, "10.0.0.2");
        draft.set_text(HostField::User, "deploy");
        draft
            .connection_mut()
            .set_choice(ConnectionChoice::Override);
        draft
            .connection_mut()
            .set_text(ConnectionField::KeepaliveMisses, "0");
        assert_eq!(
            draft.connection().error().map(|(field, _)| field),
            Some(ConnectionField::KeepaliveMisses)
        );
        let refusal = draft.build(None).expect_err("the form is refused");
        assert!(
            refusal.contains(ConnectionField::KeepaliveMisses.label(crate::app::copy::ux())),
            "{refusal}"
        );
        assert_eq!(
            draft.connection().text(ConnectionField::KeepaliveMisses),
            "0",
            "nothing was corrected behind the user"
        );
    }

    #[test]
    fn a_saved_host_reopens_with_the_choice_it_was_stored_with() {
        let defaults = ConnectionDefaults::default();
        let mut host = host("web", "10.0.0.2", 22, "deploy", None);
        assert_eq!(
            HostDraft::edit(&host).connection().choice(),
            ConnectionChoice::Inherit,
            "a host with no record inherits"
        );

        host.set_connection(Some(HostConnection::keepalive_off()));
        let mut draft = HostDraft::edit(&host);
        draft.refresh_connection_defaults(defaults);
        assert_eq!(draft.connection().choice(), ConnectionChoice::Off);

        host.set_connection(Some(
            HostConnection::new(Some(20), Some(5), Some(8)).expect("valid"),
        ));
        let mut draft = HostDraft::edit(&host);
        draft.refresh_connection_defaults(defaults);
        assert_eq!(draft.connection().choice(), ConnectionChoice::Override);
        assert_eq!(
            draft.connection().text(ConnectionField::ConnectTimeout),
            "8"
        );

        // A record that states only one field is shown as an override with the others
        // resolved from the default, so saving it writes what the form shows.
        host.set_connection(Some(
            HostConnection::new(None, Some(6), None).expect("valid"),
        ));
        let mut partial = HostDraft::edit(&host);
        partial.refresh_connection_defaults(ConnectionDefaults::new(50, 3, 25).expect("valid"));
        assert_eq!(partial.connection().choice(), ConnectionChoice::Override);
        assert_eq!(
            partial
                .connection()
                .text(ConnectionField::KeepaliveInterval),
            "50"
        );
        assert_eq!(
            partial.connection().text(ConnectionField::KeepaliveMisses),
            "6"
        );
        assert_eq!(
            partial.connection().text(ConnectionField::ConnectTimeout),
            "25"
        );
    }

    #[test]
    fn the_copy_protocol_belongs_to_the_host_and_defaults_to_sftp() {
        let mut draft = HostDraft::create();
        assert_eq!(
            draft.protocol(),
            TransferProtocol::Sftp,
            "a new host copies over SFTP"
        );
        draft.set_text(HostField::Name, "web");
        draft.set_text(HostField::Address, "10.0.0.5");
        draft.set_text(HostField::User, "deploy");
        let edit = draft.build(None).expect("a valid host");
        assert_eq!(edit.host().transfer_protocol(), TransferProtocol::Sftp);
        assert!(
            !serde_json::to_string(edit.host())
                .expect("the host serializes")
                .contains("transfer_protocol"),
            "the default is not stored as a field, so an older record stays byte-identical"
        );

        // Choosing SCP travels with the host, so the next connection starts there.
        draft.set_protocol(TransferProtocol::Scp);
        let edit = draft.build(None).expect("a valid host");
        assert_eq!(edit.host().transfer_protocol(), TransferProtocol::Scp);
        let reopened = HostDraft::edit(edit.host());
        assert_eq!(
            reopened.protocol(),
            TransferProtocol::Scp,
            "editing a host shows the protocol it will copy with"
        );

        // Choosing the default again removes the field instead of encoding it twice.
        let mut reopened = reopened;
        assert!(reopened.set_protocol(TransferProtocol::Sftp));
        assert!(!reopened.set_protocol(TransferProtocol::Sftp));
        let saved = reopened.build(None).expect("a valid host");
        assert_eq!(saved.host().transfer_protocol(), TransferProtocol::Sftp);
        assert!(
            !serde_json::to_string(saved.host())
                .expect("the host serializes")
                .contains("transfer_protocol")
        );
    }

    #[test]
    fn a_new_form_starts_with_the_default_port_and_no_content() {
        let draft = HostDraft::create();
        assert_eq!(draft.text(HostField::Port), "22");
        assert_eq!(draft.text(HostField::Name), "");
        assert_eq!(draft.editing(), None);
        assert_eq!(
            draft.build(None),
            Err(crate::app::copy::ux().validation_name_empty.to_owned())
        );
    }

    #[test]
    fn a_port_is_refused_by_the_domain_when_it_is_outside_the_tcp_range() {
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Name, "web");
        draft.set_text(HostField::Address, "10.0.0.5");
        draft.set_text(HostField::User, "deploy");

        draft.set_text(HostField::Port, "0");
        let error = draft.build(None).expect_err("port 0 is not usable");
        assert!(
            error.contains("1-65535"),
            "the reason names the range: {error}"
        );

        draft.set_text(HostField::Port, "70000");
        let error = draft.build(None).expect_err("port 70000 is not usable");
        assert!(
            error.contains("70000"),
            "the reason names the value: {error}"
        );

        draft.set_text(HostField::Port, "ssh");
        let error = draft.build(None).expect_err("a word is not a port");
        assert!(error.contains("ssh"), "the reason names the value: {error}");

        draft.set_text(HostField::Port, "2222");
        let edit = draft.build(None).expect("a valid host");
        assert_eq!(edit.host().port().get(), 2222);
        assert_eq!(edit.host().target(), "deploy@10.0.0.5:2222");
        assert_eq!(edit.replaces(), None);
    }

    #[test]
    fn an_empty_port_field_means_the_ssh_default() {
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Name, "web");
        draft.set_text(HostField::Address, "10.0.0.5");
        draft.set_text(HostField::User, "deploy");
        draft.set_text(HostField::Port, "   ");
        let edit = draft.build(None).expect("an empty port is the default");
        assert_eq!(edit.host().port().get(), 22);
    }

    #[test]
    fn a_blank_group_is_no_group_and_an_edit_keeps_the_identifier() {
        let saved = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
        let mut draft = HostDraft::edit(&saved);
        assert_eq!(draft.editing(), Some(saved.id()));
        assert_eq!(draft.text(HostField::Group), "Prod");

        draft.set_text(HostField::Group, "   ");
        draft.set_text(HostField::Address, "web.example.org");
        let edit = draft.build(Some(&saved)).expect("a valid edit");
        assert_eq!(edit.host().id(), saved.id(), "an edit keeps the identifier");
        assert_eq!(edit.replaces(), Some(saved.id()));
        assert_eq!(edit.host().group(), None);
        assert_eq!(edit.host().address(), "web.example.org");
    }

    #[test]
    fn a_rejected_edit_leaves_the_saved_host_alone() {
        let saved = host("web", "10.0.0.5", 22, "deploy", None);
        let mut draft = HostDraft::edit(&saved);
        draft.set_text(HostField::Port, "0");
        assert!(draft.build(Some(&saved)).is_err());
        assert_eq!(saved.port().get(), 22);
        assert_eq!(
            draft.text(HostField::Port),
            "0",
            "the field keeps what was typed"
        );
    }

    #[test]
    fn the_views_read_the_same_records_and_the_search_filters_all_of_them() {
        let web = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
        let api = host("api", "api.example.org", 2222, "svc", Some("prod"));
        let lab = host("lab", "lab.internal", 22, "root", None);
        let mut book = HostBook::from_hosts(vec![web.clone(), api, lab]).expect("distinct hosts");
        book.record_connection(web.id(), 1_700_000_000)
            .expect("recorded");

        // No window holds a session here, so the status filter has nothing to find.
        let no_sessions = |_: HostId| false;
        let groups = GroupBook::new();

        let mut panel = HostsPanel::new();
        assert_eq!(panel.view(), HostView::All);
        assert_eq!(panel.list(&book, &groups, &no_sessions).matched_len(), 3);
        assert_eq!(
            panel.list(&book, &groups, &no_sessions).rows().len(),
            3,
            "the flat view draws one row per host"
        );

        panel.select_view(HostView::Recent);
        assert_eq!(
            panel.list(&book, &groups, &no_sessions).rows().len(),
            1,
            "only a real connection is recent"
        );

        panel.set_search("prod");
        assert_eq!(
            panel.list(&book, &groups, &no_sessions).matched_len(),
            1,
            "the recent view is a filter too: current results name only the rows it shows"
        );
        assert_eq!(
            panel.list(&book, &groups, &no_sessions).rows().len(),
            1,
            "the recent view applies the same search"
        );

        panel.set_search("nothing matches this");
        assert_eq!(panel.list(&book, &groups, &no_sessions).matched_len(), 0);
        assert!(panel.list(&book, &groups, &no_sessions).is_empty());
    }

    #[test]
    fn a_host_that_turns_probing_off_but_keeps_its_timeout_stays_an_override() {
        let mut record = HostConnection::keepalive_off();
        record
            .set_connect_timeout_secs(Some(45))
            .expect("a stated timeout");
        let draft = HostConnectionDraft::of(Some(record), ConnectionDefaults::default());
        assert_eq!(
            draft.choice(),
            ConnectionChoice::Override,
            "turning probing off is not the same record as stating a timeout"
        );
        let kept = draft
            .resolve()
            .expect("the stated numbers are valid")
            .expect("the host states them");
        assert_eq!(kept.keepalive_interval_secs(), Some(0));
        assert_eq!(kept.connect_timeout_secs(), Some(45));
    }

    #[test]
    fn the_host_form_keeps_a_nested_group_path_and_a_blank_field_clears_it() {
        let mut saved = host("web", "10.0.0.5", 22, "deploy", None);
        saved.set_group_path(Some(GroupPath::parse("Prod/Web").expect("a path")));

        let mut draft = HostDraft::edit(&saved);
        assert_eq!(draft.group, "Prod/Web", "the form shows the path it stores");
        let edit = draft.build(Some(&saved)).expect("the host is valid");
        assert_eq!(
            edit.host().group_path().map(|path| path.to_string()),
            Some("Prod/Web".to_owned()),
            "saving the form must not flatten the host into a look-alike group"
        );

        draft.group.clear();
        let cleared = draft.build(Some(&saved)).expect("the host is still valid");
        assert_eq!(
            cleared.host().group_path(),
            None,
            "a blank field takes the host out of its group"
        );
    }

    #[test]
    fn a_refused_login_script_is_said_in_the_window_language() {
        use crate::app::copy::Locale;
        let step = shellune_core::LoginStep::new(
            "login:",
            shellune_core::SendText::Text {
                text: "root".to_owned(),
            },
            5,
        )
        .expect("a valid step");
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Address, "10.0.0.5");
        draft.set_text(HostField::User, "deploy");
        draft.set_login_script(vec![step; shellune_core::MAX_LOGIN_STEPS + 1]);
        let problem = shellune_core::AutomationProblem::TooManySteps {
            max: shellune_core::MAX_LOGIN_STEPS,
        };
        for locale in [Locale::Chinese, Locale::English] {
            locale.set_current();
            let refusal = draft
                .build(None)
                .expect_err("a script over the limit is refused");
            assert_eq!(
                refusal,
                crate::app::copy::automation_problem_text(&problem, locale),
                "the form says it like the automation editor does"
            );
        }
        Locale::English.set_current();
    }

    #[test]
    fn opening_a_form_clears_a_previous_message_and_question() {
        let saved = host("web", "10.0.0.5", 22, "deploy", None);
        let mut panel = HostsPanel::new();
        panel.set_message("Host saved.", false);
        panel.ask_delete(saved.id());
        assert_eq!(panel.pending_delete(), Some(saved.id()));

        panel.open_create();
        assert!(panel.is_editing());
        assert_eq!(panel.pending_delete(), None);
        assert!(panel.message().is_none());

        panel.open_edit(&saved);
        assert_eq!(panel.draft().and_then(HostDraft::editing), Some(saved.id()));
        panel.close_editor();
        assert!(!panel.is_editing());
    }

    #[test]
    fn switching_the_view_drops_a_question_about_the_previous_one() {
        let saved = host("web", "10.0.0.5", 22, "deploy", None);
        let mut panel = HostsPanel::new();
        panel.ask_delete(saved.id());
        panel.select_view(HostView::Recent);
        assert_eq!(panel.view(), HostView::Recent);
        assert_eq!(panel.pending_delete(), None);
    }

    #[test]
    fn unix_seconds_are_shown_as_a_readable_utc_instant() {
        assert_eq!(format_unix(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_unix(1_700_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(format_unix(1_700_000_100), "2023-11-14 22:15 UTC");
        assert_eq!(format_unix(951_782_400), "2000-02-29 00:00 UTC");
    }

    #[test]
    fn the_import_panel_drops_a_result_that_belongs_to_another_path() {
        let mut panel = ImportPanel::new();
        assert!(!panel.is_open());
        assert_eq!(panel.path(), DEFAULT_CONFIG_TEXT);
        assert!(panel.preview().is_none());
        assert!(panel.error().is_none());

        panel.open("C:/Users/example/.ssh/config");
        assert!(panel.is_open());
        assert_eq!(panel.path(), "C:/Users/example/.ssh/config");

        let preview = ImportPreview::from_text(
            "C:/Users/example/.ssh/config",
            "Host web\n    HostName web.example.org\n    User deploy\n",
        )
        .expect("the file parses");
        panel.set_preview(preview, &HostBook::new());
        assert!(panel.preview().is_some());
        assert_eq!(panel.selected_count(), 1, "a new host starts chosen");
        assert!(panel.error().is_none());

        // Editing the path is the start of another question, so the answer to the old
        // one must not stay on screen where it could be applied to the new file.
        panel.set_path("C:/Users/example/other-config");
        assert!(panel.preview().is_none());
        assert!(panel.error().is_none());

        panel.set_error("the file could not be read");
        assert!(panel.error().is_some());
        assert!(panel.preview().is_none());

        panel.close();
        assert!(!panel.is_open());
        assert!(panel.preview().is_none());
        assert_eq!(
            panel.path(),
            "C:/Users/example/other-config",
            "the path is kept for the next time the panel opens"
        );
    }

    #[test]
    fn an_ssh_configuration_is_laid_over_the_saved_hosts_row_by_row() {
        let mut book = HostBook::new();
        book.insert(HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("valid"))
            .expect("added");
        let preview = ImportPreview::from_text(
            "config",
            "\
Host WEB
    HostName other.example.org
    User x

Host prod
    HostName 10.0.0.5
    User deploy

Host bare
    HostName bare.example.org

Host a
    HostName a.example.org
    User ops

Host a2
    HostName A.example.org
    User ops

Host a3
    HostName a.example.org
    User ops
    Port 2200
",
        )
        .expect("the file parses");
        let rows = ssh_import_rows(&preview, &book);
        let duplicates: Vec<Option<&Duplicate>> =
            rows.iter().map(SshImportRow::duplicate).collect();
        assert_eq!(
            duplicates,
            [
                Some(&Duplicate::Name {
                    existing: "web".to_owned()
                }),
                Some(&Duplicate::Endpoint {
                    existing: "web".to_owned()
                }),
                None,
                None,
                Some(&Duplicate::EarlierRow { row: 3 }),
                None,
            ]
        );
        let chosen: Vec<bool> = rows.iter().map(SshImportRow::is_selected).collect();
        assert_eq!(chosen, [false, false, false, true, false, true]);

        let mut panel = ImportPanel::new();
        panel.open("config");
        panel.set_preview(preview, &book);
        assert_eq!(panel.selected_count(), 2);
        assert!(
            !panel.toggle_row(2),
            "a host that cannot be imported stays out"
        );
        assert!(panel.toggle_row(0), "a duplicate can still be chosen");
        assert!(!panel.toggle_row(3));
        let plan = panel.ssh_plan(&book).expect("a preview is on screen");
        let names: Vec<&str> = plan.edits().iter().map(|edit| edit.host().name()).collect();
        assert_eq!(names, ["a3"], "WEB is saved by name and skipped on apply");
        assert_eq!(plan.skipped().len(), 1);
        panel.select_all_rows(true);
        assert!(panel.every_row_chosen());
        assert_eq!(panel.selected_count(), 5);
        panel.select_all_rows(false);
        assert_eq!(panel.selected_count(), 0);
        assert!(panel.ssh_plan(&book).expect("planned").is_empty());

        panel.set_error("gone");
        assert!(panel.ssh_rows().is_empty());
    }

    #[test]
    fn a_jump_host_a_chosen_host_needs_is_ticked_locked_and_counted() {
        let book = HostBook::new();
        let preview = ImportPreview::from_text(
            "config",
            "\
Host bastion
    HostName bastion.example.org
    User ops

Host inner
    HostName inner.example.org
    User ops
    ProxyJump bastion

Host app
    HostName app.internal
    User deploy
    ProxyJump inner

Host loose
    HostName loose.example.org
    User ops
",
        )
        .expect("the file parses");
        let mut panel = ImportPanel::new();
        panel.open("config");
        panel.set_preview(preview, &book);
        panel.select_all_rows(false);
        assert_eq!(panel.selected_count(), 0);
        assert!(
            panel.ssh_rows().iter().all(|row| !row.is_jump()),
            "nothing is needed while nothing is chosen"
        );

        // Choosing app needs inner, and inner needs bastion.
        assert!(panel.toggle_row(2));
        let jumps: Vec<bool> = panel.ssh_rows().iter().map(SshImportRow::is_jump).collect();
        assert_eq!(jumps, [true, true, false, false]);
        let chosen: Vec<bool> = panel
            .ssh_rows()
            .iter()
            .map(SshImportRow::is_chosen)
            .collect();
        assert_eq!(chosen, [true, true, true, false], "the hops are ticked");
        assert_eq!(
            panel.selected_count(),
            3,
            "the button counts the hops the import creates"
        );
        let plan = panel.ssh_plan(&book).expect("planned");
        assert_eq!(plan.edits().len(), 3, "the plan creates the same three");

        // A hop cannot be cleared while the host that needs it is chosen.
        assert!(panel.toggle_row(0), "the hop stays in");
        assert!(panel.ssh_rows()[0].is_jump());
        assert_eq!(panel.selected_count(), 3);

        // Another chosen host adds itself, beside the hops.
        assert!(panel.toggle_row(3));
        assert_eq!(panel.selected_count(), 4);

        // Leaving app out releases both hops.
        assert!(!panel.toggle_row(2));
        let jumps: Vec<bool> = panel.ssh_rows().iter().map(SshImportRow::is_jump).collect();
        assert_eq!(jumps, [false, false, false, false]);
        assert_eq!(panel.selected_count(), 1);
    }

    #[test]
    fn a_saved_connection_of_another_protocol_is_not_an_ssh_name_duplicate() {
        let mut book = HostBook::new();
        book.insert_connection(ConnectionRecord::Telnet(
            TelnetConfig::new("switch", "192.168.1.2").expect("valid"),
        ))
        .expect("added");
        let preview = ImportPreview::from_text(
            "config",
            "\
Host switch
    HostName 192.168.1.2
    User admin
",
        )
        .expect("the file parses");
        let rows = ssh_import_rows(&preview, &book);
        assert_eq!(
            rows[0].duplicate(),
            None,
            "the import plan only skips a saved SSH host of the name"
        );
        assert!(rows[0].is_selected());
        let mut panel = ImportPanel::new();
        panel.set_preview(preview, &book);
        let plan = panel.ssh_plan(&book).expect("planned");
        assert_eq!(plan.edits().len(), 1, "and the plan does create it");
    }

    fn csv_review(text: &str, book: &HostBook) -> ImportReview {
        let preview = shellune_storage::import::csv::from_bytes("t.csv", text.as_bytes())
            .expect("the CSV parses");
        ImportReview::new(preview, book)
    }

    #[test]
    fn switching_the_import_source_drops_what_the_last_one_showed() {
        let mut panel = ImportPanel::new();
        panel.open("config");
        assert_eq!(panel.source(), ImportSource::SshConfig);
        panel.set_review(csv_review(
            "name,host,user\nweb,10.0.0.1,ops\n",
            &HostBook::new(),
        ));
        assert!(panel.review().is_some() && panel.keeps_preview());
        panel.set_search("web");

        assert!(
            !panel.set_source(ImportSource::SshConfig, "config"),
            "the same source"
        );
        assert!(panel.set_source(ImportSource::Client(ImportClient::Csv), ""));
        assert_eq!(panel.source(), ImportSource::Client(ImportClient::Csv));
        assert!(panel.review().is_none() && panel.preview().is_none());
        assert_eq!(panel.path(), "");
        assert_eq!(
            panel.search(),
            "",
            "a phrase for another source starts empty"
        );

        panel.set_review(csv_review(
            "name,host,user\nweb,10.0.0.1,ops\n",
            &HostBook::new(),
        ));
        panel.set_error("broken");
        assert!(
            panel.review().is_none(),
            "a read failure leaves nothing to import"
        );
        assert_eq!(ImportSource::ALL.len(), 6);
        assert!(ImportSource::Client(ImportClient::Xshell).reads_folders());
        assert!(!ImportSource::Client(ImportClient::Csv).reads_folders());
    }

    #[test]
    fn rows_of_a_review_are_chosen_one_by_one_and_all_at_once() {
        let mut book = HostBook::new();
        book.insert(HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("valid"))
            .expect("inserted");
        let mut panel = ImportPanel::new();
        panel.open_on(ImportSource::Client(ImportClient::Csv), "t.csv");
        panel.set_review(csv_review(
            "name,host,user\nweb,10.9.9.9,x\nfresh,10.0.0.7,ops\nnouser,10.0.0.8,\n",
            &book,
        ));
        let chosen = |panel: &ImportPanel| -> Vec<bool> {
            panel
                .review()
                .expect("reviewed")
                .rows()
                .iter()
                .map(ReviewRow::is_selected)
                .collect()
        };
        assert_eq!(chosen(&panel), [false, true, false]);
        assert!(panel.toggle_row(0), "a duplicate can be chosen on purpose");
        assert!(!panel.toggle_row(1));
        assert!(
            !panel.toggle_row(2),
            "a row without a user cannot be chosen"
        );
        assert_eq!(chosen(&panel), [true, false, false]);
        panel.select_all_rows(true);
        assert_eq!(chosen(&panel), [true, true, false]);
        panel.select_all_rows(false);
        assert_eq!(chosen(&panel), [false, false, false]);

        panel.set_search("10.0.0.7");
        let rows: Vec<usize> = panel
            .matching_rows()
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        assert_eq!(rows, [1], "the row keeps its position in the source");
    }

    #[test]
    fn a_session_without_a_way_to_sign_in_is_marked_credential_missing() {
        let review = csv_review(
            "name,protocol,host,user,identity_file\n\
             a,ssh,10.0.0.1,ops,\n\
             b,ssh,10.0.0.2,ops,~/.ssh/here\n\
             c,ssh,10.0.0.3,ops,~/.ssh/gone\n\
             d,rdp,10.0.0.4,ops,\n\
             e,telnet,10.0.0.5,ops,\n\
             f,serial,COM3,,\n\
             g,ssh,10.0.0.6,,\n",
            &HostBook::new(),
        );
        let missing = |path: &str| path.ends_with("gone");
        let marked: Vec<bool> = review
            .rows()
            .iter()
            .map(|row| import_credential_missing(row.candidate(), &missing))
            .collect();
        assert_eq!(
            marked,
            [true, false, true, true, false, false, false],
            "SSH without a key here and RDP are marked; Telnet, serial and rows that cannot be imported are not"
        );
    }

    #[test]
    fn a_saved_connection_without_a_stored_way_to_sign_in_is_marked() {
        let bare = HostConfig::new("bare", "10.0.0.1", 22, "ops").expect("valid");
        assert!(
            host_credential_missing(&bare),
            "an imported host with no key"
        );

        let mut keyed = bare.clone();
        keyed.set_identity_file(Some("~/.ssh/id_ed25519"));
        assert!(!host_credential_missing(&keyed), "a key file is a way in");

        let mut chosen = bare.clone();
        chosen.set_auth(Some(AuthMethodKind::Password));
        assert!(
            !host_credential_missing(&chosen),
            "a method chosen in the form is the user's decision"
        );

        let rdp = RdpConfig::new("office", "192.168.1.20", Some("alice")).expect("valid");
        assert!(record_credential_missing(&ConnectionRecord::Rdp(
            rdp.clone()
        )));
        let mut saved = rdp;
        saved.set_remember_secret(true);
        assert!(!record_credential_missing(&ConnectionRecord::Rdp(saved)));
        let vnc = VncConfig::new("lab", "192.168.1.30").expect("valid");
        assert!(record_credential_missing(&ConnectionRecord::Vnc(vnc)));
        let telnet = TelnetConfig::new("switch", "192.168.1.2").expect("valid");
        assert!(!record_credential_missing(&ConnectionRecord::Telnet(
            telnet
        )));
        let serial = SerialConfig::new("console", "COM3").expect("valid");
        assert!(!record_credential_missing(&ConnectionRecord::Serial(
            serial
        )));
        assert!(record_credential_missing(&ConnectionRecord::Ssh(bare)));
    }

    #[test]
    fn a_client_import_message_names_the_client_and_what_needs_a_look() {
        let strings = &crate::app::copy::ENGLISH_IMPORT;
        let (message, failed) = client_import_message(strings, ImportClient::Putty, 3, 1, 2, &[]);
        assert!(!failed);
        assert!(
            message.contains("PuTTY") && message.contains('3'),
            "{message}"
        );
        assert!(
            message.contains("renamed") && message.contains("credential"),
            "{message}"
        );
        let (message, failed) = client_import_message(strings, ImportClient::Csv, 0, 0, 0, &[]);
        assert!(!failed);
        assert!(
            !message.contains("renamed") && !message.contains("credential"),
            "{message}"
        );
    }

    #[test]
    fn an_import_message_states_what_was_written_and_what_was_not() {
        let (message, failed) = import_message(&ENGLISH, 2, 1, 3, &[]);
        assert!(!failed);
        assert!(message.contains('2'), "{message}");
        assert!(message.contains("Imported"), "{message}");
        assert!(message.contains("need review"), "{message}");
        assert!(message.contains("skipped"), "{message}");

        let (chinese, chinese_failed) = import_message(&CHINESE, 2, 1, 3, &[]);
        assert!(!chinese_failed);
        assert!(chinese.contains("已导入"), "{chinese}");
        assert!(chinese.contains("需复核"), "{chinese}");

        let (clean, clean_failed) = import_message(&ENGLISH, 8, 0, 0, &[]);
        assert!(!clean_failed);
        assert_eq!(clean, "Imported 8 hosts", "zero counts are left out");
        let (one, _) = import_message(&ENGLISH, 1, 0, 2, &[]);
        assert_eq!(one, "Imported 1 host · skipped 2");

        let withheld = vec![(
            "through-bastion".to_owned(),
            "ProxyJump was not applied".to_owned(),
        )];
        let (partial, partial_failed) = import_message(&ENGLISH, 2, 1, 0, &withheld);
        assert!(partial_failed);
        assert!(partial.contains("through-bastion"), "{partial}");
        assert!(partial.contains("not imported"), "{partial}");
        assert!(partial.contains("ProxyJump was not applied"), "{partial}");
    }

    #[test]
    fn the_group_tree_counts_every_host_once_under_its_own_group() {
        // The tree is flattened from group headers and hosts; a host that appears twice,
        // or not at all, is a sidebar that disagrees with the file it was read from.
        let web = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
        let api = host("api", "api.example.org", 2222, "svc", Some("Prod"));
        let lab = host("lab", "lab.internal", 22, "root", None);
        let mut book = HostBook::from_hosts(vec![web.clone(), api.clone(), lab.clone()])
            .expect("distinct hosts");
        let mut groups = GroupBook::new();
        groups
            .insert(&GroupPath::parse("Prod").expect("a valid path"))
            .expect("the tree accepts it");

        let no_sessions = |_: HostId| false;
        let mut panel = HostsPanel::new();
        let tree = panel.group_tree(&book, &groups, &no_sessions);
        let headers: Vec<(Option<GroupPath>, usize)> = tree
            .iter()
            .map(|group| (group.path.clone(), group.hosts))
            .collect();
        assert_eq!(
            headers,
            vec![
                (Some(GroupPath::parse("Prod").expect("a valid path")), 2),
                (None, 1),
            ],
            "the named group and the hosts without one each get a header with their count"
        );
        // The list itself is flat: every host once, in saved order, with no header.
        let list = panel.list(&book, &groups, &no_sessions);
        let hosts: Vec<HostId> = list
            .rows()
            .iter()
            .filter_map(|row| match row {
                HostListRow::Host(host) => Some(host.id),
                HostListRow::Group(_) | HostListRow::Connection(_) => None,
            })
            .collect();
        assert_eq!(hosts, vec![web.id(), api.id(), lab.id()]);
        assert_eq!(list.rows().len(), 3, "no header in the flat list");

        // Closing a group in the tree changes what the tree draws, not its count.
        panel.toggle_group(&GroupPath::parse("Prod").expect("a valid path"));
        let closed = panel.group_tree(&book, &groups, &no_sessions);
        assert_eq!(closed[0].hosts, 2);
        assert_eq!(panel.list(&book, &groups, &no_sessions).matched_len(), 3);

        // A host that is edited away leaves the list with it.
        book.remove(lab.id()).expect("the host is saved");
        assert_eq!(panel.list(&book, &groups, &no_sessions).matched_len(), 2);
    }

    #[test]
    fn the_group_tree_reaches_and_counts_groups_named_only_by_other_protocols() {
        // A desktop or serial connection names its group as text, without adding it to
        // the saved tree. The sidebar still has to offer that group, and count it the
        // way the list it opens and the delete dialog do (R2, R7).
        let web = host("web", "10.0.0.2", 22, "deploy", Some("Prod"));
        let mut db = host("db", "10.0.0.3", 22, "deploy", None);
        db.set_group_path(Some(GroupPath::parse("Prod/DB").expect("a valid path")));
        let mut book = HostBook::from_hosts(vec![web.clone(), db.clone()]).expect("distinct hosts");
        let office = GroupPath::parse("Office").expect("a valid path");
        let mut desk =
            RdpConfig::new("desk", "10.0.0.7:3389", Some("alice")).expect("a valid record");
        desk.set_group_path(Some(office.clone()));
        let desk = ConnectionRecord::Rdp(desk);
        let desk_id = desk.id();
        book.insert_connection(desk).expect("a new connection");
        let mut console =
            RdpConfig::new("console", "10.0.0.8:3389", Some("admin")).expect("a valid record");
        console.set_group_path(Some(GroupPath::parse("Prod/DB").expect("a valid path")));
        book.insert_connection(ConnectionRecord::Rdp(console))
            .expect("a new connection");
        let groups = GroupBook::new();

        let no_sessions = |_: HostId| false;
        let mut panel = HostsPanel::new();
        let named: Vec<(String, usize)> = panel
            .group_tree(&book, &groups, &no_sessions)
            .iter()
            .filter_map(|group| {
                group
                    .path
                    .as_ref()
                    .map(|path| (path.to_canonical(), group.hosts))
            })
            .collect();
        assert_eq!(
            named,
            vec![
                ("Office".to_owned(), 1),
                ("Prod".to_owned(), 3),
                ("Prod/DB".to_owned(), 2),
            ],
            "a group only a desktop record names is in the tree, and every protocol counts"
        );
        // The sidebar count agrees with the list it opens and with the delete dialog.
        for (path, count) in [
            (office.clone(), 1),
            (GroupPath::parse("Prod").expect("a valid path"), 3),
        ] {
            panel.set_group_filter(Some(path.clone()));
            let list = panel.list(&book, &groups, &no_sessions);
            assert_eq!(list.rows().len(), count, "{path:?}");
            assert_eq!(
                book.hosts_under_group(&path).len() + book.connections_under_group(&path).len(),
                count,
                "{path:?}"
            );
        }
        panel.set_group_filter(None);

        // A search that only the desktop record answers keeps its group alone.
        panel.set_search("desk");
        let searched: Vec<(String, usize)> = panel
            .group_tree(&book, &groups, &no_sessions)
            .iter()
            .filter_map(|group| {
                group
                    .path
                    .as_ref()
                    .map(|path| (path.to_canonical(), group.hosts))
            })
            .collect();
        assert_eq!(searched, vec![("Office".to_owned(), 1)]);

        // Once the record leaves, its group leaves the tree with it.
        panel.set_search("");
        book.remove_connection(desk_id)
            .expect("the connection is saved");
        assert!(
            panel
                .group_tree(&book, &groups, &no_sessions)
                .iter()
                .all(|group| group.path.as_ref() != Some(&office))
        );
    }

    #[test]
    fn a_draft_keeps_an_ordered_jump_chain_and_clears_a_blank_proxy_command() {
        let bastion = host("bastion", "10.0.0.1", 22, "jump", None);
        let second = host("edge", "10.0.0.3", 22, "jump", None);
        let web = host("web", "10.0.0.2", 22, "deploy", None);
        let mut draft = HostDraft::edit(&web);
        assert!(draft.jumps().is_empty());
        assert_eq!(draft.text(HostField::ProxyCommand), "");
        assert!(draft.add_jump(bastion.id()));
        assert!(draft.add_jump(second.id()));
        assert!(!draft.add_jump(web.id()), "a host is not a jump to itself");
        assert!(!draft.add_jump(bastion.id()), "a hop is listed once");
        draft.move_jump(1, true);
        assert_eq!(draft.jumps(), &[second.id(), bastion.id()]);
        draft.set_text(HostField::ProxyCommand, "  nc %h %p  ");
        assert!(draft.proxy_conflicts());
        let edit = draft.build(Some(&web)).expect("the host is valid");
        let saved = edit.host();
        assert_eq!(saved.jumps(), &[second.id(), bastion.id()]);
        assert_eq!(saved.proxy_command(), Some("nc %h %p"));

        let mut again = HostDraft::edit(saved);
        assert_eq!(again.jumps(), &[second.id(), bastion.id()]);
        again.remove_jump(0);
        again.set_text(HostField::ProxyCommand, "   ");
        let cleared = again
            .build(Some(saved))
            .expect("clearing the command is valid");
        assert_eq!(cleared.host().jumps(), &[bastion.id()]);
        assert_eq!(cleared.host().proxy_command(), None);
        assert!(!HostDraft::edit(cleared.host()).proxy_conflicts());
    }

    #[test]
    fn a_telnet_chain_is_reordered_one_place_at_a_time() {
        let first = HostConfig::new("first", "203.0.113.5", 22, "ops").expect("host");
        let second = HostConfig::new("second", "203.0.113.6", 22, "ops").expect("host");
        let third = HostConfig::new("third", "203.0.113.7", 22, "ops").expect("host");
        let mut draft = ProtocolDraft::create(ProtocolKind::Telnet);
        for host in [&first, &second, &third] {
            assert!(draft.add_jump(host.id()));
        }
        assert!(!draft.move_jump(0, true), "the first hop cannot go up");
        assert!(!draft.move_jump(2, false), "the last hop cannot go down");
        assert!(
            !draft.move_jump(7, true),
            "a hop that is not there does not move"
        );
        assert_eq!(draft.jumps(), [first.id(), second.id(), third.id()]);
        assert!(draft.move_jump(2, true));
        assert_eq!(draft.jumps(), [first.id(), third.id(), second.id()]);
        assert!(draft.move_jump(0, false));
        assert_eq!(draft.jumps(), [third.id(), first.id(), second.id()]);
        draft.set_text(ConnectionFormField::Address, "10.0.0.7");
        let ConnectionRecord::Telnet(config) = draft.build().expect("valid").record().clone()
        else {
            panic!("a Telnet record");
        };
        assert_eq!(config.jumps(), [third.id(), first.id(), second.id()]);
        assert!(jump_matches(&third, " THI "));
        assert!(jump_matches(&third, "113.7"));
        assert!(!jump_matches(&third, "first"));
    }

    #[test]
    fn the_jump_picker_offers_other_ssh_hosts_by_name_or_address() {
        let bastion = host("Bastion", "10.0.0.1", 22, "jump", None);
        let edge = host("edge", "edge.example.org", 22, "jump", None);
        let web = host("web", "10.0.0.2", 22, "deploy", None);
        let hosts = vec![bastion.clone(), edge.clone(), web.clone()];
        let mut draft = HostDraft::edit(&web);
        assert_eq!(
            draft.jump_candidates(&hosts, ""),
            vec![bastion.id(), edge.id()],
            "everything but the host being edited, in saved order"
        );
        assert_eq!(draft.jump_candidates(&hosts, "bAST"), vec![bastion.id()]);
        assert_eq!(draft.jump_candidates(&hosts, " EXAMPLE "), vec![edge.id()]);
        assert_eq!(draft.jump_candidates(&hosts, "10.0.0"), vec![bastion.id()]);
        assert!(draft.jump_candidates(&hosts, "nothing").is_empty());
        assert!(draft.add_jump(edge.id()));
        assert_eq!(
            draft.jump_candidates(&hosts, ""),
            vec![bastion.id()],
            "a hop already in the chain is not offered again"
        );
        let fresh = HostDraft::create();
        assert_eq!(fresh.jump_candidates(&hosts, "").len(), 3);
    }

    // -- The home dashboard (R1) ------------------------------------------------

    #[test]
    fn the_quick_bar_reads_user_host_and_an_optional_port() {
        assert_eq!(
            parse_quick_target("deploy@10.0.0.5"),
            Some(QuickTarget {
                user: "deploy".to_owned(),
                host: "10.0.0.5".to_owned(),
                port: None,
            })
        );
        assert_eq!(
            parse_quick_target("  ops@db.internal:2222 "),
            Some(QuickTarget {
                user: "ops".to_owned(),
                host: "db.internal".to_owned(),
                port: Some(2222),
            })
        );
        assert_eq!(
            parse_quick_target("root@fe80::1").map(|target| target.port),
            Some(None),
            "an IPv6 literal keeps its colons and has no port read out of it"
        );
        assert_eq!(
            parse_quick_target("ops@db:2222").map(|target| target.label()),
            Some("ops@db:2222".to_owned())
        );
        assert_eq!(
            parse_quick_target("ssh://alice@example.com"),
            Some(QuickTarget {
                user: "alice".to_owned(),
                host: "example.com".to_owned(),
                port: None,
            })
        );
        assert_eq!(
            parse_quick_target("SSH://alice@example.com:2200"),
            Some(QuickTarget {
                user: "alice".to_owned(),
                host: "example.com".to_owned(),
                port: Some(2200),
            })
        );
        let ipv6 = parse_quick_target("alice@[::1]:2222").expect("bracketed IPv6 with port");
        assert_eq!(
            ipv6,
            QuickTarget {
                user: "alice".to_owned(),
                host: "::1".to_owned(),
                port: Some(2222),
            }
        );
        assert_eq!(ipv6.label(), "alice@[::1]:2222");
        assert_eq!(
            parse_quick_target("ssh://alice@[fe80::1]:2222"),
            Some(QuickTarget {
                user: "alice".to_owned(),
                host: "fe80::1".to_owned(),
                port: Some(2222),
            })
        );
        assert_eq!(
            parse_quick_target("alice@[::1]"),
            Some(QuickTarget {
                user: "alice".to_owned(),
                host: "::1".to_owned(),
                port: None,
            })
        );
    }

    #[test]
    fn a_search_word_or_a_broken_address_is_not_dialled() {
        for text in [
            "",
            "prod",
            "10.0.0.5",
            "@host",
            "user@",
            "user@host:",
            "user@host:ssh",
            "user@host:0",
            "user@host:70000",
            "a@b@c",
            "user@ho st",
            "user@host/path",
            "ssh://",
            "ssh://host",
            "user@[::1]:0",
            "user@[::1]:ssh",
            "user@[::1]extra",
            "user@[not-ipv6]:22",
            "user@[::1",
            "a中文",
            "1本地终端",
            "ssh测试",
            "新建本地终端",
        ] {
            assert_eq!(parse_quick_target(text), None, "{text:?} is not an address");
        }
    }

    #[test]
    fn the_sidebar_places_set_the_view_and_the_filters_together() {
        let prod = GroupPath::parse("Prod").expect("a valid path");
        let mut panel = HostsPanel::new();
        assert_eq!(panel.section(), HomeSection::All);
        panel.set_status_filter(HostStatusFilter::Recent);
        panel.set_section(&HomeSection::Favorites);
        assert_eq!(panel.section(), HomeSection::Favorites);
        assert!(panel.filter().favorites());
        panel.set_section(&HomeSection::Group(prod.clone()));
        assert_eq!(panel.section(), HomeSection::Group(prod.clone()));
        assert!(!panel.filter().favorites(), "one place at a time");
        assert_eq!(panel.filter().group(), Some(&prod));
        panel.set_section(&HomeSection::Recent);
        assert_eq!(panel.section(), HomeSection::Recent);
        assert_eq!(panel.view(), HostView::Recent);
        assert_eq!(panel.filter().group(), None);
        panel.set_section(&HomeSection::Vault);
        assert_eq!(panel.section(), HomeSection::Vault);
        assert_eq!(panel.view(), HostView::All);
        assert_eq!(panel.filter().group(), None);
        assert!(!panel.filter().favorites());
        panel.set_section(&HomeSection::All);
        assert_eq!(panel.section(), HomeSection::All);
        assert_eq!(panel.view(), HostView::All);
        assert_eq!(
            panel.filter().status(),
            HostStatusFilter::Recent,
            "a place leaves the status filter as it was"
        );
    }

    #[test]
    fn the_sort_orders_by_name_or_last_connection_and_keeps_saved_order_on_ties() {
        let mut book = HostBook::new();
        let zeta = host("Zeta", "10.0.0.1", 22, "deploy", None);
        let alpha = host("alpha", "10.0.0.2", 22, "deploy", None);
        let mid = host("Mid", "10.0.0.3", 22, "deploy", None);
        let never = host("never", "10.0.0.4", 22, "deploy", None);
        for record in [zeta.clone(), alpha.clone(), mid.clone(), never.clone()] {
            book.insert(record).expect("a new host");
        }
        book.record_connection(mid.id(), 2_000)
            .expect("a saved host");
        book.record_connection(zeta.id(), 1_000)
            .expect("a saved host");
        let groups = GroupBook::new();
        let mut panel = HostsPanel::new();
        let order = |panel: &HostsPanel| -> Vec<HostId> {
            panel
                .list(&book, &groups, &|_| false)
                .rows()
                .iter()
                .filter_map(|row| match row {
                    HostListRow::Host(host) => Some(host.id),
                    HostListRow::Group(_) | HostListRow::Connection(_) => None,
                })
                .collect()
        };
        assert_eq!(
            order(&panel),
            vec![zeta.id(), alpha.id(), mid.id(), never.id()]
        );
        panel.set_sort(HostSort::Name);
        assert_eq!(
            order(&panel),
            vec![alpha.id(), mid.id(), never.id(), zeta.id()],
            "names compare without case"
        );
        panel.set_sort(HostSort::LastConnected);
        assert_eq!(
            order(&panel),
            vec![mid.id(), zeta.id(), alpha.id(), never.id()],
            "newest first; never reached last, in saved order"
        );
    }

    #[test]
    fn an_address_typed_into_the_search_finds_the_host_saved_at_it() {
        let mut book = HostBook::new();
        let api = host("api", "192.0.2.24", 22, "deploy", None);
        let other = host("other", "192.0.2.25", 22, "deploy", None);
        book.insert(api.clone()).expect("a new host");
        book.insert(other).expect("a new host");
        let mut panel = HostsPanel::new();
        panel.set_search("deploy@192.0.2.24");
        let list = panel.list(&book, &GroupBook::new(), &|_| false);
        assert_eq!(
            list.ids_in_scope(SelectionScope::CurrentResults),
            &[api.id()],
            "user@host reads against what a host would dial"
        );
    }

    #[test]
    fn the_favourites_filter_keeps_marked_records_of_any_protocol() {
        let mut book = HostBook::new();
        let web = host("web", "10.0.0.2", 22, "deploy", None);
        let db = host("db", "10.0.0.3", 22, "deploy", None);
        book.insert(web.clone()).expect("a new host");
        book.insert(db.clone()).expect("a new host");
        let desk = ConnectionRecord::Rdp(
            RdpConfig::new("desk", "10.0.0.7:3389", Some("alice")).expect("a valid record"),
        );
        let desk_id = desk.id();
        book.insert_connection(desk).expect("a new connection");
        book.set_favorite(db.id(), true).expect("a saved host");
        book.set_favorite(desk_id, true)
            .expect("a saved connection");

        let mut panel = HostsPanel::new();
        let groups = GroupBook::new();
        assert_eq!(panel.list(&book, &groups, &|_| false).matched_len(), 3);
        panel.set_favorites_filter(true);
        assert!(panel.filter().is_narrowing(), "the filter says it narrows");
        let list = panel.list(&book, &groups, &|_| false);
        assert_eq!(
            list.ssh_ids_in_scope(SelectionScope::CurrentResults),
            &[db.id()]
        );
        assert_eq!(
            list.ids_in_scope(SelectionScope::CurrentResults),
            &[db.id(), desk_id],
            "all-protocol multi-select scope includes both SSH and non-SSH favourites (R11)"
        );
        assert_eq!(
            list.matched_len(),
            2,
            "the favourite connection stays listed"
        );
        panel.clear_filters();
        assert!(!panel.filter().favorites(), "clearing the filters drops it");
        assert_eq!(panel.list(&book, &groups, &|_| false).matched_len(), 3);
    }

    #[test]
    fn sidebar_group_query_keeps_ancestors_disambiguates_duplicate_leaves_and_ignores_host_search()
    {
        let mut book = HostBook::new();
        let mut groups = GroupBook::new();
        let prod_web = GroupPath::parse("Prod/Web").expect("valid path");
        let staging_web = GroupPath::parse("Staging/Web").expect("valid path");
        let prod_db = GroupPath::parse("Prod/DB").expect("valid path");
        groups.insert(&prod_web).expect("insert");
        groups.insert(&staging_web).expect("insert");
        groups.insert(&prod_db).expect("insert");

        let mut h = host("only-db", "10.0.0.10", 22, "ops", None);
        h.set_group_path(Some(prod_db.clone()));
        book.insert(h).expect("insert host");

        let mut panel = HostsPanel::new();
        // Collapse Prod to confirm `has_children` stays true and `group_query` auto-expands it.
        let prod = GroupPath::parse("Prod").expect("valid path");
        panel.set_expanded(&prod, false);
        let collapsed_rows = panel.sidebar_group_rows(&book, &groups, &|_| false);
        let prod_row = collapsed_rows
            .iter()
            .find(|r| r.path == prod)
            .expect("Prod row present");
        assert!(
            prod_row.has_children,
            "collapsed parent must keep its branch chevron"
        );
        assert!(!prod_row.expanded);

        // Set a host search that matches nothing; group locator must still find groups.
        panel.set_search("no-such-host-anywhere");
        panel.set_group_query("web");
        let rows = panel.sidebar_group_rows(&book, &groups, &|_| false);
        let paths: Vec<String> = rows.iter().map(|r| r.path.to_canonical()).collect();
        assert_eq!(paths, vec!["Prod", "Prod/Web", "Staging", "Staging/Web"]);
        assert!(rows.iter().all(|r| r.expanded), "matched paths auto-expand");
        let prod_web_row = rows.iter().find(|r| r.path == prod_web).unwrap();
        let staging_web_row = rows.iter().find(|r| r.path == staging_web).unwrap();
        assert!(
            prod_web_row.show_full_path,
            "duplicate leaf shows full path"
        );
        assert!(
            staging_web_row.show_full_path,
            "duplicate leaf shows full path"
        );

        // Clearing group_query leaves host search untouched.
        panel.set_group_query("");
        assert_eq!(panel.search(), "no-such-host-anywhere");
    }

    #[test]
    fn protocol_filter_combines_with_connected_status_across_all_protocols() {
        let mut book = HostBook::new();
        let groups = GroupBook::new();
        let ssh = host("ssh-box", "10.0.0.1", 22, "ops", None);
        let ssh_id = ssh.id();
        book.insert(ssh).expect("ssh");

        let rdp = rdp_record("rdp-box", "10.0.0.2", "admin");
        let rdp_id = rdp.id();
        book.insert_connection(rdp).expect("rdp");

        let vnc = ConnectionRecord::Vnc(VncConfig::new("vnc-box", "10.0.0.3").expect("valid vnc"));
        let vnc_id = vnc.id();
        book.insert_connection(vnc).expect("vnc");

        let serial = serial_record("com-box", "/dev/ttyUSB0");
        let serial_id = serial.id();
        book.insert_connection(serial).expect("serial");

        let mut panel = HostsPanel::new();
        let open_all = |id: HostId| id == ssh_id || id == rdp_id || id == vnc_id || id == serial_id;
        assert_eq!(panel.list(&book, &groups, &open_all).matched_len(), 4);

        // Connected status filter sees all 4 protocols when open_all is passed.
        panel.set_status_filter(HostStatusFilter::Connected);
        assert_eq!(panel.list(&book, &groups, &open_all).matched_len(), 4);

        // Narrowing by each protocol returns only that protocol.
        for (proto, expected) in [
            (HostProtocolFilter::Ssh, 1),
            (HostProtocolFilter::Rdp, 1),
            (HostProtocolFilter::Vnc, 1),
            (HostProtocolFilter::Serial, 1),
        ] {
            panel.set_protocol_filter(proto);
            assert_eq!(
                panel.list(&book, &groups, &open_all).matched_len(),
                expected,
                "protocol filter {proto:?} keeps its connected record"
            );
        }

        // Combined with non-connected predicate yields 0.
        panel.set_protocol_filter(HostProtocolFilter::Rdp);
        assert_eq!(panel.list(&book, &groups, &|_| false).matched_len(), 0);
    }

    #[test]
    fn filtered_group_paths_searches_hundreds_of_groups_without_an_eight_item_cap() {
        let book = HostBook::new();
        let mut groups = GroupBook::new();
        for i in 0..250 {
            let path = GroupPath::parse(&format!("Region{:02}/Service{:03}", i / 25, i))
                .expect("valid path");
            groups.insert(&path).expect("insert");
        }
        let all = filtered_group_paths(&book, &groups, "");
        assert!(
            all.len() > 250,
            "all saved paths returned without 8-item cap"
        );
        let ranked = filtered_group_paths(&book, &groups, "region0");
        assert!(
            ranked[0].to_canonical() == "Region00",
            "a path that starts with the words comes before one that only holds them: {:?}",
            ranked.first()
        );
        let both = filtered_group_paths(&book, &groups, "region09 service249");
        assert!(
            both.iter().all(|p| p.to_canonical().contains("Service249")),
            "every word narrows the list"
        );
        let narrowed = filtered_group_paths(&book, &groups, "service24");
        assert!(
            narrowed
                .iter()
                .any(|p| p.to_canonical().contains("Service249")),
            "deeply ordered group is reachable by real-time filter"
        );
    }

    #[test]
    fn validation_messages_localize_for_chinese_and_english() {
        let zh = crate::app::copy::ux_for(crate::app::copy::Locale::Chinese);
        let en = crate::app::copy::ux_for(crate::app::copy::Locale::English);
        let zh_port = crate::app::copy::fill(zh.validation_port_not_number, &[("text", "abc")]);
        let en_port = crate::app::copy::fill(en.validation_port_not_number, &[("text", "abc")]);
        assert!(
            zh_port.contains("端口"),
            "expected Chinese port message, got: {zh_port}"
        );
        assert!(
            en_port.contains("port number"),
            "expected English port message, got: {en_port}"
        );

        let mut draft = ProtocolDraft::create(ProtocolKind::Rdp);
        draft.set_text(ConnectionFormField::Address, "10.0.0.1");
        draft.set_text(ConnectionFormField::Port, "abc");
        let err = draft.build().unwrap_err();
        assert_eq!(err.field(), ConnectionFormField::Port);
        assert!(
            err.reason() == en_port || err.reason() == zh_port,
            "validation uses localized template, got: {}",
            err.reason()
        );

        let empty_user = problem_of(shellune_core::ConnectionValidationError::EmptyUser);
        assert_eq!(empty_user.field(), ConnectionFormField::User);
        assert!(
            empty_user.reason() == en.validation_user_empty
                || empty_user.reason() == zh.validation_user_empty,
            "unexpected empty-user message: {}",
            empty_user.reason()
        );

        let invalid_framing =
            problem_of(shellune_core::ConnectionValidationError::InvalidSerialFraming);
        assert_eq!(invalid_framing.field(), ConnectionFormField::DataBits);
        assert!(
            invalid_framing.reason() == en.validation_serial_framing
                || invalid_framing.reason() == zh.validation_serial_framing,
            "unexpected serial framing message: {}",
            invalid_framing.reason()
        );
    }

    #[test]
    fn recent_view_sort_and_status_filters_treat_all_protocols_equally() {
        let web = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
        let idle = host("idle", "10.0.0.6", 22, "deploy", Some("Prod"));
        let mut book = HostBook::from_hosts(vec![web.clone(), idle.clone()]).expect("hosts");
        let office = rdp_record("Office", "10.0.0.9", "alice");
        let wall = ConnectionRecord::Vnc(VncConfig::new("Wall", "10.0.0.7").expect("valid vnc"));
        let console = serial_record("Console", "COM3");
        let untouched_serial = serial_record("Spare", "COM4");
        book.insert_connection(office.clone()).expect("rdp");
        book.insert_connection(wall.clone()).expect("vnc");
        book.insert_connection(console.clone()).expect("serial");
        book.insert_connection(untouched_serial.clone())
            .expect("spare serial");

        book.record_connection(web.id(), 100).expect("ssh recent");
        book.record_connection(wall.id(), 200).expect("vnc recent");
        book.record_connection(console.id(), 300)
            .expect("serial recent");
        book.record_connection(office.id(), 400)
            .expect("rdp recent");

        let groups = GroupBook::new();
        let no_sessions = |_: HostId| false;
        let row_ids = |list: &HostList| -> Vec<HostId> {
            list.rows()
                .iter()
                .filter_map(|row| match row {
                    HostListRow::Host(h) => Some(h.id),
                    HostListRow::Connection(c) => Some(c.id),
                    HostListRow::Group(_) => None,
                })
                .collect()
        };

        let mut panel = HostsPanel::new();
        panel.select_view(HostView::Recent);
        let recent_list = panel.list(&book, &groups, &no_sessions);
        assert_eq!(
            row_ids(&recent_list),
            vec![office.id(), console.id(), wall.id(), web.id()],
            "HostView::Recent orders RDP, Serial, VNC and SSH newest first"
        );
        assert_eq!(recent_list.matched_len(), 4);
        assert_eq!(
            recent_list.ssh_ids_in_scope(SelectionScope::CurrentResults),
            [web.id()],
            "SSH-only batch scope stays restricted to SSH hosts"
        );
        assert_eq!(
            recent_list
                .ids_in_scope(SelectionScope::CurrentResults)
                .len(),
            4,
            "all-protocol multi-select scope covers SSH, RDP, VNC, and Serial (R11)"
        );

        panel.select_view(HostView::All);
        panel.set_sort(HostSort::LastConnected);
        let sorted = panel.list(&book, &groups, &no_sessions);
        assert_eq!(
            &row_ids(&sorted)[..4],
            &[office.id(), console.id(), wall.id(), web.id()],
            "HostSort::LastConnected orders reached protocols newest first ahead of unreached"
        );

        panel.set_sort(HostSort::Saved);
        panel.set_status_filter(HostStatusFilter::Recent);
        let filtered_recent = row_ids(&panel.list(&book, &groups, &no_sessions));
        assert_eq!(filtered_recent.len(), 4);
        assert!(filtered_recent.contains(&office.id()));
        assert!(filtered_recent.contains(&wall.id()));
        assert!(filtered_recent.contains(&console.id()));
        assert!(filtered_recent.contains(&web.id()));

        panel.set_status_filter(HostStatusFilter::NeverConnected);
        let never = row_ids(&panel.list(&book, &groups, &no_sessions));
        assert_eq!(never, vec![idle.id(), untouched_serial.id()]);
    }

    #[test]
    fn desktop_protocol_draft_defaults_remember_and_splits_pasted_address() {
        let mut rdp = ProtocolDraft::create(ProtocolKind::Rdp);
        assert!(rdp.remember(), "RDP defaults remember=true");
        rdp.set_text(ConnectionFormField::Address, "alice@10.0.0.9:3390");
        assert!(rdp.split_address());
        assert_eq!(rdp.text(ConnectionFormField::Address), "10.0.0.9");
        assert_eq!(rdp.text(ConnectionFormField::User), "alice");
        assert_eq!(rdp.text(ConnectionFormField::Port), "3390");

        let mut vnc = ProtocolDraft::create(ProtocolKind::Vnc);
        assert!(vnc.remember(), "VNC defaults remember=true");
        vnc.set_text(ConnectionFormField::Address, "10.0.0.7:5902");
        assert!(vnc.split_address());
        assert_eq!(vnc.text(ConnectionFormField::Address), "10.0.0.7");
        assert_eq!(vnc.text(ConnectionFormField::Port), "5902");

        // Unbracketed IPv6 literal is not misparsed as host:port.
        let mut ipv6 = ProtocolDraft::create(ProtocolKind::Rdp);
        ipv6.set_text(ConnectionFormField::Address, "fe80::1");
        assert!(!ipv6.split_address());
        assert_eq!(ipv6.text(ConnectionFormField::Address), "fe80::1");

        // Existing user and custom port are preserved.
        let mut custom = ProtocolDraft::create(ProtocolKind::Rdp);
        custom.set_text(ConnectionFormField::User, "bob");
        custom.set_text(ConnectionFormField::Port, "4400");
        custom.set_text(ConnectionFormField::Address, "alice@10.0.0.9:3390");
        assert!(custom.split_address());
        assert_eq!(custom.text(ConnectionFormField::Address), "10.0.0.9");
        assert_eq!(custom.text(ConnectionFormField::User), "bob");
        assert_eq!(custom.text(ConnectionFormField::Port), "4400");
    }

    #[test]
    fn subgroup_creation_prefills_parent_prefix_with_trailing_slash() {
        let mut panel = HostsPanel::new();
        let prod = GroupPath::parse("Prod").expect("valid path");
        panel.open_group_dialog(GroupAction::CreateUnder(prod.clone()));
        assert_eq!(panel.group_editor().map(GroupEditor::name), Some("Prod/"));

        panel.set_section(&HomeSection::Group(prod));
        panel.open_group_dialog(GroupAction::Create);
        assert_eq!(panel.group_editor().map(GroupEditor::name), Some("Prod/"));
    }

    #[test]
    fn blank_protocol_forms_refuse_address_or_device_before_optional_name() {
        for protocol in [ProtocolKind::Rdp, ProtocolKind::Vnc] {
            let draft = ProtocolDraft::create(protocol);
            let err = draft.build().expect_err("blank desktop address is refused");
            assert_eq!(
                err.field(),
                ConnectionFormField::Address,
                "{protocol:?} refuses required Address before optional Name"
            );
        }
        let serial = ProtocolDraft::create(ProtocolKind::Serial);
        let err = serial.build().expect_err("blank serial device is refused");
        assert_eq!(
            err.field(),
            ConnectionFormField::Device,
            "Serial refuses required Device before optional Name"
        );
    }

    // -----------------------------------------------------------------------
    // The proxy sub-form (R5)
    // -----------------------------------------------------------------------

    fn ssh_draft() -> HostDraft {
        let mut draft = HostDraft::create();
        draft.set_text(HostField::Address, "10.0.0.5");
        draft.set_text(HostField::User, "deploy");
        draft
    }

    #[test]
    fn a_host_saves_the_proxy_it_was_given_and_no_password() {
        let credential = CredentialId::new();
        let mut draft = ssh_draft();
        assert!(draft.proxy_mut().set_kind(Some(ProxyKind::HttpConnect)));
        assert_eq!(
            draft.text(HostField::ProxyPort),
            "8080",
            "the type's usual port"
        );
        draft.set_text(HostField::ProxyHost, " proxy.corp ");
        draft.set_text(HostField::ProxyUser, "alice");
        draft.proxy_mut().set_credential(Some(credential));
        assert!(draft.has_advanced(), "a host with a proxy opens its route");

        let saved = draft.build(None).expect("the host is saved");
        let proxy = saved.host().proxy().expect("the proxy is kept");
        assert_eq!(proxy.kind(), ProxyKind::HttpConnect);
        assert_eq!(proxy.endpoint(), "proxy.corp:8080");
        assert_eq!(proxy.user(), Some("alice"));
        assert_eq!(proxy.credential_id(), Some(credential));
        assert_eq!(saved.host().proxy_command(), None);

        // Opening it again shows the same proxy, and turning it off removes it.
        let mut again = HostDraft::edit(saved.host());
        assert_eq!(again.proxy().kind(), Some(ProxyKind::HttpConnect));
        assert_eq!(again.text(HostField::ProxyHost), "proxy.corp");
        assert!(again.proxy_mut().set_kind(None));
        let cleared = again.build(Some(saved.host())).expect("saved");
        assert!(cleared.host().proxy().is_none());
    }

    #[test]
    fn a_proxy_and_a_proxy_command_together_are_refused_on_the_command_field() {
        let mut draft = ssh_draft();
        draft.proxy_mut().set_kind(Some(ProxyKind::Socks5));
        draft.set_text(HostField::ProxyHost, "proxy.corp");
        draft.set_text(HostField::ProxyCommand, "nc %h %p");
        assert!(draft.proxy_command_conflicts());
        let (field, reason) = draft.first_problem(None).expect("refused");
        assert_eq!(field, Ok(HostField::ProxyCommand));
        assert_eq!(reason, proxy_conflict_text());
        assert_eq!(draft.build(None).err(), Some(proxy_conflict_text()));

        // Either one alone is saved, also over a record that had the other one.
        draft.set_text(HostField::ProxyCommand, "");
        let with_proxy = draft.build(None).expect("the proxy alone is saved");
        let mut back = HostDraft::edit(with_proxy.host());
        back.proxy_mut().set_kind(None);
        back.set_text(HostField::ProxyCommand, "nc %h %p");
        let with_command = back
            .build(Some(with_proxy.host()))
            .expect("the command replaces the proxy");
        assert_eq!(with_command.host().proxy_command(), Some("nc %h %p"));
        assert!(with_command.host().proxy().is_none());
    }

    #[test]
    fn an_unusable_proxy_names_the_field_to_change() {
        let mut draft = ssh_draft();
        draft.proxy_mut().set_kind(Some(ProxyKind::Socks5));
        assert_eq!(
            draft.first_problem(None).map(|(field, _)| field),
            Some(Ok(HostField::ProxyHost)),
            "a proxy needs an address"
        );
        draft.set_text(HostField::ProxyHost, "proxy.corp");
        draft.set_text(HostField::ProxyPort, "70000");
        assert_eq!(
            draft.first_problem(None).map(|(field, _)| field),
            Some(Ok(HostField::ProxyPort))
        );
        draft.set_text(HostField::ProxyPort, "1080");
        draft.proxy_mut().set_credential(Some(CredentialId::new()));
        let (field, reason) = draft.first_problem(None).expect("a password needs a user");
        assert_eq!(field, Ok(HostField::ProxyUser));
        assert_eq!(reason, crate::app::copy::proxy().user_needed);
        draft.set_text(HostField::ProxyUser, "alice");
        assert!(draft.first_problem(None).is_none());
    }

    #[test]
    fn switching_the_proxy_type_moves_only_a_port_that_was_the_usual_one() {
        let mut proxy = ProxyDraft::default();
        proxy.set_kind(Some(ProxyKind::Socks5));
        assert_eq!(proxy.text(ProxyField::Port), "1080");
        proxy.set_kind(Some(ProxyKind::HttpConnect));
        assert_eq!(proxy.text(ProxyField::Port), "8080");
        proxy.set_text(ProxyField::Port, "3128");
        proxy.set_kind(Some(ProxyKind::Socks5));
        assert_eq!(proxy.text(ProxyField::Port), "3128", "a typed port stays");
        proxy.set_kind(None);
        assert_eq!(proxy.build(), Ok(None), "no type is no proxy");
    }

    #[test]
    fn a_desktop_connection_saves_its_proxy_and_checks_it_after_its_own_fields() {
        for protocol in [ProtocolKind::Rdp, ProtocolKind::Vnc] {
            let mut draft = ProtocolDraft::create(protocol);
            assert!(draft.fields().contains(&ConnectionFormField::ProxyHost));
            draft.proxy_mut().set_kind(Some(ProxyKind::Socks5));
            assert_eq!(
                draft.build().expect_err("refused").field(),
                ConnectionFormField::Address,
                "{protocol:?}: the address comes first"
            );
            draft.set_text(ConnectionFormField::Address, "10.0.0.9");
            assert_eq!(
                draft.build().expect_err("refused").field(),
                ConnectionFormField::ProxyHost,
                "{protocol:?}: then the proxy"
            );
            draft.set_text(ConnectionFormField::ProxyHost, "socks.corp");
            let edit = draft.build().expect("saved");
            let proxy = edit.record().proxy().expect("kept");
            assert_eq!(proxy.endpoint(), "socks.corp:1080");
            let reopened = ProtocolDraft::edit(edit.record());
            assert_eq!(reopened.proxy().kind(), Some(ProxyKind::Socks5));
            assert_eq!(reopened.text(ConnectionFormField::ProxyHost), "socks.corp");
        }
        let serial = ProtocolDraft::create(ProtocolKind::Serial);
        assert!(!serial.fields().contains(&ConnectionFormField::ProxyHost));
    }

    #[test]
    fn switching_the_protocol_of_a_new_form_keeps_its_proxy() {
        let mut panel = HostsPanel::new();
        panel.open_create();
        if let Some(draft) = panel.draft_mut() {
            draft.proxy_mut().set_kind(Some(ProxyKind::Socks5));
            draft.set_text(HostField::ProxyHost, "socks.corp");
        }
        panel.switch_protocol(ProtocolKind::Rdp);
        let draft = panel.protocol_draft().expect("the RDP form");
        assert_eq!(draft.proxy().kind(), Some(ProxyKind::Socks5));
        assert_eq!(draft.text(ConnectionFormField::ProxyHost), "socks.corp");
    }
}
