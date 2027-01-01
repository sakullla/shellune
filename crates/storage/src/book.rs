//! The saved records: hosts, their group labels, the recent-connection log and
//! the favourite marks.
//!
//! The SSH hosts are the host list this build has always written, and the
//! connections of the other protocols are kept beside it with an explicit protocol
//! tag, so an older file still reads and an SSH record keeps its exact shape.
//!
//! One book serves every view. Search returns references into the same host list
//! the group view and the recent view use, so an edited address is what every view
//! shows; there is no second copy that a view could keep stale.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize, Serializer};
use shellune_core::{
    AutomationProblem, ConnectionRecord, GroupBook, GroupPath, HostConfig, HostId, JumpFault,
    Trigger, check_triggers, connection_jump_fault_with_groups, jump_faults,
    jump_faults_with_groups,
};

use crate::error::BookError;

/// The format a book without any format 2 or format 3 content is written as.
///
/// The version is part of the document rather than of the file name so a future
/// build can read an older file and either migrate it or refuse it by name.
pub const FORMAT_VERSION: u32 = 1;

/// The format written when a book uses format 2 features (proxies, login scripts,
/// triggers, or Telnet connections) without any format 3 fields.
pub const FORMAT_V2_VERSION: u32 = 2;

/// The newest format this build reads and writes (R6, R7, R8).
///
/// A book is written as format 3 only when it holds host tags or RDP/VNC audio
/// settings, and as format 2 when it holds a proxy, login script, trigger, or
/// Telnet connection. An older build refuses the newer version by number instead
/// of silently dropping those fields, while books using none of them stay at
/// format 1 byte-for-byte.
pub const MAX_FORMAT_VERSION: u32 = 3;

/// One successful connection, recorded only after a connection really happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentConnection {
    host: HostId,
    last_connected_unix: u64,
    connections: u32,
}

impl RecentConnection {
    /// The host that was reached.
    #[must_use]
    pub fn host(self) -> HostId {
        self.host
    }

    /// Seconds since the Unix epoch of the most recent connection.
    #[must_use]
    pub fn last_connected_unix(self) -> u64 {
        self.last_connected_unix
    }

    /// How many times this host was reached.
    #[must_use]
    pub fn connections(self) -> u32 {
        self.connections
    }
}

/// A host together with how recently it was reached.
#[derive(Clone, Copy, Debug)]
pub struct RecentHost<'a> {
    /// The host record the connection used.
    pub host: &'a HostConfig,
    /// Seconds since the Unix epoch of the most recent successful connection.
    pub last_connected_unix: u64,
    /// How many successful connections were recorded.
    pub connections: u32,
}

/// The hosts that share a group label.
#[derive(Clone, Debug, Default)]
pub struct Group<'a> {
    label: Option<String>,
    hosts: Vec<&'a HostConfig>,
}

impl<'a> Group<'a> {
    /// The label, or `None` for hosts without one.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// The hosts in this group, in saved order.
    #[must_use]
    pub fn hosts(&self) -> &[&'a HostConfig] {
        &self.hosts
    }

    /// How many hosts the group holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    /// Whether the group is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

/// A validated change to the saved hosts.
///
/// Either a new record or a replacement for an existing one, so the store knows
/// whether an identifier may be created or has to already exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEdit {
    host: HostConfig,
    replaces: Option<HostId>,
}

impl HostEdit {
    /// An edit that creates a record.
    #[must_use]
    pub fn create(host: HostConfig) -> Self {
        Self {
            host,
            replaces: None,
        }
    }

    /// An edit that replaces an existing record.
    #[must_use]
    pub fn replace(host: HostConfig) -> Self {
        Self {
            replaces: Some(host.id()),
            host,
        }
    }

    /// The record to save.
    #[must_use]
    pub fn host(&self) -> &HostConfig {
        &self.host
    }

    /// The record this edit replaces, when it is not a creation.
    #[must_use]
    pub fn replaces(&self) -> Option<HostId> {
        self.replaces
    }

    /// The identifier that will exist after the edit.
    #[must_use]
    pub fn id(&self) -> HostId {
        self.host.id()
    }
}

/// A saved connection this build could not read, kept exactly as it was written.
///
/// A newer build may add a field or a protocol to a connection record. Refusing the
/// whole file for that would leave every other record unusable, so the record is set
/// aside instead: it is not listed, cannot be dialled, and is written back unchanged
/// so the build that understands it still finds it. A record that names a
/// credential is not set aside; such a file is refused as a whole, because keeping
/// the record would mean writing that value again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableConnection {
    id: Option<HostId>,
    name: Option<String>,
    protocol: Option<String>,
    reason: String,
    stored: serde_json::Value,
}

impl UnreadableConnection {
    fn new(stored: serde_json::Value, reason: String) -> Self {
        let text = |key: &str| {
            stored
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        Self {
            id: stored
                .get("id")
                .and_then(|id| serde_json::from_value(id.clone()).ok()),
            name: text("name"),
            protocol: text("protocol"),
            reason,
            stored,
        }
    }

    /// The identifier the record carries, when it has a readable one.
    #[must_use]
    pub fn id(&self) -> Option<HostId> {
        self.id
    }

    /// The name the record carries, when it has one.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The protocol tag as written, when there is one.
    #[must_use]
    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    /// Why this build could not read the record, as the reader reported it.
    ///
    /// Never a credential: a record that names one fails the whole file instead.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// The record exactly as it was written.
    pub(crate) fn stored(&self) -> &serde_json::Value {
        &self.stored
    }
}

/// Everything the user saved.
///
/// Two books are equal when they hold the same records: the version a book was read
/// from is not part of that, because the version it is written as follows from the
/// records ([`HostBook::effective_version`]).
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "HostBookWire")]
pub struct HostBook {
    version: u32,
    hosts: Vec<HostConfig>,
    /// The saved connections whose protocol is not SSH (R2, R18).
    ///
    /// Kept beside the host list rather than replacing it: the SSH record is the one
    /// older builds wrote and the one every existing consumer takes, so a file from
    /// an older build stays readable and an SSH connection keeps its exact fields.
    /// Each record here carries its protocol explicitly, which is what lets one
    /// record of an unknown protocol be reported instead of loaded.
    ///
    /// Absent from a file that has no such connection, so a book of SSH hosts is
    /// written byte for byte as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    connections: Vec<ConnectionRecord>,
    recents: Vec<RecentConnection>,
    /// The records the user marked as favourites, in the order they were marked.
    ///
    /// Identifiers rather than copies, so a favourite is the record every other view
    /// shows; an SSH host and a connection of another protocol are marked the same
    /// way. Absent from a file without favourites, so such a book is written byte for
    /// byte as before and an older file reads as having none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    favorites: Vec<HostId>,
    /// Connection records this build could not read, written back after the
    /// readable ones (see [`UnreadableConnection`]).
    #[serde(skip)]
    unreadable: Vec<UnreadableConnection>,
    /// The triggers watched in every terminal session (R3), before each record's own.
    ///
    /// Absent from a book without global triggers; a book that has any is a format 2
    /// document.
    #[serde(default)]
    triggers: Vec<Trigger>,
}

/// The stored shape of a host book.
///
/// Connection records are read one at a time, so one record this build cannot
/// understand is set aside rather than failing the file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostBookWire {
    version: u32,
    hosts: Vec<HostConfig>,
    #[serde(default)]
    connections: Vec<serde_json::Value>,
    recents: Vec<RecentConnection>,
    #[serde(default)]
    favorites: Vec<HostId>,
    /// Absent in format 1 files.
    #[serde(default)]
    triggers: Vec<Trigger>,
}

impl TryFrom<HostBookWire> for HostBook {
    type Error = String;

    fn try_from(wire: HostBookWire) -> Result<Self, Self::Error> {
        let mut connections = Vec::with_capacity(wire.connections.len());
        let mut unreadable = Vec::new();
        for stored in wire.connections {
            if let Some(key) = crate::portable::find_secret_key(&stored) {
                let id = stored
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("without an id");
                return Err(format!(
                    "the connection {id} contains the field \"{key}\", which cannot be stored. Its value was not kept"
                ));
            }
            match serde_json::from_value::<ConnectionRecord>(stored.clone()) {
                Ok(record) => connections.push(record),
                Err(error) => unreadable.push(UnreadableConnection::new(stored, error.to_string())),
            }
        }
        Ok(Self {
            version: wire.version,
            hosts: wire.hosts,
            connections,
            recents: wire.recents,
            favorites: wire.favorites,
            unreadable,
            triggers: wire.triggers,
        })
    }
}

impl Serialize for HostBook {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        /// One entry of the connection list: a record, or one kept as written.
        #[derive(Serialize)]
        #[serde(untagged)]
        enum Stored<'a> {
            Record(&'a ConnectionRecord),
            Kept(&'a serde_json::Value),
        }

        /// The document in the order this build has always written it.
        #[derive(Serialize)]
        struct Document<'a> {
            version: u32,
            hosts: &'a [HostConfig],
            #[serde(skip_serializing_if = "Vec::is_empty")]
            connections: Vec<Stored<'a>>,
            recents: &'a [RecentConnection],
            #[serde(skip_serializing_if = "<[HostId]>::is_empty")]
            favorites: &'a [HostId],
            #[serde(skip_serializing_if = "<[Trigger]>::is_empty")]
            triggers: &'a [Trigger],
        }

        Document {
            // Decided by the content, not by the version read: a book that no longer
            // uses a format 2 field is written as format 1 again (R7).
            version: self.effective_version(),
            hosts: &self.hosts,
            connections: self
                .connections
                .iter()
                .map(Stored::Record)
                .chain(
                    self.unreadable
                        .iter()
                        .map(|kept| Stored::Kept(kept.stored())),
                )
                .collect(),
            recents: &self.recents,
            favorites: &self.favorites,
            triggers: &self.triggers,
        }
        .serialize(serializer)
    }
}

impl PartialEq for HostBook {
    fn eq(&self, other: &Self) -> bool {
        self.hosts == other.hosts
            && self.connections == other.connections
            && self.recents == other.recents
            && self.favorites == other.favorites
            && self.unreadable == other.unreadable
            && self.triggers == other.triggers
    }
}

impl Eq for HostBook {}

impl Default for HostBook {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            hosts: Vec::new(),
            connections: Vec::new(),
            recents: Vec::new(),
            favorites: Vec::new(),
            unreadable: Vec::new(),
            triggers: Vec::new(),
        }
    }
}

impl HostBook {
    /// An empty book, ready to receive records.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A book seeded with existing records, as a restored section would pass them.
    ///
    /// # Errors
    ///
    /// Returns `BookError::DuplicateHost` when two records share an identifier.
    pub fn from_hosts(hosts: Vec<HostConfig>) -> Result<Self, BookError> {
        let book = Self {
            hosts,
            ..Self::default()
        };
        book.validate()
            .map_err(|reason| BookError::Inconsistent { reason })?;
        Ok(book)
    }

    /// The format version the records were read from.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The format version this book is written as (R6, R7, R8).
    ///
    /// [`MAX_FORMAT_VERSION`] (3) when any host carries tags or any RDP/VNC
    /// connection enables remote audio; [`FORMAT_V2_VERSION`] (2) when any
    /// record or the global list uses a proxy, login script, trigger, or Telnet
    /// connection; [`FORMAT_VERSION`] (1) otherwise, so older files stay
    /// byte-identical.
    #[must_use]
    pub fn effective_version(&self) -> u32 {
        if self.needs_format_v3() {
            MAX_FORMAT_VERSION
        } else if self.needs_format_v2() {
            FORMAT_V2_VERSION
        } else {
            FORMAT_VERSION
        }
    }

    /// Whether the book holds anything only a format 2 file can keep.
    #[must_use]
    pub fn needs_format_v2(&self) -> bool {
        !self.triggers.is_empty()
            || self.hosts.iter().any(HostConfig::needs_format_v2)
            || self
                .connections
                .iter()
                .any(ConnectionRecord::needs_format_v2)
    }

    /// Whether the book holds anything only a format 3 file can keep (R6, R8).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        self.hosts.iter().any(HostConfig::needs_format_v3)
            || self
                .connections
                .iter()
                .any(ConnectionRecord::needs_format_v3)
    }

    /// Every tag used across all saved connections (all protocols), sorted
    /// case-insensitively without repeats (R3, R6).
    #[must_use]
    pub fn tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = Vec::new();
        for tag in self
            .hosts
            .iter()
            .flat_map(|host| host.tags().iter())
            .chain(self.connections.iter().flat_map(|conn| conn.tags().iter()))
        {
            if !tags
                .iter()
                .any(|seen| seen.to_lowercase() == tag.to_lowercase())
            {
                tags.push(tag.clone());
            }
        }
        tags.sort_by_key(|tag| tag.to_lowercase());
        tags
    }

    /// The triggers watched in every terminal session (R3).
    #[must_use]
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// Replaces the global triggers.
    ///
    /// # Errors
    ///
    /// Returns [`AutomationProblem`] for too many triggers or a repeated id; the book
    /// is left as it was.
    pub fn set_triggers(&mut self, triggers: Vec<Trigger>) -> Result<(), AutomationProblem> {
        check_triggers(&triggers)?;
        self.triggers = triggers;
        Ok(())
    }

    /// All hosts, in the order they were saved.
    #[must_use]
    pub fn hosts(&self) -> &[HostConfig] {
        &self.hosts
    }

    /// One host by identifier.
    #[must_use]
    pub fn host(&self, id: HostId) -> Option<&HostConfig> {
        self.hosts.iter().find(|host| host.id() == id)
    }

    /// The recorded connections, newest first.
    #[must_use]
    pub fn recents(&self) -> &[RecentConnection] {
        &self.recents
    }

    /// The recency record of one host.
    #[must_use]
    pub fn recent_of(&self, id: HostId) -> Option<RecentConnection> {
        self.recents
            .iter()
            .find(|recent| recent.host() == id)
            .copied()
    }

    /// The hosts that were reached, newest first.
    ///
    /// A record whose host was deleted is not listed: the recent view must not
    /// offer a connection to an address that no longer has a record.
    #[must_use]
    pub fn recent_hosts(&self) -> Vec<RecentHost<'_>> {
        let mut recent: Vec<RecentHost<'_>> = self
            .recents
            .iter()
            .filter_map(|recent| {
                self.host(recent.host()).map(|host| RecentHost {
                    host,
                    last_connected_unix: recent.last_connected_unix(),
                    connections: recent.connections(),
                })
            })
            .collect();
        recent.sort_by(|left, right| {
            right
                .last_connected_unix
                .cmp(&left.last_connected_unix)
                .then_with(|| left.host.name().cmp(right.host.name()))
        });
        recent
    }

    /// The saved connections of any protocol that were reached, newest first.
    ///
    /// A deleted record is not listed: the recent view and quick shortcuts must never
    /// offer a connection that no longer has a saved record.
    #[must_use]
    pub fn recent_records(&self) -> Vec<(ConnectionRecord, u64, u32)> {
        let mut recent: Vec<(ConnectionRecord, u64, u32)> = self
            .recents
            .iter()
            .filter_map(|recent| {
                self.connection(recent.host())
                    .map(|record| (record, recent.last_connected_unix(), recent.connections()))
            })
            .collect();
        recent.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.name().cmp(right.0.name()))
        });
        recent
    }

    /// Applies one validated edit.
    ///
    /// # Errors
    ///
    /// Returns `BookError::DuplicateHost` when a creation reuses a saved
    /// identifier and `BookError::UnknownHost` when a replacement names a host
    /// that is not saved.
    pub fn apply(&mut self, edit: &HostEdit) -> Result<(), BookError> {
        match edit.replaces() {
            Some(id) => self.update(edit.host().clone(), id),
            None => self.insert(edit.host().clone()),
        }
    }

    /// Adds a host.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::DuplicateHost`] when the identifier is already saved, or
    /// [`BookError::Inconsistent`] when an ungrouped SSH host has no explicit login user.
    pub fn insert(&mut self, host: HostConfig) -> Result<(), BookError> {
        if self.host(host.id()).is_some() {
            return Err(BookError::DuplicateHost { id: host.id() });
        }
        check_host_login_user(&host)?;
        self.hosts.push(host);
        Ok(())
    }

    /// Replaces a saved host, keeping its position and its connection history.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] when no host with that identifier exists, or
    /// [`BookError::Inconsistent`] when an ungrouped SSH host has no explicit login user.
    pub fn update(&mut self, host: HostConfig, id: HostId) -> Result<(), BookError> {
        check_host_login_user(&host)?;
        let Some(slot) = self.hosts.iter_mut().find(|saved| saved.id() == id) else {
            return Err(BookError::UnknownHost { id });
        };
        *slot = host;
        Ok(())
    }

    /// Reorders the SSH hosts to the order `ids` names (R1).
    ///
    /// `ids` must list every saved SSH host exactly once. Non-SSH connections keep
    /// their own order and are untouched; recents and favourites are positions in
    /// time, not in this list, and are not reordered.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::Inconsistent`] when `ids` is not a permutation of the
    /// saved SSH host identifiers; the book is left unchanged.
    pub fn reorder_hosts(&mut self, ids: &[HostId]) -> Result<(), BookError> {
        if ids.len() != self.hosts.len() {
            return Err(BookError::Inconsistent {
                reason: "the reordered host list does not name every saved host once".to_owned(),
            });
        }
        let mut by_id: std::collections::HashMap<HostId, HostConfig> = self
            .hosts
            .iter()
            .cloned()
            .map(|host| (host.id(), host))
            .collect();
        let mut reordered = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(host) = by_id.remove(id) else {
                return Err(BookError::Inconsistent {
                    reason: "the reordered host list names a host twice or an unknown host"
                        .to_owned(),
                });
            };
            reordered.push(host);
        }
        self.hosts = reordered;
        Ok(())
    }

    /// Removes a host and the recency record that belongs to it.
    ///
    /// # Errors
    ///
    /// Returns `BookError::UnknownHost` when no host with that identifier exists.
    pub fn remove(&mut self, id: HostId) -> Result<HostConfig, BookError> {
        let Some(index) = self.hosts.iter().position(|host| host.id() == id) else {
            return Err(BookError::UnknownHost { id });
        };
        self.recents.retain(|recent| recent.host() != id);
        self.favorites.retain(|favorite| *favorite != id);
        Ok(self.hosts.remove(index))
    }

    /// The identifiers of the favourite records, in the order they were marked.
    #[must_use]
    pub fn favorites(&self) -> &[HostId] {
        &self.favorites
    }

    /// Whether a record is marked as a favourite.
    #[must_use]
    pub fn is_favorite(&self, id: HostId) -> bool {
        self.favorites.contains(&id)
    }

    /// Marks a saved record of any protocol as a favourite, or clears the mark.
    ///
    /// Returns whether the book changed, so marking a favourite twice (or clearing a
    /// mark that is not there) reports nothing to save. A newly marked record goes to
    /// the end of the list.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] when no record with that identifier is
    /// saved, which leaves the book as it was.
    pub fn set_favorite(&mut self, id: HostId, favorite: bool) -> Result<bool, BookError> {
        if !self.contains_connection(id) {
            return Err(BookError::UnknownHost { id });
        }
        let marked = self.is_favorite(id);
        if favorite == marked {
            return Ok(false);
        }
        if favorite {
            self.favorites.push(id);
        } else {
            self.favorites.retain(|saved| *saved != id);
        }
        Ok(true)
    }

    /// Flips the favourite mark of a saved record and returns the new state.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] when no record with that identifier is
    /// saved.
    pub fn toggle_favorite(&mut self, id: HostId) -> Result<bool, BookError> {
        let favorite = !self.is_favorite(id);
        self.set_favorite(id, favorite)?;
        Ok(favorite)
    }

    /// The favourite records of any protocol, in the order they were marked.
    ///
    /// An SSH host answers as [`ConnectionRecord::Ssh`], the same way
    /// [`Self::connection`] presents it.
    #[must_use]
    pub fn favorite_hosts(&self) -> Vec<ConnectionRecord> {
        self.favorites
            .iter()
            .filter_map(|id| self.connection(*id))
            .collect()
    }

    /// Every saved connection whose protocol is not SSH, in saved order.
    #[must_use]
    pub fn connections(&self) -> &[ConnectionRecord] {
        &self.connections
    }

    /// The connection records this build could not read, in saved order.
    ///
    /// None of them is in [`Self::records`]; each is written back unchanged when
    /// the book is saved, so a newer build that wrote it still finds it.
    #[must_use]
    pub fn unreadable_connections(&self) -> &[UnreadableConnection] {
        &self.unreadable
    }

    /// The identifiers of the records set aside.
    pub(crate) fn unreadable_ids(&self) -> impl Iterator<Item = HostId> + '_ {
        self.unreadable.iter().filter_map(UnreadableConnection::id)
    }

    /// One saved connection of any protocol.
    ///
    /// An SSH host answers as [`ConnectionRecord::Ssh`], so a caller that lists
    /// connections does not need a second lookup for the common case.
    #[must_use]
    pub fn connection(&self, id: HostId) -> Option<ConnectionRecord> {
        if let Some(host) = self.host(id) {
            return Some(ConnectionRecord::Ssh(host.clone()));
        }
        self.connections
            .iter()
            .find(|connection| connection.id() == id)
            .cloned()
    }

    /// How many connections are saved, whatever their protocol.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.hosts.len() + self.connections.len()
    }

    /// Every saved connection: the SSH hosts first, then the other protocols.
    ///
    /// The two lists are kept apart because the SSH record is the shape older builds
    /// wrote; this is the one place that presents them as what the user sees.
    #[must_use]
    pub fn records(&self) -> Vec<ConnectionRecord> {
        let mut records: Vec<ConnectionRecord> = self
            .hosts
            .iter()
            .cloned()
            .map(ConnectionRecord::Ssh)
            .collect();
        records.extend(self.connections.iter().cloned());
        records
    }

    /// Whether either list already holds this identifier.
    #[must_use]
    pub fn contains_connection(&self, id: HostId) -> bool {
        self.host(id).is_some()
            || self
                .connections
                .iter()
                .any(|connection| connection.id() == id)
    }

    /// Adds a connection of any protocol.
    ///
    /// An SSH connection is stored as a host record, so neither list can hold the
    /// same connection twice and every existing consumer of `hosts` keeps working.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::DuplicateHost`] when the identifier is already saved.
    pub fn insert_connection(&mut self, connection: ConnectionRecord) -> Result<(), BookError> {
        if self.contains_connection(connection.id())
            || self.unreadable_ids().any(|id| id == connection.id())
        {
            return Err(BookError::DuplicateHost {
                id: connection.id(),
            });
        }
        match connection {
            ConnectionRecord::Ssh(host) => {
                check_host_login_user(&host)?;
                self.hosts.push(host);
            }
            other => self.connections.push(other),
        }
        Ok(())
    }

    /// Replaces a saved connection, keeping its position when its protocol stays.
    ///
    /// A change from SSH to another protocol (or back) moves the record to the other
    /// list, which is a different place in the document; the connection keeps its
    /// identifier either way. Leaving SSH also drops the recency record, because a
    /// history of SSH sign-ins is not a history of desktop sessions.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] when no connection with that identifier is
    /// saved.
    pub fn update_connection(
        &mut self,
        connection: ConnectionRecord,
        id: HostId,
    ) -> Result<(), BookError> {
        let host_slot = self.hosts.iter().position(|host| host.id() == id);
        let connection_slot = self.connections.iter().position(|saved| saved.id() == id);
        if host_slot.is_none() && connection_slot.is_none() {
            return Err(BookError::UnknownHost { id });
        }
        // The identifier is the connection's identity in the credential store and in
        // the workspace, so a record that arrives under a different one would silently
        // become a second connection. Refusing says which edit was wrong.
        if connection.id() != id {
            return Err(BookError::Inconsistent {
                reason: format!(
                    "the connection {} cannot replace {}, because they are different connections",
                    connection.id(),
                    id
                ),
            });
        }
        match connection {
            ConnectionRecord::Ssh(host) => {
                check_host_login_user(&host)?;
                if let Some(slot) = host_slot {
                    self.hosts[slot] = host;
                } else {
                    self.hosts.push(host);
                }
                if let Some(slot) = connection_slot {
                    self.connections.remove(slot);
                    self.recents.retain(|recent| recent.host() != id);
                }
            }
            other => {
                if let Some(slot) = connection_slot {
                    if self.connections[slot].protocol() != other.protocol() {
                        self.recents.retain(|recent| recent.host() != id);
                    }
                    self.connections[slot] = other;
                } else {
                    self.connections.push(other);
                }
                if let Some(slot) = host_slot {
                    self.hosts.remove(slot);
                    self.recents.retain(|recent| recent.host() != id);
                }
            }
        }
        Ok(())
    }

    /// Removes a saved connection of any protocol.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] when no connection with that identifier is
    /// saved.
    pub fn remove_connection(&mut self, id: HostId) -> Result<ConnectionRecord, BookError> {
        if let Some(slot) = self.hosts.iter().position(|host| host.id() == id) {
            self.recents.retain(|recent| recent.host() != id);
            self.favorites.retain(|favorite| *favorite != id);
            return Ok(ConnectionRecord::Ssh(self.hosts.remove(slot)));
        }
        if let Some(slot) = self
            .connections
            .iter()
            .position(|connection| connection.id() == id)
        {
            self.recents.retain(|recent| recent.host() != id);
            self.favorites.retain(|favorite| *favorite != id);
            return Ok(self.connections.remove(slot));
        }
        Err(BookError::UnknownHost { id })
    }

    /// Removes a reviewed selection across protocols in saved order.
    /// Each list is compacted once, even when the entire book is selected.
    ///
    /// # Errors
    ///
    /// A stale identifier returns [`BookError::UnknownHost`] before anything changes.
    pub fn remove_connections(
        &mut self,
        ids: &[HostId],
    ) -> Result<Vec<ConnectionRecord>, BookError> {
        let selected: HashSet<_> = ids.iter().copied().collect();
        let mut missing = selected.clone();
        for id in self
            .hosts
            .iter()
            .map(HostConfig::id)
            .chain(self.connections.iter().map(ConnectionRecord::id))
        {
            missing.remove(&id);
        }
        if let Some(id) = ids.iter().find(|id| missing.contains(id)) {
            return Err(BookError::UnknownHost { id: *id });
        }
        self.recents
            .retain(|entry| !selected.contains(&entry.host()));
        self.favorites.retain(|id| !selected.contains(id));
        let mut removed = Vec::with_capacity(selected.len());
        removed.extend(
            self.hosts
                .extract_if(.., |host| selected.contains(&host.id()))
                .map(ConnectionRecord::Ssh),
        );
        removed.extend(
            self.connections
                .extract_if(.., |record| selected.contains(&record.id())),
        );
        Ok(removed)
    }

    /// Connections of any protocol matching a search phrase (R2).
    ///
    /// The phrase is matched the way the host list already matches it, and an SSH
    /// connection is also found by the word "ssh"; a desktop or serial connection is
    /// found by its protocol name and by what it would reach. An empty phrase keeps
    /// every connection, so clearing the field restores the list.
    #[must_use]
    pub fn search_connections(&self, phrase: &str) -> Vec<ConnectionRecord> {
        let phrase = phrase.trim().to_lowercase();
        self.records()
            .into_iter()
            .filter(|connection| match connection {
                ConnectionRecord::Ssh(host) => {
                    host_matches(host, &phrase) || connection.matches(&phrase)
                }
                other => other.matches(&phrase),
            })
            .collect()
    }

    /// Records that a saved connection of any protocol was really reached.
    ///
    /// # Errors
    ///
    /// Returns `BookError::UnknownHost` when the identifier names no saved record,
    /// which stops a connection to a deleted record from being recorded.
    pub fn record_connection(&mut self, id: HostId, at_unix: u64) -> Result<(), BookError> {
        if !self.contains_connection(id) {
            return Err(BookError::UnknownHost { id });
        }
        match self.recents.iter_mut().find(|recent| recent.host() == id) {
            Some(recent) => {
                recent.last_connected_unix = at_unix;
                recent.connections = recent.connections.saturating_add(1);
            }
            None => self.recents.push(RecentConnection {
                host: id,
                last_connected_unix: at_unix,
                connections: 1,
            }),
        }
        Ok(())
    }

    /// Hosts matching a search phrase, in saved order.
    ///
    /// The phrase is matched case-insensitively against the name, the address, the
    /// user and the group label; an empty phrase matches everything, so clearing
    /// the search field restores the whole list.
    #[must_use]
    pub fn search(&self, phrase: &str) -> Vec<&HostConfig> {
        let phrase = phrase.trim().to_lowercase();
        self.hosts
            .iter()
            .filter(|host| phrase.is_empty() || host_matches(host, &phrase))
            .collect()
    }

    /// Groups the given hosts by label, with named groups alphabetically first and
    /// the hosts without a label last.
    ///
    /// Taking the hosts as an argument keeps the grouping and the search over the
    /// same records: a grouped view of a filtered list is still a grouped view of
    /// the saved hosts.
    #[must_use]
    pub fn group<'a>(hosts: impl IntoIterator<Item = &'a HostConfig>) -> Vec<Group<'a>> {
        let mut named: BTreeMap<String, Group<'a>> = BTreeMap::new();
        let mut ungrouped = Group::default();
        for host in hosts {
            match host.group_text().filter(|label| !label.trim().is_empty()) {
                Some(label) => {
                    named
                        .entry(label.to_lowercase())
                        .or_insert_with(|| Group {
                            label: Some(label.clone()),
                            hosts: Vec::new(),
                        })
                        .hosts
                        .push(host);
                }
                None => ungrouped.hosts.push(host),
            }
        }
        let mut groups: Vec<Group<'a>> = named.into_values().collect();
        if !ungrouped.is_empty() {
            groups.push(ungrouped);
        }
        groups
    }

    /// The group labels in display order, for a group chooser.
    #[must_use]
    pub fn group_labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = self
            .hosts
            .iter()
            .filter_map(HostConfig::group_text)
            .map(|label| label.trim().to_owned())
            .filter(|label| !label.is_empty())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        labels
    }

    /// The hosts exactly in one group.
    #[must_use]
    pub fn hosts_in_group(&self, path: &GroupPath) -> Vec<HostId> {
        self.hosts
            .iter()
            .filter(|host| host.group_path().as_ref() == Some(path))
            .map(HostConfig::id)
            .collect()
    }

    /// The hosts in one group and in every group inside it.
    ///
    /// Deleting or renaming a group moves exactly these hosts: the ones above it are
    /// another place, and the ones beside it are no business of the change. A
    /// connection of another protocol is in a group the same way, so
    /// [`Self::connections_under_group`] answers the same question for those records.
    #[must_use]
    pub fn hosts_under_group(&self, path: &GroupPath) -> Vec<HostId> {
        self.hosts
            .iter()
            .filter(|host| {
                host.group_path()
                    .is_some_and(|current| current.starts_with(path))
            })
            .map(HostConfig::id)
            .collect()
    }

    /// The connections of another protocol in one group and in every group inside it.
    ///
    /// Listed apart from [`Self::hosts_under_group`] because the two are stored in
    /// different lists, but they are moved by the same group change: a group that is
    /// renamed or deleted has to carry both, or a connection keeps a path no tree holds.
    #[must_use]
    pub fn connections_under_group(&self, path: &GroupPath) -> Vec<HostId> {
        self.connections
            .iter()
            .filter(|connection| {
                connection
                    .group_path()
                    .is_some_and(|current| current.starts_with(path))
            })
            .map(ConnectionRecord::id)
            .collect()
    }

    /// Moves the given hosts into one group, or out of every group.
    ///
    /// Returns how many hosts actually changed group, so moving a selection that is
    /// already where it is being moved to reports nothing. All or nothing: an
    /// identifier that names no saved host leaves the book exactly as it was, because a
    /// half-applied move would make the counts the user confirmed disagree with the tree.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::UnknownHost`] for the first identifier that is not saved,
    /// and [`BookError::Inconsistent`] when moving an SSH host out of every group
    /// (`destination == None`) while it has no explicit login user (which would produce
    /// an ungrouped blank-user record that cannot be loaded back from disk).
    pub fn reassign_group(
        &mut self,
        ids: &[HostId],
        destination: Option<&GroupPath>,
    ) -> Result<usize, BookError> {
        for id in ids {
            if !self.contains_connection(*id) {
                return Err(BookError::UnknownHost { id: *id });
            }
        }
        // A selection can be as large as the list, so membership is a set lookup: one
        // pass over five thousand hosts must not compare every host with every id.
        let selected: HashSet<HostId> = ids.iter().copied().collect();
        if destination.is_none() {
            for host in &self.hosts {
                if selected.contains(&host.id()) && !host.has_explicit_user() {
                    return Err(BookError::Inconsistent {
                        reason: format!(
                            "cannot move host {} out of its group because it has no explicit login user",
                            host.name()
                        ),
                    });
                }
            }
        }
        let mut changed = 0;
        for host in &mut self.hosts {
            if !selected.contains(&host.id()) || already_in(host, destination) {
                continue;
            }
            host.set_group_path(destination.cloned());
            changed += 1;
        }
        // A desktop or serial connection is moved by the same operation, so a group
        // deletion cannot leave one behind in a group that no longer exists.
        for index in 0..self.connections.len() {
            let connection = self.connections[index].clone();
            // A connection already where it is being moved to is not a change, the same
            // way [`already_in`] answers for a host.
            if !selected.contains(&connection.id())
                || connection.group_path().as_ref() == destination
            {
                continue;
            }
            self.connections[index] = connection.with_group_path(destination.cloned());
            changed += 1;
        }
        Ok(changed)
    }

    /// The hosts whose saved label has no group path this build can draw.
    ///
    /// A label with a control character, or one longer than a group name, is not a
    /// group the tree can hold, so those hosts cannot be counted in a group and cannot
    /// be moved with one. They are listed instead of disappearing from a count: the
    /// caller shows them, and the label itself stays exactly as it was saved.
    #[must_use]
    pub fn legacy_group_labels(&self) -> Vec<LegacyGroupLabel> {
        self.hosts
            .iter()
            .filter_map(|host| {
                host.group_label_without_path()
                    .map(|label| LegacyGroupLabel {
                        host: host.id(),
                        host_name: host.name().to_owned(),
                        label: label.to_owned(),
                    })
            })
            .collect()
    }

    /// Rewrites the path of every host inside a renamed group.
    ///
    /// Returns how many hosts changed. The hosts keep their identifiers, addresses,
    /// jump chains and credential references: only the group moves.
    ///
    /// # Errors
    ///
    /// Returns [`BookError::Inconsistent`] when a moved path would be deeper than the
    /// limit, which leaves the book as it was.
    pub fn rename_group_paths(
        &mut self,
        from: &GroupPath,
        to: &GroupPath,
    ) -> Result<usize, BookError> {
        let mut pending: Vec<(usize, GroupPath)> = Vec::new();
        for (index, host) in self.hosts.iter().enumerate() {
            let Some(current) = host.group_path() else {
                continue;
            };
            if !current.starts_with(from) {
                continue;
            }
            let moved = current
                .rebase(from, to)
                .ok_or_else(|| BookError::Inconsistent {
                    reason: format!(
                        "renaming {from} to {to} would put the host {} below the deepest group that can be shown",
                        host.name()
                    ),
                })?;
            pending.push((index, moved));
        }
        // A connection of another protocol is in a group the same way a host is, so a
        // rename has to move it too: leaving it behind would show the old name in the
        // list and hide it from a filter on the new one.
        let mut pending_connections: Vec<(usize, GroupPath)> = Vec::new();
        for (index, connection) in self.connections.iter().enumerate() {
            let Some(current) = connection.group_path() else {
                continue;
            };
            if !current.starts_with(from) {
                continue;
            }
            let moved = current
                .rebase(from, to)
                .ok_or_else(|| BookError::Inconsistent {
                    reason: format!(
                        "renaming {from} to {to} would put the connection {} below the deepest group that can be shown",
                        connection.name()
                    ),
                })?;
            pending_connections.push((index, moved));
        }
        let changed = pending.len() + pending_connections.len();
        for (index, moved) in pending {
            self.hosts[index].set_group_path(Some(moved));
        }
        for (index, moved) in pending_connections {
            let connection = self.connections[index].clone();
            self.connections[index] = connection.with_group_path(Some(moved));
        }
        Ok(changed)
    }

    /// Jump-chain problems in this book.
    ///
    /// A cycle or a hop that names a deleted host is local to that chain. The
    /// book stays loaded, and reporting the fault does not open a connection.
    #[must_use]
    pub fn jump_faults(&self) -> Vec<JumpFault> {
        jump_faults(&self.hosts)
    }

    /// Jump-chain problems in this book, including jump chains inherited from `groups`
    /// (R5).
    #[must_use]
    pub fn jump_faults_with_groups(&self, groups: &GroupBook) -> Vec<JumpFault> {
        jump_faults_with_groups(&self.hosts, groups)
    }

    /// The first jump problem that would block connecting `target`.
    ///
    /// `None` means the chain resolves. Nothing is dialed.
    #[must_use]
    pub fn connection_jump_fault(&self, target: HostId) -> Option<JumpFault> {
        shellune_core::connection_jump_fault(&self.hosts, target)
    }

    /// The first jump problem that would block connecting `target`, resolving inherited
    /// group jump defaults from `groups` (R5).
    #[must_use]
    pub fn connection_jump_fault_with_groups(
        &self,
        groups: &GroupBook,
        target: HostId,
    ) -> Option<JumpFault> {
        connection_jump_fault_with_groups(&self.hosts, groups, target)
    }

    /// Materializes inherited login users onto any selected SSH host that currently
    /// leaves its own user blank when moving it out of every group (`destination == None`)
    /// or into a target group whose hierarchy defines no default login user, so moving
    /// hosts never silently drops their effective user or creates unloadable ungrouped
    /// blank-user hosts (R5).
    pub(crate) fn materialize_inherited_users(
        &mut self,
        ids: &[HostId],
        groups: &GroupBook,
        destination: Option<&GroupPath>,
    ) {
        if let Some(dest) = destination
            && groups.effective_user_for(dest).is_some()
        {
            return;
        }
        let selected: HashSet<HostId> = ids.iter().copied().collect();
        for host in &mut self.hosts {
            if !selected.contains(&host.id())
                || host.has_explicit_user()
                || already_in(host, destination)
            {
                continue;
            }
            if let Some(path) = host.group_path()
                && let Some((inherited_user, _)) = groups.effective_user_for(&path)
            {
                let _ = host.set_user(inherited_user);
            }
        }
    }

    /// Checks the invariants a stored document must satisfy.
    fn validate(&self) -> Result<(), String> {
        check_triggers(&self.triggers)
            .map_err(|problem| format!("the global triggers are not usable: {problem}"))?;
        let mut ids = HashSet::new();
        for host in &self.hosts {
            if !ids.insert(host.id()) {
                return Err(format!(
                    "two hosts share the id {}, so the file is not a valid host book",
                    host.id()
                ));
            }
            if !host.has_explicit_user() && host.group_path().is_none() && host.group().is_none() {
                return Err(format!(
                    "the ungrouped host {} has no login user, so the file is not a valid host book",
                    host.name()
                ));
            }
        }
        for connection in &self.connections {
            // An SSH connection is a host: a file that lists one here asks this build
            // to read the same record two ways, which it does not write and will not
            // guess at.
            if connection.protocol().is_ssh() {
                return Err(format!(
                    "the connection {} is stored as a non-SSH record, so the file is not one this build wrote",
                    connection.id()
                ));
            }
            if !ids.insert(connection.id()) {
                return Err(format!(
                    "two records share the id {}, so the file is not a valid host book",
                    connection.id()
                ));
            }
        }
        // A record set aside is still a record: its identifier is taken, and its
        // recent connection and favourite mark stay with it.
        for id in self.unreadable_ids() {
            if !ids.insert(id) {
                return Err(format!(
                    "two records share the id {id}, so the file is not a valid host book"
                ));
            }
        }
        let mut seen = HashSet::new();
        for recent in &self.recents {
            if !ids.contains(&recent.host()) {
                return Err(format!(
                    "a recent connection refers to the unknown host {}",
                    recent.host()
                ));
            }
            if !seen.insert(recent.host()) {
                return Err(format!(
                    "the host {} has two recent-connection records",
                    recent.host()
                ));
            }
        }
        let mut marked = HashSet::new();
        for favorite in &self.favorites {
            if !ids.contains(favorite) {
                return Err(format!(
                    "a favourite refers to the unknown record {favorite}"
                ));
            }
            if !marked.insert(*favorite) {
                return Err(format!(
                    "the record {favorite} is marked as a favourite twice"
                ));
            }
        }
        Ok(())
    }

    /// Rejects a document that breaks the invariants, used after deserialization.
    pub(crate) fn ensure_valid(&self) -> Result<(), String> {
        self.validate()
    }
}

/// Rejects an ungrouped SSH host that has no explicit login user (which would fail
/// deserialization on reload because `HostConfigWire` only permits blank users on
/// grouped hosts).
fn check_host_login_user(host: &HostConfig) -> Result<(), BookError> {
    if !host.has_explicit_user() && host.group_path().is_none() && host.group().is_none() {
        return Err(BookError::Inconsistent {
            reason: format!(
                "the ungrouped host {} must specify a login user",
                host.name()
            ),
        });
    }
    Ok(())
}

/// Whether a host is already exactly in one group.
///
/// `None` is "no group at all", which is different from a host that still carries a
/// label: clearing that label is a change, so it is counted.
fn already_in(host: &HostConfig, destination: Option<&GroupPath>) -> bool {
    match destination {
        Some(path) => host.group_path().as_ref() == Some(path),
        None => host.group_path().is_none() && host.group().is_none(),
    }
}

/// A saved group label that has no group path this build can draw.
///
/// The label is kept as it was written, so a view can still show it beside the host;
/// what it cannot do is place the host in the group tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyGroupLabel {
    host: HostId,
    host_name: String,
    label: String,
}

impl LegacyGroupLabel {
    /// The host that carries the label.
    #[must_use]
    pub fn host(&self) -> HostId {
        self.host
    }

    /// The name of that host, so a preview can name it without another lookup.
    #[must_use]
    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    /// The label as it was saved.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// Whether one host answers a search phrase (R1).
///
/// Public because the recent view filters the same records: one matcher means a
/// phrase that finds a host in the list finds it in the recent view too. Every
/// whitespace-separated keyword must match (AND), and a keyword made only of ASCII
/// letters also matches the pinyin full spelling or initials of the Chinese name.
#[must_use]
pub fn host_matches(host: &HostConfig, phrase: &str) -> bool {
    host_matches_with(host, phrase, false)
}

/// Whether one host answers a search phrase in exact literal mode.
///
/// In exact mode every keyword must equal a whole field or a whole word token in a
/// searchable field; partial substrings and pinyin initials do not match.
#[must_use]
pub fn host_matches_exact(host: &HostConfig, phrase: &str) -> bool {
    host_matches_with(host, phrase, true)
}

/// Whether one host answers a search phrase, choosing literal word matching or the
/// default fuzzy/pinyin matching (R1).
#[must_use]
pub fn host_matches_with(host: &HostConfig, phrase: &str, exact: bool) -> bool {
    let phrase = phrase.trim();
    if phrase.is_empty() {
        return true;
    }
    let haystacks = host_search_haystacks(host);
    phrase
        .split_whitespace()
        .all(|word| host_matches_word(host, &haystacks, &word.to_lowercase(), exact))
}

/// The lower-cased searchable fields of one host, in a stable order.
fn host_search_haystacks(host: &HostConfig) -> Vec<String> {
    let mut haystacks = vec![
        host.name().to_lowercase(),
        host.address().to_lowercase(),
        host.user().to_lowercase(),
        host.group_text().unwrap_or_default().to_lowercase(),
    ];
    haystacks.extend(host.tags().iter().map(|tag| tag.to_lowercase()));
    if let Some(notes) = host.notes() {
        haystacks.push(notes.to_lowercase());
    }
    haystacks
}

/// Whether one keyword matches the host under the chosen mode.
fn host_matches_word(host: &HostConfig, haystacks: &[String], word: &str, exact: bool) -> bool {
    if exact {
        return haystacks.iter().any(|value| {
            value == word
                || value
                    .split(|ch: char| !ch.is_alphanumeric())
                    .any(|token| !token.is_empty() && token == word)
        });
    }
    if haystacks.iter().any(|value| value.contains(word)) {
        return true;
    }
    // Pinyin matching applies to the name and the group path, where Chinese
    // host names and place names live.
    pinyin_matches(host.name(), word)
        || host
            .group_text()
            .is_some_and(|group| pinyin_matches(&group, word))
}

/// The built-in offline pinyin table: `"<pinyin> <characters>"` per line (R1).
///
/// Covering common host-name, operations and place characters keeps search offline
/// and dependency-free; a character outside the table simply gets no pinyin match
/// while its literal name, address, user, group and tags still match.
const PINYIN_TABLE: &str = "\
a 阿啊腌锕
ai 哀唉埃挨矮艾爱碍
an 安按案岸暗氨胺鞍俺
ang 昂盎肮
ao 凹奥傲澳熬螯
ba 八巴吧拔把爸罢霸芭疤坝
bai 白百摆败拜柏
ban 班般搬板版半办伴扮瓣拌
bang 帮邦榜绑棒傍磅
bao 包宝保报抱暴爆堡饱鲍
bei 北备背倍被贝杯悲碑辈
ben 本奔笨
beng 崩绷泵蹦
bi 比必笔闭避币毕壁臂弊彼鼻逼碧
bian 边变便编辩遍鞭贬
biao 表标彪
bie 别憋
bin 宾滨彬斌
bing 并病兵冰饼柄丙
bo 波播博伯薄泊拨剥玻驳勃
bu 不部步布补捕卜簿
ca 擦
cai 才财采菜彩猜裁材踩
can 参残餐惨灿惭
cang 仓藏沧舱苍
cao 草操槽曹
ce 策测侧册厕试
ceng 层曾蹭
cha 查茶差插叉察刹
chai 拆柴
chan 产缠禅颤铲
chang 长常场厂唱昌畅肠偿尝
chao 超朝抄潮吵炒巢
che 车彻撤扯
chen 陈晨沉尘趁衬称
cheng 成城程承诚乘撑橙
chi 吃持池迟尺赤翅齿斥
chong 冲重充虫崇
chou 抽愁丑臭筹酬
chu 出处初除楚触储础橱
chuan 传川船穿串
chuang 窗床创闯
chui 吹垂锤
chun 春纯唇醇
chuo 戳
ci 次此词辞慈磁刺
cong 从丛聪葱
cu 粗促醋簇
cuan 窜攒
cui 催脆翠崔
cun 存村寸
cuo 错措挫
da 大打达答搭
dai 带代待袋贷戴呆
dan 但单弹蛋淡担胆丹诞
dang 当挡党档荡
dao 到道导岛刀倒盗稻
de 的得德
deng 等灯登邓凳
di 地第低底敌弟递帝滴笛迪抵堤
dian 点电店典垫殿碘
diao 掉调吊钓雕
die 跌爹叠碟蝶
ding 定订顶丁钉盯
diu 丢
dong 动东冬懂洞冻董栋
dou 都斗豆抖逗
du 度独读毒渡堵赌杜肚督
duan 端短断段锻
dui 对队堆兑换
dun 顿盾蹲吨敦钝
duo 夺朵躲舵惰
e 额饿恶俄鹅
er 二而儿耳尔饵
fa 发法罚伐乏阀
fan 反饭范犯繁翻烦返凡帆泛
fang 方放防房访仿纺芳妨
fei 非飞费肥废肺菲匪沸
fen 分份粉奋愤芬坟粪
feng 风封峰丰锋疯凤奉缝
fo 佛
fou 否
fu 付服副府复负富父福附妇扶幅符腐肤赴浮抚辅斧敷负
ga 嘎
gai 改该盖概钙
gan 干感敢赶甘杆肝
gang 刚钢港岗纲杠缸
gao 高告搞稿糕膏
ge 各格个歌哥割隔革阁葛搁
gei 给
gen 根跟
geng 更耕梗
gong 工公共供功攻宫弓贡巩
gou 够购构沟狗钩勾垢
gu 古故顾固谷股鼓骨姑孤估雇
gua 挂瓜刮寡
guai 怪乖拐
guan 关管观官馆惯灌罐冠
guang 光广逛
gui 归贵规鬼柜桂轨跪
gun 滚棍
guo 国过果锅郭裹
ha 哈
hai 还海害孩骇
han 汉含寒喊汗旱憾韩函焊
hang 行航杭
hao 好号毫豪耗浩
he 和何合河核喝盒荷贺赫鹤
hei 黑嘿
hen 很恨痕狠
heng 横恒衡哼
hong 红洪宏虹轰哄鸿
hou 后候厚侯猴喉
hu 护户互呼胡湖虎壶忽糊弧
hua 话化花画华划滑哗
huai 坏怀淮槐
huan 换环欢缓患唤焕幻还
huang 黄皇荒慌晃煌
hui 会回灰挥辉汇惠毁悔绘贿
hun 混婚魂昏浑
huo 火或活货获伙霍祸惑
ji 机及级极集几记计际基技既济急激积鸡季继纪寄挤籍辑疾肌姬
jia 家加价假架甲佳嘉夹嫁驾
jian 见间建件简健检减剑渐坚监兼肩尖剪荐鉴键舰
jiang 将讲江降奖酱疆浆
jiao 教交叫角较脚焦胶郊浇骄娇嚼搅绞矫
jie 解结接节界介借姐街阶截洁捷届戒竭杰
jin 进近金今紧仅尽禁津锦筋斤谨晋浸
jing 经精京境静景警井净镜竟竞径晶颈
jiong 窘
jiu 九就久旧酒救究纠揪舅
ju 局据居举具句巨剧拒聚矩菊橘俱惧锯
juan 卷捐倦娟
jue 决绝觉掘爵
jun 军均君菌俊峻
ka 卡咖
kai 开凯慨
kan 看刊砍堪
kang 康抗慷
kao 考靠烤拷
ke 可克科客课刻颗壳渴咳
ken 肯恳啃
keng 坑
kong 空控孔恐
kou 口扣寇
ku 苦库哭酷裤枯
kua 跨夸垮
kuai 快块筷
kuan 宽款
kuang 况狂矿框筐
kui 亏愧溃馈
kun 困昆捆
kuo 扩阔括
la 拉啦辣腊蜡垃
lai 来赖莱
lan 蓝兰栏拦篮览懒烂滥
lang 浪朗狼廊郎
lao 老劳牢捞
le 了乐勒
lei 类累泪雷垒
leng 冷愣
li 里理力利立离历例礼丽励粒李梨厉隶璃
lia 俩
lian 连联练脸链恋炼廉帘
liang 两量亮良凉粮梁辆谅
liao 料疗聊辽廖
lie 列烈裂猎劣
lin 林临邻淋琳磷
ling 另令零领灵岭铃龄
liu 六流留刘柳硫
long 龙隆笼拢聋
lou 楼漏陋
lu 路陆录露炉鲁鹿禄卢
lv 绿率律旅虑滤铝屡履
luan 乱卵
lue 略掠
lun 论轮伦
luo 落罗络洛逻锣骡
ma 吗妈马码麻玛骂嘛
mai 买卖麦脉迈埋
man 满慢曼漫蛮瞒
mang 忙盲芒茫莽
mao 毛冒帽猫贸茂矛
me 么
mei 没美每妹媒煤梅眉霉枚
men 门们闷
meng 梦蒙猛盟萌锰
mi 米密秘迷蜜弥谜觅
mian 面免棉眠绵勉
miao 秒苗描妙庙
mie 灭蔑
min 民敏闽皿
ming 名明命鸣铭
miu 谬
mo 模磨末莫默墨魔膜摸抹陌
mou 某谋
mu 目母木幕牧募墓慕姆穆
na 那拿哪纳娜钠
nai 乃奶耐奈
nan 男南难楠
nang 囊
nao 脑闹恼
ne 呢
nei 内
nen 嫩
neng 能
ni 你尼泥逆拟匿倪
nian 年念粘
niang 娘酿
niao 鸟尿
nie 捏镍
nin 您
ning 宁凝
niu 牛扭纽
nong 农浓弄
nu 努怒奴
nv 女
nuan 暖
nue 虐
nuo 诺挪懦糯
o 哦
ou 欧偶呕
pa 怕爬帕趴
pai 排派牌拍徘
pan 盘判盼攀叛
pang 旁胖庞
pao 跑炮抛泡
pei 配陪赔培佩
pen 喷盆
peng 朋碰鹏棚膨
pi 批皮匹疲脾屁辟僻披
pian 片偏篇骗
piao 票漂飘
pin 品频拼贫聘
ping 平评凭瓶屏苹
po 破迫坡泼婆
pu 普扑铺浦朴曝谱
qi 起其期气器七齐奇企启汽弃骑棋旗岂乞漆妻
qia 恰掐
qian 前千钱签浅潜牵迁谦歉欠嵌铅
qiang 强墙抢腔枪呛
qiao 桥巧敲瞧乔侨悄锹
qie 切且窃怯
qin 亲侵勤琴秦寝禽芹
qing 情请清青轻庆晴氢顷
qiong 穷琼
qiu 求球秋丘邱
qu 去取区曲趋驱渠屈娶趣
quan 全权圈劝券泉拳犬
que 确却缺雀
qun 群裙
ran 然燃染
rang 让嚷壤
rao 绕扰
re 热惹
ren 人认任仁忍刃韧
reng 仍扔
ri 日
rong 容荣融溶绒
rou 肉柔揉
ru 如入乳儒辱
ruan 软
rui 锐瑞
run 润闰
ruo 若弱
sa 撒洒萨
sai 赛塞腮
san 三散伞
sang 桑丧嗓
sao 扫嫂骚
se 色涩
sen 森
seng 僧
sha 沙杀啥厦
shai 晒筛
shan 山善闪删扇衫陕擅
shang 上商伤尚赏裳
shao 少烧稍绍哨勺
she 设社射舍蛇舌涉摄
shei 谁
shen 深身神什审甚伸申沈渗肾
sheng 生声省胜升盛圣剩绳
shi 是时事实市师试始使世十视识室石史示士失施势适释氏
shou 手收受首售守授瘦兽
shu 书数属术树输熟束述舒署鼠蔬殊疏
shua 刷耍
shuai 帅甩衰
shuan 拴栓
shuang 双爽霜
shui 水睡税
shun 顺瞬
shuo 说硕
si 四思司死私丝似寺撕
song 送松宋颂
sou 搜艘
su 素苏诉宿塑俗肃速
suan 算酸蒜
sui 虽岁随碎穗遂
sun 损孙笋
suo 所缩锁索
ta 他她它塔踏塌
tai 太台态抬泰胎
tan 谈探坦贪摊滩炭弹
tang 堂唐糖躺趟汤
tao 套讨逃桃陶涛淘
te 特
teng 疼腾藤
ti 体提题替踢梯剔
tian 天田填甜添舔
tiao 条跳挑
tie 铁贴帖
ting 听停厅挺庭亭
tong 同通统痛铜童桶筒
tou 头投透偷
tu 图土突途吐兔涂徒
tuan 团
tui 推退腿
tun 吞屯
tuo 拖脱托妥
wa 挖哇瓦袜娃
wai 外歪
wan 万完晚玩湾碗弯腕婉
wang 王网往望忘旺亡
wei 为位未委围卫尾维伟味危微喂魏慰
wen 问文闻稳温吻纹
weng 翁瓮
wo 我握卧窝沃
wu 无五务物武午舞误屋乌污吴悟雾勿
xi 西系息细习喜洗希析吸席戏溪熄稀袭惜
xia 下夏峡侠霞瞎虾辖
xian 现先线显现限县险鲜献闲贤陷纤
xiang 想向相象项香乡箱详响巷像
xiao 小笑校效消销晓肖孝啸
xie 写些协谢鞋斜携械泄蟹
xin 心新信欣薪辛锌芯
xing 行性形星兴幸姓型醒刑杏
xiong 胸兄雄凶熊
xiu 修秀休绣袖嗅
xu 需许续序须虚徐蓄叙绪
xuan 选宣悬旋玄
xue 学雪血穴
xun 训讯寻巡迅循旬
ya 压呀牙亚雅鸦押鸭
yan 研眼言严烟演验延颜沿盐燕宴艳厌岩
yang 样阳养央洋扬氧羊仰
yao 要药摇腰咬遥瑶
ye 也业夜叶页野液爷冶
yi 一以已意义议易医衣依移益亿忆艺异宜遗仪乙
yin 因音引印银饮隐阴姻
ying 应英影营硬映迎盈樱
yo 哟
yong 用永勇拥涌泳庸
you 有又由油游友右优邮忧尤幼犹
yu 于与语玉雨预育鱼域余遇御欲羽狱裕愈渔娱
yuan 员远原院源元愿圆园缘援怨袁
yue 月越约跃悦阅岳粤
yun 运云允孕晕匀韵
za 杂砸咋
zai 在再载灾宰栽
zan 咱暂赞攒
zang 脏葬
zao 早造遭糟燥噪灶凿
ze 则责择泽
zei 贼
zen 怎
zeng 增赠
zha 扎炸闸眨榨渣
zhai 摘窄债宅寨
zhan 站战展占盏斩崭绽
zhang 长张章掌涨账帐障丈
zhao 找照招召罩赵兆昭
zhe 这者着折哲浙遮辙
zhen 真阵镇针震诊珍振枕
zheng 正政整证争征蒸睁郑症
zhi 之只知直制指志支治值职质置止纸致智织执植址秩
zhong 中种重众终忠钟肿仲
zhou 周州洲舟轴皱骤
zhu 主住注助竹株朱筑逐祝煮猪诸铸柱嘱
zhua 抓
zhuan 专转砖撰
zhuang 装状庄撞壮桩
zhui 追坠缀
zhun 准
zhuo 捉桌卓琢酌
zi 子字自资紫姿滋仔咨
zong 总宗纵综棕踪
zou 走奏揍邹
zu 组族足阻租祖卒
zuan 钻
zui 最罪醉嘴
zun 尊遵
zuo 作做坐左座昨佐
";

/// The offline pinyin lookup built once from [`PINYIN_TABLE`].
fn pinyin_lookup() -> &'static BTreeMap<char, Vec<&'static str>> {
    static LOOKUP: std::sync::OnceLock<BTreeMap<char, Vec<&'static str>>> =
        std::sync::OnceLock::new();
    LOOKUP.get_or_init(|| {
        let mut map: BTreeMap<char, Vec<&'static str>> = BTreeMap::new();
        for line in PINYIN_TABLE.lines() {
            let Some((reading, characters)) = line.split_once(' ') else {
                continue;
            };
            let reading: &'static str = Box::leak(reading.to_owned().into_boxed_str());
            for ch in characters.chars() {
                map.entry(ch).or_default().push(reading);
            }
        }
        map
    })
}

/// Whether `ch` is a CJK Unified Ideograph that the pinyin path should read.
fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}')
}

/// Whether `query` (ASCII letters) matches `text` by full pinyin or initials (R1).
fn pinyin_matches(text: &str, query: &str) -> bool {
    if query.is_empty() || !query.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return false;
    }
    let lookup = pinyin_lookup();
    let mut units: Vec<Vec<String>> = Vec::new();
    let mut has_cjk = false;
    for ch in text.chars() {
        if is_cjk(ch) {
            let Some(readings) = lookup.get(&ch) else {
                return false;
            };
            has_cjk = true;
            let mut options = Vec::with_capacity(readings.len() * 2);
            for reading in readings {
                options.push((*reading).to_owned());
                if let Some(first) = reading.chars().next() {
                    options.push(first.to_string());
                }
            }
            units.push(options);
        } else if ch.is_ascii_alphanumeric() {
            units.push(vec![ch.to_ascii_lowercase().to_string()]);
        }
    }
    if !has_cjk {
        return false;
    }
    (0..units.len()).any(|start| pinyin_from(&units, start, query))
}

/// Consumes `query` from unit `index`, letting each CJK character contribute either
/// its full reading or its initial, with a prefix of the last syllable allowed while
/// the user is still typing.
fn pinyin_from(units: &[Vec<String>], index: usize, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let Some(options) = units.get(index) else {
        return false;
    };
    for option in options {
        if let Some(rest) = query.strip_prefix(option.as_str()) {
            if pinyin_from(units, index + 1, rest) {
                return true;
            }
        } else if option.starts_with(query) {
            return true;
        }
    }
    false
}
