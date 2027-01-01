//! Hierarchical host groups: a validated path and the group tree that survives a
//! restart (R18).
//!
//! A group is a place a host can belong to, not a property of the connection. Nothing
//! here dials, authenticates or reads a credential: a path is text with rules, and the
//! tree is a list of paths.
//!
//! # Compatibility with the single label
//!
//! Before hierarchies existed a host carried one optional label. That label is still
//! stored exactly as it was written, in its own field, and reads as a path of one
//! segment ([`HostConfig::group_path`]). A path this build assigns is stored in a
//! separate field, so an old file keeps its shape and an old label that happens to
//! contain the separator stays one segment instead of silently becoming two.
//!
//! # The canonical form
//!
//! A path is written as its segments joined by `/`. Because a segment may itself
//! contain `/` (an old label can, and it must stay readable), a separator inside a
//! segment is escaped as `\/` and a backslash as `\\`. Parsing is therefore exact:
//! every path this module writes reads back as the same segments.
//!
//! # Limits
//!
//! Depth and segment length are bounded. The bounds keep the tree drawable in a
//! narrow window and one record from making the file unbounded; a path over a limit is
//! refused with its reason rather than quietly shortened, because a shortened path is
//! not the path the user typed.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::auth::AuthMethodKind;
use crate::connection::HostConnection;
use crate::host::{AutoReconnectConfig, SshSecurityProfile};
use crate::ids::{CredentialId, HostId, KeyId};
use crate::proxy::ProxyConfig;
use crate::workspace::TabAccent;

/// The separator between two segments of a group path.
pub const GROUP_SEPARATOR: char = '/';

/// The deepest path this build accepts, counting the top segment as one.
///
/// The group tree is drawn inside the window's own column, so a deeper path would run
/// out of room for the names rather than adding anything the user can read.
pub const MAX_GROUP_DEPTH: usize = 8;

/// The longest single group name, in characters.
pub const MAX_GROUP_SEGMENT_CHARS: usize = 64;

/// The format this build writes for a group file without group defaults.
pub const GROUPS_FORMAT_VERSION: u32 = 1;

/// The format written when at least one group carries [`GroupDefaults`] (R5).
pub const GROUPS_V2_FORMAT_VERSION: u32 = 2;

/// The newest group file format this build reads and writes.
pub const GROUPS_MAX_FORMAT_VERSION: u32 = GROUPS_V2_FORMAT_VERSION;

/// Why a group path was refused.
///
/// Every variant names what to change, because "invalid group" does not tell a user
/// anything they can act on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GroupPathError {
    /// The whole path is empty or only spaces.
    #[error("a group name cannot be empty")]
    Empty,
    /// One segment between two separators is empty.
    #[error("the group path has an empty name at position {index}; remove the repeated separator")]
    EmptySegment {
        /// Zero-based position of the segment in the path.
        index: usize,
    },
    /// One segment is longer than [`MAX_GROUP_SEGMENT_CHARS`].
    #[error("the group name at position {index} has {chars} characters, more than {max}")]
    SegmentTooLong {
        /// Zero-based position of the segment in the path.
        index: usize,
        /// How long the segment is.
        chars: usize,
        /// The limit that applies.
        max: usize,
    },
    /// The path has more segments than [`MAX_GROUP_DEPTH`].
    #[error("the group path has {depth} levels, more than the {max} that can be shown")]
    TooDeep {
        /// How many levels the path has.
        depth: usize,
        /// The limit that applies.
        max: usize,
    },
    /// A segment contains a control character.
    #[error("the group name at position {index} contains a control character")]
    ControlCharacter {
        /// Zero-based position of the segment in the path.
        index: usize,
    },
    /// A segment is `.` or `..`, which would read as navigation rather than a name.
    #[error("the group name at position {index} is reserved; choose another name")]
    ReservedSegment {
        /// Zero-based position of the segment in the path.
        index: usize,
    },
    /// The text ends with a backslash that escapes nothing.
    #[error("the group path ends with a backslash at position {index}; remove it or escape it")]
    DanglingEscape {
        /// Character position of the trailing backslash.
        index: usize,
    },
}

/// A validated position in the group tree.
///
/// A path always has at least one segment, and no segment is empty, longer than
/// [`MAX_GROUP_SEGMENT_CHARS`] characters, or a control character. Equality and order
/// are by segments, so `Prod` sorts before `Prod/Web`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupPath {
    segments: Vec<String>,
}

impl GroupPath {
    /// Parses the canonical text of a path.
    ///
    /// # Errors
    ///
    /// Returns the first problem found: an empty path, an empty segment, a segment that
    /// is too long, a control character, a reserved name, or a trailing escape.
    pub fn parse(text: &str) -> Result<Self, GroupPathError> {
        if text.trim().is_empty() {
            return Err(GroupPathError::Empty);
        }
        let mut segments: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut chars = text.char_indices();
        while let Some((index, ch)) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some((_, escaped)) => current.push(escaped),
                    None => return Err(GroupPathError::DanglingEscape { index }),
                },
                GROUP_SEPARATOR => segments.push(std::mem::take(&mut current)),
                _ => current.push(ch),
            }
        }
        segments.push(current);
        Self::from_segments(segments)
    }

    /// Reads the single label an earlier build stored, as a path of one segment.
    ///
    /// The text is taken as it is, separators included: a label of `Prod/Web` was one
    /// group when it was saved and stays one group. Surrounding spaces are trimmed,
    /// exactly as the label was trimmed when it was stored.
    ///
    /// # Errors
    ///
    /// Returns [`GroupPathError::Empty`] for a blank label, or the limit that the label
    /// breaks. A label with a control character has no path form.
    pub fn from_label(label: &str) -> Result<Self, GroupPathError> {
        Self::from_segments(vec![label.to_owned()])
    }

    /// Builds a path from its segments, checking each one.
    ///
    /// # Errors
    ///
    /// Returns the first problem found, including a path with no segments.
    pub fn from_segments(
        segments: impl IntoIterator<Item = String>,
    ) -> Result<Self, GroupPathError> {
        let segments: Vec<String> = segments.into_iter().collect();
        if segments.is_empty() {
            return Err(GroupPathError::Empty);
        }
        if segments.len() > MAX_GROUP_DEPTH {
            return Err(GroupPathError::TooDeep {
                depth: segments.len(),
                max: MAX_GROUP_DEPTH,
            });
        }
        let mut checked: Vec<String> = Vec::with_capacity(segments.len());
        for (index, raw) in segments.iter().enumerate() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(GroupPathError::EmptySegment { index });
            }
            if trimmed.chars().any(char::is_control) {
                return Err(GroupPathError::ControlCharacter { index });
            }
            if trimmed == "." || trimmed == ".." {
                return Err(GroupPathError::ReservedSegment { index });
            }
            let chars = trimmed.chars().count();
            if chars > MAX_GROUP_SEGMENT_CHARS {
                return Err(GroupPathError::SegmentTooLong {
                    index,
                    chars,
                    max: MAX_GROUP_SEGMENT_CHARS,
                });
            }
            checked.push(trimmed.to_owned());
        }
        Ok(Self { segments: checked })
    }

    /// The segments, outermost first.
    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// The innermost segment, which is the name shown beside the hosts.
    #[must_use]
    pub fn leaf(&self) -> &str {
        self.segments.last().map_or("", String::as_str)
    }

    /// How many levels the path has; never zero.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.segments.len()
    }

    /// The enclosing group, or `None` for a top-level group.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        match self.segments.len() {
            0 | 1 => None,
            len => Some(Self {
                segments: self.segments[..len - 1].to_vec(),
            }),
        }
    }

    /// This group followed by every enclosing ancestor, deepest (nearest) first (R5).
    ///
    /// For `Prod/DB/Primary`, returns `[Prod/DB/Primary, Prod/DB, Prod]`.
    #[must_use]
    pub fn ancestors(&self) -> Vec<Self> {
        let mut chain = Vec::with_capacity(self.segments.len());
        let mut current = Some(self.clone());
        while let Some(path) = current {
            current = path.parent();
            chain.push(path);
        }
        chain
    }

    /// The same group with one more segment inside it.
    ///
    /// # Errors
    ///
    /// Returns the reason the added segment was refused, including a path that would
    /// become too deep.
    pub fn child(&self, segment: &str) -> Result<Self, GroupPathError> {
        let mut segments = self.segments.clone();
        segments.push(segment.to_owned());
        Self::from_segments(segments)
    }

    /// Whether this path is `other` or lies inside it.
    #[must_use]
    pub fn starts_with(&self, other: &Self) -> bool {
        self.segments.len() >= other.segments.len()
            && self.segments[..other.segments.len()] == other.segments[..]
    }

    /// This path moved from under `from` to under `to`.
    ///
    /// `None` when this path is not inside `from`, or when the moved path would be
    /// deeper than [`MAX_GROUP_DEPTH`].
    #[must_use]
    pub fn rebase(&self, from: &Self, to: &Self) -> Option<Self> {
        if !self.starts_with(from) {
            return None;
        }
        let rest = &self.segments[from.segments.len()..];
        if to.segments.len() + rest.len() > MAX_GROUP_DEPTH {
            return None;
        }
        let mut segments = to.segments.clone();
        segments.extend_from_slice(rest);
        Some(Self { segments })
    }

    /// The canonical text of this path, the form that is stored.
    #[must_use]
    pub fn to_canonical(&self) -> String {
        let mut text = String::new();
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                text.push(GROUP_SEPARATOR);
            }
            for ch in segment.chars() {
                if ch == '\\' || ch == GROUP_SEPARATOR {
                    text.push('\\');
                }
                text.push(ch);
            }
        }
        text
    }
}

impl fmt::Display for GroupPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_canonical())
    }
}

impl Serialize for GroupPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_canonical())
    }
}

impl<'de> Deserialize<'de> for GroupPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(D::Error::custom)
    }
}

/// Why the group tree was not changed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GroupBookError {
    /// The group is already in the tree.
    #[error("the group {path} already exists; choose another name")]
    AlreadyExists {
        /// The path that was already there.
        path: GroupPath,
    },
    /// The group is not in the tree.
    #[error("the group {path} is not saved; reload the group list")]
    Unknown {
        /// The path that was not found.
        path: GroupPath,
    },
    /// A group cannot be moved inside itself.
    #[error("the group {from} cannot be moved inside {into}, which is already within it")]
    NestedInsideItself {
        /// The group being renamed.
        from: GroupPath,
        /// The destination that lies inside it.
        into: GroupPath,
    },
    /// A path this build would refuse was offered.
    #[error("{0}")]
    InvalidPath(GroupPathError),
    /// A stored tree breaks the invariants of a tree.
    #[error("the saved groups are inconsistent: {reason}")]
    Inconsistent {
        /// What is wrong with the stored paths.
        reason: String,
    },
}

impl From<GroupPathError> for GroupBookError {
    fn from(error: GroupPathError) -> Self {
        Self::InvalidPath(error)
    }
}

/// Why a group's default configuration was rejected (R5).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GroupDefaultsError {
    /// The default user name contains whitespace.
    #[error("default user name cannot contain whitespace")]
    UserContainsWhitespace,
    /// The default user name contains a control character.
    #[error("default user name cannot contain control characters")]
    UserContainsControlCharacter,
    /// The default identity file path contains a control character.
    #[error("default identity file path cannot contain control characters")]
    IdentityFileContainsControlCharacter,
    /// Both a proxy server and a ProxyCommand were configured on the same group.
    #[error("a group cannot set both a proxy and a ProxyCommand; remove one of them")]
    ProxyConflict,
}

/// Optional inheritable connection defaults attached to a group node (R5).
///
/// Every field is optional and omitted when unset, so a group only states what it
/// overrides. Resolution walks from a host's explicit settings through its nearest
/// ancestor group up to the top-level group and finally global defaults.
///
/// Secrets never live here: vault keys and shared passwords are stored strictly as
/// stable identifiers ([`KeyId`] / [`CredentialId`]), and unknown fields are refused
/// on deserialization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "GroupDefaultsWire")]
pub struct GroupDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth: Option<AuthMethodKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed_key_id: Option<KeyId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential_id: Option<CredentialId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jumps: Option<Vec<HostId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy: Option<ProxyConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proxy_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<HostConnection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    security_profile: Option<SshSecurityProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_reconnect: Option<AutoReconnectConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent_color: Option<TabAccent>,
}

/// Wire format of [`GroupDefaults`], rejecting unknown or secret-shaped fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupDefaultsWire {
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    auth: Option<AuthMethodKind>,
    #[serde(default)]
    managed_key_id: Option<KeyId>,
    #[serde(default)]
    credential_id: Option<CredentialId>,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    jumps: Option<Vec<HostId>>,
    #[serde(default)]
    proxy: Option<ProxyConfig>,
    #[serde(default)]
    proxy_command: Option<String>,
    #[serde(default)]
    connection: Option<HostConnection>,
    #[serde(default)]
    security_profile: Option<SshSecurityProfile>,
    #[serde(default)]
    auto_reconnect: Option<AutoReconnectConfig>,
    #[serde(default)]
    accent_color: Option<TabAccent>,
}

fn normalize_default_user(user: Option<String>) -> Result<Option<String>, GroupDefaultsError> {
    let Some(raw) = user else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(GroupDefaultsError::UserContainsControlCharacter);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(GroupDefaultsError::UserContainsWhitespace);
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_default_identity(path: Option<String>) -> Result<Option<String>, GroupDefaultsError> {
    let Some(raw) = path else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(GroupDefaultsError::IdentityFileContainsControlCharacter);
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_default_proxy_command(command: Option<String>) -> Option<String> {
    command
        .map(|command| command.trim().to_owned())
        .filter(|command| !command.is_empty())
}

impl TryFrom<GroupDefaultsWire> for GroupDefaults {
    type Error = GroupDefaultsError;

    fn try_from(wire: GroupDefaultsWire) -> Result<Self, Self::Error> {
        let user = normalize_default_user(wire.user)?;
        let identity_file = normalize_default_identity(wire.identity_file)?;
        let proxy_command = normalize_default_proxy_command(wire.proxy_command);
        if wire.proxy.is_some() && proxy_command.is_some() {
            return Err(GroupDefaultsError::ProxyConflict);
        }
        Ok(Self {
            user,
            auth: wire.auth,
            managed_key_id: wire.managed_key_id,
            credential_id: wire.credential_id,
            identity_file,
            jumps: wire.jumps,
            proxy: wire.proxy,
            proxy_command,
            connection: wire.connection.filter(|connection| !connection.is_empty()),
            security_profile: wire.security_profile,
            auto_reconnect: wire.auto_reconnect.map(AutoReconnectConfig::normalized),
            accent_color: wire.accent_color,
        })
    }
}

impl GroupDefaults {
    /// An empty defaults record where every field inherits from above.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no default field is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.user.is_none()
            && self.auth.is_none()
            && self.managed_key_id.is_none()
            && self.credential_id.is_none()
            && self.identity_file.is_none()
            && self.jumps.is_none()
            && self.proxy.is_none()
            && self.proxy_command.is_none()
            && self.connection.is_none()
            && self.security_profile.is_none()
            && self.auto_reconnect.is_none()
            && self.accent_color.is_none()
    }

    /// Default login user for SSH hosts under this group.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Sets or clears the default login user.
    ///
    /// # Errors
    ///
    /// Returns [`GroupDefaultsError`] when the user contains whitespace or control
    /// characters.
    pub fn set_user(&mut self, user: Option<impl Into<String>>) -> Result<(), GroupDefaultsError> {
        self.user = normalize_default_user(user.map(Into::into))?;
        Ok(())
    }

    /// Default authentication method kind.
    #[must_use]
    pub fn auth(&self) -> Option<AuthMethodKind> {
        self.auth
    }

    /// Sets or clears the default authentication method kind.
    ///
    /// Clearing to `None` leaves vault references intact so a child group can
    /// override a key or credential while inheriting the sign-in method from an
    /// ancestor; choosing an explicit method drops references incompatible with it.
    pub fn set_auth(&mut self, auth: Option<AuthMethodKind>) {
        self.auth = auth;
        if let Some(kind) = auth {
            if !kind.supports_managed_key() {
                self.managed_key_id = None;
            }
            if !matches!(kind, AuthMethodKind::Password | AuthMethodKind::Auto) {
                self.credential_id = None;
            }
        }
    }

    /// Default Vault managed key identifier.
    #[must_use]
    pub fn managed_key_id(&self) -> Option<KeyId> {
        self.managed_key_id
    }

    /// Sets or clears the default Vault managed key identifier.
    pub fn set_managed_key_id(&mut self, id: Option<KeyId>) {
        self.managed_key_id = id;
    }

    /// Default Vault shared credential identifier.
    #[must_use]
    pub fn credential_id(&self) -> Option<CredentialId> {
        self.credential_id
    }

    /// Sets or clears the default Vault shared credential identifier.
    pub fn set_credential_id(&mut self, id: Option<CredentialId>) {
        self.credential_id = id;
    }

    /// Default private key file path (never key contents).
    #[must_use]
    pub fn identity_file(&self) -> Option<&str> {
        self.identity_file.as_deref()
    }

    /// Sets or clears the default private key file path.
    ///
    /// # Errors
    ///
    /// Returns [`GroupDefaultsError::IdentityFileContainsControlCharacter`] when the
    /// path contains a control character.
    pub fn set_identity_file(
        &mut self,
        path: Option<impl Into<String>>,
    ) -> Result<(), GroupDefaultsError> {
        self.identity_file = normalize_default_identity(path.map(Into::into))?;
        Ok(())
    }

    /// Default jump chain override (`None` inherits from parent; `Some(&[])`
    /// explicitly overrides to direct connection without jumps).
    #[must_use]
    pub fn jumps(&self) -> Option<&[HostId]> {
        self.jumps.as_deref()
    }

    /// Sets or clears the default jump chain override.
    pub fn set_jumps(&mut self, jumps: Option<Vec<HostId>>) {
        self.jumps = jumps;
    }

    /// Default proxy server for the first hop.
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Sets or clears the default proxy server.
    ///
    /// # Errors
    ///
    /// Returns [`GroupDefaultsError::ProxyConflict`] when a `proxy_command` is also set.
    pub fn set_proxy(&mut self, proxy: Option<ProxyConfig>) -> Result<(), GroupDefaultsError> {
        if proxy.is_some() && self.proxy_command.is_some() {
            return Err(GroupDefaultsError::ProxyConflict);
        }
        self.proxy = proxy;
        Ok(())
    }

    /// Default ProxyCommand template.
    #[must_use]
    pub fn proxy_command(&self) -> Option<&str> {
        self.proxy_command.as_deref()
    }

    /// Sets or clears the default ProxyCommand template.
    ///
    /// # Errors
    ///
    /// Returns [`GroupDefaultsError::ProxyConflict`] when a `proxy` is also set.
    pub fn set_proxy_command(
        &mut self,
        command: Option<impl Into<String>>,
    ) -> Result<(), GroupDefaultsError> {
        let command = normalize_default_proxy_command(command.map(Into::into));
        if command.is_some() && self.proxy.is_some() {
            return Err(GroupDefaultsError::ProxyConflict);
        }
        self.proxy_command = command;
        Ok(())
    }

    /// Default keepalive and connect-timeout overrides.
    #[must_use]
    pub fn connection(&self) -> Option<HostConnection> {
        self.connection
    }

    /// Sets or clears the default keepalive and connect-timeout overrides.
    pub fn set_connection(&mut self, connection: Option<HostConnection>) {
        self.connection = connection.filter(|connection| !connection.is_empty());
    }

    /// Default SSH transport security profile.
    #[must_use]
    pub fn security_profile(&self) -> Option<SshSecurityProfile> {
        self.security_profile
    }

    /// Sets or clears the default SSH transport security profile.
    pub fn set_security_profile(&mut self, profile: Option<SshSecurityProfile>) {
        self.security_profile = profile;
    }

    /// Default automatic reconnect policy.
    #[must_use]
    pub fn auto_reconnect(&self) -> Option<AutoReconnectConfig> {
        self.auto_reconnect
    }

    /// Sets or clears the default automatic reconnect policy.
    pub fn set_auto_reconnect(&mut self, config: Option<AutoReconnectConfig>) {
        self.auto_reconnect = config.map(AutoReconnectConfig::normalized);
    }

    /// Default tab/terminal accent color for sessions opened under this group.
    #[must_use]
    pub fn accent_color(&self) -> Option<TabAccent> {
        self.accent_color
    }

    /// Sets or clears the default accent color.
    pub fn set_accent_color(&mut self, color: Option<TabAccent>) {
        self.accent_color = color;
    }

    /// Every Vault shared credential referenced by these defaults (sign-in credential
    /// and proxy credential), without duplicates.
    #[must_use]
    pub fn vault_credentials(&self) -> Vec<CredentialId> {
        let mut ids = Vec::new();
        for id in self
            .credential_id
            .into_iter()
            .chain(self.proxy.as_ref().and_then(ProxyConfig::credential_id))
        {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }
}

/// The groups the user created, including the empty ones, plus optional per-group
/// inheritable defaults (R5, R18).
///
/// Hosts are not stored here: a host names its path, and this tree says which groups
/// exist even when no host is in them. That is what lets an empty group survive a
/// restart. Every stored path has its ancestors stored beside it, so the tree is
/// always drawable without inventing a parent.
///
/// Two books are equal when they hold the same paths and defaults: the format version
/// read from disk is derived dynamically from whether any defaults are present
/// ([`GroupBook::effective_version`]).
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "GroupBookWire")]
pub struct GroupBook {
    version: u32,
    groups: Vec<GroupPath>,
    defaults: BTreeMap<GroupPath, GroupDefaults>,
}

/// One persisted group-defaults entry inside a version 2 `groups.json` file.
///
/// Storing each entry as a fixed-field object (`{"path": ..., "defaults": ...}`)
/// instead of a map keyed by group path guarantees user group names such as
/// `Secret` or `Password` never appear as JSON object keys (and therefore never
/// trip credential-field scanners) and prevents path/field collisions during sync
/// merge.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupDefaultsRecord {
    path: GroupPath,
    defaults: GroupDefaults,
}

/// The stored shape of the group tree.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupBookWire {
    version: u32,
    #[serde(default)]
    groups: Vec<GroupPath>,
    #[serde(default)]
    defaults: Vec<GroupDefaultsRecord>,
}

impl TryFrom<GroupBookWire> for GroupBook {
    type Error = GroupBookError;

    fn try_from(wire: GroupBookWire) -> Result<Self, Self::Error> {
        let mut seen = std::collections::BTreeSet::new();
        let mut defaults = BTreeMap::new();
        for record in wire.defaults {
            if !seen.insert(record.path.clone()) {
                return Err(GroupBookError::Inconsistent {
                    reason: format!("the defaults for group {} are listed twice", record.path),
                });
            }
            if !record.defaults.is_empty() {
                defaults.insert(record.path, record.defaults);
            }
        }
        let book = Self {
            version: wire.version,
            groups: wire.groups,
            defaults,
        };
        book.validate()
            .map_err(|reason| GroupBookError::Inconsistent { reason })?;
        Ok(book)
    }
}

impl Serialize for GroupBook {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct GroupDefaultsRecordRef<'a> {
            path: &'a GroupPath,
            defaults: &'a GroupDefaults,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            version: u32,
            groups: &'a [GroupPath],
            #[serde(skip_serializing_if = "Vec::is_empty")]
            defaults: Vec<GroupDefaultsRecordRef<'a>>,
        }

        let defaults = self
            .defaults
            .iter()
            .map(|(path, defaults)| GroupDefaultsRecordRef { path, defaults })
            .collect();
        Document {
            version: self.effective_version(),
            groups: &self.groups,
            defaults,
        }
        .serialize(serializer)
    }
}

impl PartialEq for GroupBook {
    fn eq(&self, other: &Self) -> bool {
        self.groups == other.groups && self.defaults == other.defaults
    }
}

impl Eq for GroupBook {}

impl Default for GroupBook {
    fn default() -> Self {
        Self {
            version: GROUPS_FORMAT_VERSION,
            groups: Vec::new(),
            defaults: BTreeMap::new(),
        }
    }
}

impl GroupBook {
    /// An empty tree.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A tree seeded with paths, adding any missing ancestors.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::AlreadyExists`] for a repeated path, so a fixture or an
    /// import cannot quietly list one group twice.
    pub fn from_paths(paths: impl IntoIterator<Item = GroupPath>) -> Result<Self, GroupBookError> {
        let mut book = Self::new();
        for path in paths {
            book.insert(&path)?;
        }
        Ok(book)
    }

    /// The format version the tree was read from.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The format version this tree is written as (R5).
    ///
    /// Returns [`GROUPS_V2_FORMAT_VERSION`] (2) when at least one group defines
    /// defaults, and [`GROUPS_FORMAT_VERSION`] (1) otherwise so older files stay
    /// byte-for-byte compatible.
    #[must_use]
    pub fn effective_version(&self) -> u32 {
        if self.defaults.is_empty() {
            GROUPS_FORMAT_VERSION
        } else {
            GROUPS_V2_FORMAT_VERSION
        }
    }

    /// Every stored group default map, ordered by canonical group path.
    #[must_use]
    pub fn defaults(&self) -> &BTreeMap<GroupPath, GroupDefaults> {
        &self.defaults
    }

    /// The defaults configured directly on `path`, if any.
    #[must_use]
    pub fn defaults_for(&self, path: &GroupPath) -> Option<&GroupDefaults> {
        self.defaults.get(path)
    }

    /// Whether any group in this book configures defaults.
    #[must_use]
    pub fn has_defaults(&self) -> bool {
        !self.defaults.is_empty()
    }

    /// Sets or clears the defaults configured directly on `path`.
    ///
    /// Passing `None` or an empty [`GroupDefaults`] clears the entry so no empty
    /// defaults object is persisted. Returns whether the stored defaults changed.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::Unknown`] when `path` is not in the tree.
    pub fn set_defaults(
        &mut self,
        path: &GroupPath,
        defaults: Option<GroupDefaults>,
    ) -> Result<bool, GroupBookError> {
        if !self.contains(path) {
            return Err(GroupBookError::Unknown { path: path.clone() });
        }
        let normalized = defaults.filter(|defaults| !defaults.is_empty());
        match normalized {
            Some(next) => {
                if self.defaults.get(path) == Some(&next) {
                    return Ok(false);
                }
                self.defaults.insert(path.clone(), next);
                Ok(true)
            }
            None => Ok(self.defaults.remove(path).is_some()),
        }
    }

    /// The nearest inherited default login user for `path` (walking `path` up to its
    /// top-level ancestor), along with the group that defines it.
    #[must_use]
    pub fn effective_user_for(&self, path: &GroupPath) -> Option<(&str, GroupPath)> {
        for ancestor in path.ancestors() {
            if let Some(user) = self.defaults.get(&ancestor).and_then(GroupDefaults::user) {
                return Some((user, ancestor));
            }
        }
        None
    }

    /// Every group whose defaults reference the given Vault managed key.
    #[must_use]
    pub fn groups_using_key(&self, key_id: KeyId) -> Vec<GroupPath> {
        self.defaults
            .iter()
            .filter(|(_, defaults)| defaults.managed_key_id() == Some(key_id))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Every group whose defaults reference the given Vault shared credential
    /// (directly or via a group default proxy).
    #[must_use]
    pub fn groups_using_credential(&self, credential_id: CredentialId) -> Vec<GroupPath> {
        self.defaults
            .iter()
            .filter(|(_, defaults)| defaults.vault_credentials().contains(&credential_id))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Every stored path, in the order the groups were created.
    #[must_use]
    pub fn paths(&self) -> &[GroupPath] {
        &self.groups
    }

    /// How many groups are stored, empty groups included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether no group is stored at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Whether this exact group is stored.
    #[must_use]
    pub fn contains(&self, path: &GroupPath) -> bool {
        self.groups.iter().any(|saved| saved == path)
    }

    /// Adds a group, and any missing ancestors, at the end of its level.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::AlreadyExists`] when the group itself is already
    /// stored. Adding `Prod/Web` therefore creates `Prod` only when it is missing.
    pub fn insert(&mut self, path: &GroupPath) -> Result<(), GroupBookError> {
        if self.contains(path) {
            return Err(GroupBookError::AlreadyExists { path: path.clone() });
        }
        let mut missing: Vec<GroupPath> = Vec::new();
        let mut current = Some(path.clone());
        while let Some(candidate) = current {
            if self.contains(&candidate) {
                break;
            }
            current = candidate.parent();
            missing.push(candidate);
        }
        self.groups.extend(missing.into_iter().rev());
        Ok(())
    }

    /// The groups directly inside `parent`, or the top-level groups for `None`, in
    /// creation order.
    #[must_use]
    pub fn children(&self, parent: Option<&GroupPath>) -> Vec<&GroupPath> {
        let depth = parent.map_or(1, |parent| parent.depth() + 1);
        self.groups
            .iter()
            .filter(|path| path.depth() == depth)
            .filter(|path| parent.is_none_or(|parent| path.starts_with(parent)))
            .collect()
    }

    /// Replaces the order of the direct children of `parent` (R1).
    ///
    /// `ordered` must name exactly the stored direct children of `parent`, each once.
    /// The stored tree stays intact: only the slots those children already occupy are
    /// reassigned, so every parent stays before its descendants on disk and the
    /// persisted order matches what the view draws after a restart.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::Inconsistent`] when `ordered` does not name exactly
    /// the direct children of `parent`; the tree is left unchanged.
    pub fn reorder_children(
        &mut self,
        parent: Option<&GroupPath>,
        ordered: &[GroupPath],
    ) -> Result<(), GroupBookError> {
        let depth = parent.map_or(1, |parent| parent.depth() + 1);
        let slots: Vec<usize> = self
            .groups
            .iter()
            .enumerate()
            .filter(|(_, path)| path.depth() == depth)
            .filter(|(_, path)| parent.is_none_or(|parent| path.starts_with(parent)))
            .map(|(index, _)| index)
            .collect();
        let current: std::collections::BTreeSet<&GroupPath> =
            slots.iter().map(|index| &self.groups[*index]).collect();
        let wanted: std::collections::BTreeSet<&GroupPath> = ordered.iter().collect();
        if slots.len() != ordered.len() || wanted.len() != ordered.len() || current != wanted {
            return Err(GroupBookError::Inconsistent {
                reason: "the reordered groups are not exactly the children of their parent"
                    .to_owned(),
            });
        }
        for (slot, path) in slots.into_iter().zip(ordered.iter()) {
            self.groups[slot] = path.clone();
        }
        Ok(())
    }

    /// Every group inside `path`, not counting `path` itself.
    #[must_use]
    pub fn descendants(&self, path: &GroupPath) -> Vec<&GroupPath> {
        self.groups
            .iter()
            .filter(|saved| saved.starts_with(path) && *saved != path)
            .collect()
    }

    /// Renames a group and everything inside it.
    ///
    /// Returns the paths that changed, as `(old, new)` pairs in stored order, so the
    /// caller can move the hosts that named the old paths. A destination below a parent
    /// that was never created gets that parent, because a stored path without its
    /// ancestors is a tree this build would refuse to read back.
    ///
    /// The whole rewrite is staged first and checked against the same invariants a
    /// file has to pass when it is loaded, so a rename either happens completely or
    /// leaves the tree exactly as it was: a row that could not be moved does not leave
    /// a half-renamed tree behind.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::Unknown`] when the group is not stored,
    /// [`GroupBookError::AlreadyExists`] when the new name is taken and
    /// [`GroupBookError::NestedInsideItself`] when the destination lies inside the
    /// group being renamed; a rename never produces a group with two parents. A move
    /// that would make a path too deep or that would collide with a saved group is
    /// refused before anything is changed.
    pub fn rename(
        &mut self,
        from: &GroupPath,
        to: &GroupPath,
    ) -> Result<Vec<(GroupPath, GroupPath)>, GroupBookError> {
        if !self.contains(from) {
            return Err(GroupBookError::Unknown { path: from.clone() });
        }
        if self.contains(to) {
            return Err(GroupBookError::AlreadyExists { path: to.clone() });
        }
        if to.starts_with(from) {
            return Err(GroupBookError::NestedInsideItself {
                from: from.clone(),
                into: to.clone(),
            });
        }

        // Stage every rewritten row before one is assigned: the tree on disk must never
        // be a partly renamed one.
        let mut staged = self.groups.clone();
        let mut changes: Vec<(GroupPath, GroupPath)> = Vec::new();
        for (index, old) in self.groups.iter().enumerate() {
            if !old.starts_with(from) {
                continue;
            }
            let Some(new) = old.rebase(from, to) else {
                return Err(GroupBookError::InvalidPath(GroupPathError::TooDeep {
                    depth: to.depth() + old.depth() - from.depth(),
                    max: MAX_GROUP_DEPTH,
                }));
            };
            // The destination path may already be taken by a group that is not part of
            // the rename; two groups with one name have no single place in the tree.
            if self.groups.contains(&new) && !new.starts_with(from) {
                return Err(GroupBookError::AlreadyExists { path: new });
            }
            staged[index] = new.clone();
            changes.push((old.clone(), new));
        }

        // A destination such as `Lab/New` may name a parent that was never created;
        // storing the child without it produces a file that cannot be loaded again.
        let mut missing: Vec<GroupPath> = Vec::new();
        let mut parent = to.parent();
        while let Some(candidate) = parent {
            if staged.contains(&candidate) {
                break;
            }
            parent = candidate.parent();
            missing.push(candidate);
        }
        staged.extend(missing.into_iter().rev());

        let mut staged_defaults = self.defaults.clone();
        let mut moved_defaults: Vec<(GroupPath, GroupDefaults)> = Vec::new();
        for (old, new) in &changes {
            if let Some(entry) = staged_defaults.remove(old) {
                moved_defaults.push((new.clone(), entry));
            }
        }
        for (new, entry) in moved_defaults {
            staged_defaults.insert(new, entry);
        }

        let staged_book = Self {
            version: self.version,
            groups: staged,
            defaults: staged_defaults,
        };
        staged_book
            .validate()
            .map_err(|reason| GroupBookError::Inconsistent { reason })?;
        self.groups = staged_book.groups;
        self.defaults = staged_book.defaults;
        Ok(changes)
    }

    /// Removes a group and everything inside it.
    ///
    /// Returns the removed paths. Hosts are not touched: they live in the host book,
    /// and the caller decides where they go before calling this. Any group defaults
    /// attached to the removed paths are cleared together with the paths.
    ///
    /// # Errors
    ///
    /// Returns [`GroupBookError::Unknown`] when the group is not stored.
    pub fn remove(&mut self, path: &GroupPath) -> Result<Vec<GroupPath>, GroupBookError> {
        if !self.contains(path) {
            return Err(GroupBookError::Unknown { path: path.clone() });
        }
        let mut removed = Vec::new();
        self.groups.retain(|saved| {
            if saved.starts_with(path) {
                removed.push(saved.clone());
                false
            } else {
                true
            }
        });
        for gone in &removed {
            self.defaults.remove(gone);
        }
        Ok(removed)
    }

    /// Checks the invariants a stored tree must satisfy.
    ///
    /// # Errors
    ///
    /// Returns a sentence naming the repeated path, missing ancestor, or orphaned
    /// defaults entry.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen: Vec<&GroupPath> = Vec::with_capacity(self.groups.len());
        for path in &self.groups {
            if seen.contains(&path) {
                return Err(format!(
                    "the group {path} is listed twice, so the tree has no single place for it"
                ));
            }
            seen.push(path);
        }
        for path in &self.groups {
            let mut parent = path.parent();
            while let Some(candidate) = parent {
                if !self.contains(&candidate) {
                    return Err(format!(
                        "the group {path} is listed without its parent {candidate}"
                    ));
                }
                parent = candidate.parent();
            }
        }
        for (path, defaults) in &self.defaults {
            if !self.contains(path) {
                return Err(format!(
                    "the defaults for group {path} reference a group that is not in the tree"
                ));
            }
            if defaults.is_empty() {
                return Err(format!(
                    "the defaults for group {path} are empty and should be omitted"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> GroupPath {
        GroupPath::parse(text).expect("a valid test path")
    }

    #[test]
    fn a_rename_that_cannot_finish_leaves_the_tree_untouched() {
        let mut book =
            GroupBook::from_paths([path("Prod"), path("Prod/Web")]).expect("the tree is valid");
        let mut prod_defaults = GroupDefaults::new();
        prod_defaults.set_user(Some("ops")).expect("valid user");
        let key_id = KeyId::new();
        prod_defaults.set_auth(Some(AuthMethodKind::ManagedKey));
        prod_defaults.set_managed_key_id(Some(key_id));
        prod_defaults.set_accent_color(Some(TabAccent::Teal));
        book.set_defaults(&path("Prod"), Some(prod_defaults.clone()))
            .expect("defaults set");

        let before = book.clone();
        let deep = path(&["n"; MAX_GROUP_DEPTH].join("/"));
        assert_eq!(
            book.rename(&path("Prod"), &deep),
            Err(GroupBookError::InvalidPath(GroupPathError::TooDeep {
                depth: MAX_GROUP_DEPTH + 1,
                max: MAX_GROUP_DEPTH,
            })),
            "the child cannot follow its group that deep"
        );
        assert_eq!(
            book, before,
            "a rename that stops half way leaves nothing changed"
        );

        // Dynamic version & v1 compatibility: v1 without defaults, v2 with defaults, v1 after clear.
        let v1_json = serde_json::json!({"version": 1, "groups": ["Prod", "Prod/Web"]});
        let v1_book: GroupBook = serde_json::from_value(v1_json.clone()).expect("reads v1");
        assert_eq!(v1_book.effective_version(), GROUPS_FORMAT_VERSION);
        assert_eq!(serde_json::to_value(&v1_book).expect("encodes"), v1_json);

        assert_eq!(book.effective_version(), GROUPS_V2_FORMAT_VERSION);
        let v2_val = serde_json::to_value(&book).expect("encodes v2");
        assert_eq!(v2_val["version"], 2);
        let encoded_defaults = v2_val
            .get("defaults")
            .and_then(serde_json::Value::as_array)
            .expect("v2 defaults must serialize as a fixed-field record list");
        assert_eq!(encoded_defaults.len(), 1);
        assert_eq!(encoded_defaults[0]["path"], "Prod");
        assert_eq!(encoded_defaults[0]["defaults"]["user"], "ops");
        let round_trip: GroupBook = serde_json::from_value(v2_val).expect("reads v2");
        assert_eq!(round_trip, book);
        assert_eq!(round_trip.groups_using_key(key_id), vec![path("Prod")]);

        // Group names that collide with secret field names or nested field names round-trip
        // without placing user strings in JSON object keys.
        for sensitive_name in [
            "Secret",
            "Password",
            "Token",
            "Credentials",
            "Passphrase",
            "Private_Key",
            "Prod/proxy",
        ] {
            let gp = path(sensitive_name);
            let mut sensitive_book = GroupBook::from_paths([gp.clone()]).expect("tree");
            let mut d = GroupDefaults::new();
            d.set_user(Some("ops")).expect("user");
            sensitive_book
                .set_defaults(&gp, Some(d.clone()))
                .expect("set");
            let encoded = serde_json::to_value(&sensitive_book).expect("encode");
            let list = encoded["defaults"].as_array().expect("array");
            assert_eq!(list.len(), 1, "{sensitive_name}");
            assert_eq!(list[0]["path"], sensitive_name);
            assert!(
                list[0]
                    .as_object()
                    .expect("record obj")
                    .keys()
                    .all(|k| k == "path" || k == "defaults"),
                "only fixed keys path/defaults may appear for {sensitive_name}"
            );
            let decoded: GroupBook = serde_json::from_value(encoded).expect("decode");
            assert_eq!(decoded.defaults_for(&gp), Some(&d));
        }

        // Rename migrates defaults to the new path; remove cleans them up and drops back to v1.
        let mut child_defaults = GroupDefaults::new();
        let cred_id = CredentialId::new();
        let proxy = crate::proxy::ProxyConfig::new(crate::proxy::ProxyKind::Socks5, "p.corp", 1080)
            .expect("proxy")
            .with_sign_in("alice", Some(cred_id))
            .expect("sign-in");
        child_defaults.set_proxy(Some(proxy)).expect("proxy");
        assert_eq!(
            child_defaults.set_proxy_command(Some("nc %h %p")),
            Err(GroupDefaultsError::ProxyConflict)
        );
        book.set_defaults(&path("Prod/Web"), Some(child_defaults.clone()))
            .expect("child defaults");
        assert_eq!(
            book.groups_using_credential(cred_id),
            vec![path("Prod/Web")]
        );

        book.rename(&path("Prod"), &path("Live"))
            .expect("rename migrates defaults");
        assert!(book.defaults_for(&path("Prod")).is_none());
        assert_eq!(book.defaults_for(&path("Live")), Some(&prod_defaults));
        assert_eq!(book.defaults_for(&path("Live/Web")), Some(&child_defaults));

        book.remove(&path("Live")).expect("remove cleans defaults");
        assert!(book.defaults().is_empty());
        assert_eq!(book.effective_version(), GROUPS_FORMAT_VERSION);
        let empty_val = serde_json::to_value(&book).expect("encodes");
        assert_eq!(empty_val["version"], 1);
        assert!(empty_val.get("defaults").is_none());

        // Validation refuses invalid users and unknown/secret fields.
        assert_eq!(
            GroupDefaults::new().set_user(Some("bad user")),
            Err(GroupDefaultsError::UserContainsWhitespace)
        );
        assert!(
            serde_json::from_value::<GroupDefaults>(serde_json::json!({"password": "secret"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<GroupBook>(serde_json::json!({
                "version": 2,
                "groups": ["Prod"],
                "defaults": [{"path": "Ghost", "defaults": {"user": "ops"}}]
            }))
            .is_err(),
            "defaults for an unknown group path must be rejected"
        );
        assert!(
            serde_json::from_value::<GroupBook>(serde_json::json!({
                "version": 2,
                "groups": ["Prod"],
                "defaults": [
                    {"path": "Prod", "defaults": {"user": "ops"}},
                    {"path": "Prod", "defaults": {"user": "dba"}}
                ]
            }))
            .is_err(),
            "duplicate defaults records for the same group path must be rejected"
        );

        // Explicit sibling order persists across serialization and refuses a partial
        // or repeated order without changing the tree (R1).
        let mut ordered = GroupBook::from_paths([path("A"), path("B"), path("A/Child"), path("C")])
            .expect("tree");
        let names = |book: &GroupBook| -> Vec<String> {
            book.children(None)
                .into_iter()
                .map(GroupPath::to_canonical)
                .collect()
        };
        assert_eq!(names(&ordered), ["A", "B", "C"]);
        ordered
            .reorder_children(None, &[path("C"), path("A"), path("B")])
            .expect("reorder top-level groups");
        assert_eq!(names(&ordered), ["C", "A", "B"]);
        assert_eq!(
            ordered
                .children(Some(&path("A")))
                .into_iter()
                .map(GroupPath::to_canonical)
                .collect::<Vec<_>>(),
            ["A/Child"],
            "reordering siblings leaves each branch intact"
        );
        let round_trip: GroupBook =
            serde_json::from_value(serde_json::to_value(&ordered).expect("encode"))
                .expect("decode ordered tree");
        assert_eq!(round_trip, ordered);
        assert_eq!(names(&round_trip), ["C", "A", "B"]);
        let before = ordered.clone();
        assert!(matches!(
            ordered.reorder_children(None, &[path("C"), path("A")]),
            Err(GroupBookError::Inconsistent { .. })
        ));
        assert_eq!(ordered, before, "a refused reorder changes nothing");
        assert!(matches!(
            ordered.reorder_children(None, &[path("C"), path("C"), path("B")]),
            Err(GroupBookError::Inconsistent { .. })
        ));
        assert_eq!(ordered, before);
    }
}
