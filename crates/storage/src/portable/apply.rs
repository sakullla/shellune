//! Turning a portable document into local data: the preview, then the write.
//!
//! [`ApplyPlan::new`] computes everything — the combined records, the counts the
//! user confirms, the private-key paths that came from another machine — without
//! touching a file. [`ApplyPlan::apply`] then writes exactly what was previewed:
//! it copies every data file into a snapshot first, writes the changed files one
//! by one, and puts every earlier write back when a later one fails.
//! [`ApplyPlan::apply_with_vault`] does the same and then writes the opened
//! passwords into the vault and saves it, putting the files back when the vault
//! cannot be saved (R4, ADR-6).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::path::{Path, PathBuf};

use serde::Serialize;
use shellune_core::{
    AI_PROVIDERS_FORMAT_VERSION, AiProviderBook, ConnectionRecord, ForwardBook, GroupBook,
    HostConfig, HostId, NOTES_FORMAT_VERSION, NoteBook, SNIPPETS_FORMAT_VERSION, SecretString,
    SnippetBook,
};

use super::{
    HostOverlay, HostSecrets, LocalData, LocalState, Platform, PlatformData, PortableError,
    SecretBundle, ShelluneData, VaultHostSecrets, now_unix,
};
use crate::book::{FORMAT_VERSION, HostBook, RecentConnection, UnreadableConnection};
use crate::preferences::Preferences;
use crate::store::write_atomic_file;
use crate::trust::{HostTrust, TrustEntry};
use crate::vault::VaultContent;

/// Every data file a document covers, in the order they are written: the host
/// records first, because they are what a user cannot recreate.
const DATA_FILES: [&str; 8] = [
    crate::store::FILE_NAME,
    crate::group::FILE_NAME,
    crate::forwarding::FILE_NAME,
    crate::snippets::FILE_NAME,
    crate::trust::TRUST_FILE_NAME,
    crate::preferences::FILE_NAME,
    crate::notes::FILE_NAME,
    crate::ai_providers::FILE_NAME,
];

/// Writes one data file (directory, name, bytes); replaced in tests to make a
/// chosen write fail.
type FileWriter<'a> = dyn FnMut(&Path, &str, &[u8]) -> Result<(), String> + 'a;

/// Saves the host passwords an apply wrote, once the files are in place.
type HostCommit<'a, H> = dyn FnMut(&H) -> Result<(), String> + 'a;

/// How a document meets the local data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyMode {
    /// Records are matched by identifier: the document's version of a record
    /// wins, records only this machine has are kept, recents keep the newer time
    /// and accepted server identities are combined.
    Merge,
    /// The local records are replaced by the document's as a whole.
    Replace,
}

/// How many records of one kind a plan adds, changes and removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Records the document brings that this machine does not have.
    pub added: usize,
    /// Records both have, which the document changes.
    pub updated: usize,
    /// Records this machine has that the plan removes.
    pub removed: usize,
}

impl Change {
    /// Whether nothing of this kind changes.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.added == 0 && self.updated == 0 && self.removed == 0
    }
}

/// A machine-specific field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformField {
    /// The private key file of an SSH host.
    IdentityFile,
    /// The device of a serial connection.
    SerialDevice,
}

/// A record whose machine-specific field came from another machine.
///
/// The document had no section for this platform naming the record, and this
/// machine did not have the record either, so the value the other machine used is
/// kept. The interface checks whether that file exists here and says so; the
/// record is neither dropped nor blocked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformFallback {
    /// The record.
    pub id: HostId,
    /// Its name, for the preview.
    pub name: String,
    /// Which field.
    pub field: PlatformField,
    /// The value taken from the shared record.
    pub value: String,
}

/// What applying a document would do, computed without writing anything.
pub struct ApplyPlan {
    mode: ApplyMode,
    platform: Platform,
    source_platform: String,
    source_app_version: String,
    created_unix: u64,
    has_secrets: bool,
    hosts: Change,
    groups: Change,
    forwards: Change,
    snippets: Change,
    known_hosts: Change,
    notes: Change,
    ai_providers: Change,
    preferences_changed: bool,
    keymap_changed: bool,
    fallbacks: Vec<PlatformFallback>,
    trust_conflicts: Vec<TrustConflict>,
    secrets: Vec<(HostId, SecretString)>,
    forgets: Vec<HostId>,
    base: LocalState,
    next: LocalState,
    files: Vec<(&'static str, Vec<u8>)>,
}

/// A server both sides trust, but with different identities.
///
/// A merge keeps this machine's identity, because a stored identity is never
/// replaced by a different one; a replace takes the document's. Either way the
/// preview lists it so the user sees that a server's key differs between machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustConflict {
    /// The server name or address.
    pub host: String,
    /// The server port.
    pub port: u16,
    /// The key algorithm that conflicted.
    pub algorithm: String,
    /// The fingerprint this machine trusts.
    pub local_fingerprint: String,
    /// The fingerprint the document trusts.
    pub document_fingerprint: String,
}

impl fmt::Debug for ApplyPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApplyPlan")
            .field("mode", &self.mode)
            .field("platform", &self.platform)
            .field("source_platform", &self.source_platform)
            .field("hosts", &self.hosts)
            .field("groups", &self.groups)
            .field("forwards", &self.forwards)
            .field("snippets", &self.snippets)
            .field("known_hosts", &self.known_hosts)
            .field("notes", &self.notes)
            .field("ai_providers", &self.ai_providers)
            .field("preferences_changed", &self.preferences_changed)
            .field("trust_conflicts", &self.trust_conflicts)
            .field("secrets", &self.secrets.len())
            .field("forgets", &self.forgets)
            .field("files", &self.files().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What an applied plan did.
#[derive(Clone, Debug)]
pub struct ApplyOutcome {
    /// The snapshot holding the files as they were; `None` when nothing needed
    /// writing.
    pub snapshot: Option<PathBuf>,
    /// The data files that were written.
    pub files_written: Vec<&'static str>,
    /// How many passwords were written into the vault (a password the vault
    /// already held as it is does not count).
    pub secrets_saved: usize,
    /// How many passwords became tombstones in the vault because their record
    /// is gone or no longer remembers one.
    pub secrets_forgotten: usize,
    /// Records whose password should have been removed but could not be; an
    /// apply that writes into the vault always removes them, so this stays
    /// empty and is kept for the interfaces that list it.
    pub secrets_not_forgotten: Vec<HostId>,
    /// The local data as it now is, for the interface to reload.
    pub state: LocalState,
}

impl ApplyPlan {
    /// Plans applying `document` to `local` on `platform`.
    ///
    /// `secrets` are the passwords opened from the document; each one whose
    /// record ends up in the combined book and can remember a password is planned
    /// to be saved, and its record is marked as remembering it.
    ///
    /// Whether a record remembers its password is a fact about this machine's
    /// vault, so it never comes from the document: a record remembers
    /// when a password from `secrets` is saved for it, or when this machine's own
    /// record already remembered (and its sign-in method still reads a secret);
    /// otherwise it does not. A password this machine kept for a record that is
    /// removed, or no longer remembers, is planned to be forgotten.
    ///
    /// `local` must be what [`LocalData::load`] reads now: [`ApplyPlan::apply`]
    /// refuses to write when the files changed after planning.
    ///
    /// # Errors
    ///
    /// Returns [`PortableError::Corrupt`] when the combined records break a rule
    /// of the stores, which a document that passed [`ShelluneData::from_json`] and
    /// a local state that loaded cleanly do not.
    pub fn new(
        document: &ShelluneData,
        local: &LocalState,
        platform: Platform,
        mode: ApplyMode,
        secrets: Option<&SecretBundle>,
    ) -> Result<Self, PortableError> {
        let shared = document.shared();
        let section = document.platform(platform);
        let mut fallbacks = Vec::new();
        let BookPlan {
            book: hosts,
            to_save: secrets,
            to_forget: forgets,
        } = plan_book(
            shared.hosts(),
            &local.hosts,
            section.as_ref(),
            mode,
            secrets,
            &mut fallbacks,
        )?;
        let groups = plan_groups(shared.groups(), &local.groups, mode)?;
        let forwards = plan_forwards(shared.forwards(), &local.forwards, mode)?;
        let snippets = plan_snippets(shared.snippets(), &local.snippets, mode)?;
        let mut trust_conflicts = Vec::new();
        let known_hosts = plan_trust(
            shared.known_hosts(),
            &local.known_hosts,
            mode,
            &mut trust_conflicts,
        )?;
        let preferences = plan_preferences(
            document,
            &local.preferences,
            section.as_ref(),
            platform,
            mode,
        );
        let notes = plan_notes(shared.notes(), &local.notes, mode)?;
        let ai_providers = plan_ai_providers(shared.ai_providers(), &local.ai_providers, mode)?;
        let next = LocalState {
            hosts,
            groups,
            forwards,
            snippets,
            known_hosts,
            preferences,
            notes,
            ai_providers,
        };

        let keymap_of = |preferences: &Preferences| {
            preferences
                .keymap
                .as_ref()
                .map(|keymap| keymap.for_platform(platform.as_str()).to_vec())
                .unwrap_or_default()
        };
        let plan = Self {
            mode,
            platform,
            source_platform: document.source_platform().to_owned(),
            source_app_version: document.source_app_version().to_owned(),
            created_unix: document.created_unix(),
            has_secrets: document.has_secrets(),
            hosts: diff(
                local.hosts.records().into_iter().map(|r| (r.id(), r)),
                next.hosts.records().into_iter().map(|r| (r.id(), r)),
            ),
            groups: diff(
                local
                    .groups
                    .paths()
                    .iter()
                    .map(|path| (path.clone(), local.groups.defaults_for(path).cloned())),
                next.groups
                    .paths()
                    .iter()
                    .map(|path| (path.clone(), next.groups.defaults_for(path).cloned())),
            ),
            forwards: diff(
                local.forwards.rules().iter().map(|rule| (rule.id(), rule)),
                next.forwards.rules().iter().map(|rule| (rule.id(), rule)),
            ),
            snippets: diff(
                local.snippets.snippets().iter().map(|s| (s.id(), s)),
                next.snippets.snippets().iter().map(|s| (s.id(), s)),
            ),
            known_hosts: diff(
                local.known_hosts.entries().iter().map(trust_key),
                next.known_hosts.entries().iter().map(trust_key),
            ),
            notes: diff(
                local.notes.notes().iter().map(|note| (note.id(), note)),
                next.notes.notes().iter().map(|note| (note.id(), note)),
            ),
            ai_providers: diff(
                local
                    .ai_providers
                    .providers()
                    .iter()
                    .map(|provider| (provider.id(), provider)),
                next.ai_providers
                    .providers()
                    .iter()
                    .map(|provider| (provider.id(), provider)),
            ),
            preferences_changed: next.preferences != local.preferences,
            keymap_changed: keymap_of(&next.preferences) != keymap_of(&local.preferences),
            fallbacks,
            trust_conflicts,
            secrets,
            forgets,
            files: changed_files(local, &next)?,
            base: local.clone(),
            next,
        };
        Ok(plan)
    }

    /// Plans replacing only the recent-connection log of `local` with `recents`
    /// (see [`super::merge_recent_connections`]); every other record, preference
    /// and password stays as it is. An entry naming a record `local` does not hold
    /// is dropped. Applying it takes the same snapshot and refuses the same way as
    /// a document's plan.
    ///
    /// # Errors
    ///
    /// Returns [`PortableError::Corrupt`] when the host book cannot be rebuilt
    /// and [`PortableError::Encode`] when a file cannot be serialized.
    pub fn with_recents(
        local: &LocalState,
        platform: Platform,
        recents: &[RecentConnection],
    ) -> Result<Self, PortableError> {
        Self::with_recents_and_secrets(local, platform, recents, None)
    }

    /// [`Self::with_recents`], and every record of `local` that `secrets`
    /// holds a password for remembers it, as [`Self::new`] marks the records
    /// of a document: a password another machine remembered and that arrived
    /// here in the merged vault is one this machine remembers too. Those
    /// passwords are planned to be saved, which leaves a vault that already
    /// holds them unchanged. Nothing is forgotten.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::with_recents`].
    pub fn with_recents_and_secrets(
        local: &LocalState,
        platform: Platform,
        recents: &[RecentConnection],
        secrets: Option<&SecretBundle>,
    ) -> Result<Self, PortableError> {
        let mut next = local.clone();
        let mut records = local.hosts.records();
        let mut to_save = Vec::new();
        if let Some(bundle) = secrets {
            for record in &mut records {
                let Some(secret) = bundle.get(record.id()) else {
                    continue;
                };
                set_remembers(record, true);
                // An SSH host that signs in without a password cannot
                // remember one.
                if record.remembers_secret() {
                    to_save.push((record.id(), secret.clone()));
                }
            }
        }
        next.hosts = build_book(
            &records,
            recents,
            local.hosts.favorites(),
            local.hosts.unreadable_connections(),
        )?;
        Ok(Self {
            mode: ApplyMode::Merge,
            platform,
            source_platform: platform.as_str().to_owned(),
            source_app_version: env!("CARGO_PKG_VERSION").to_owned(),
            created_unix: now_unix(),
            has_secrets: false,
            hosts: diff(
                local.hosts.records().into_iter().map(|r| (r.id(), r)),
                next.hosts.records().into_iter().map(|r| (r.id(), r)),
            ),
            groups: Change::default(),
            forwards: Change::default(),
            snippets: Change::default(),
            known_hosts: Change::default(),
            notes: Change::default(),
            ai_providers: Change::default(),
            preferences_changed: false,
            keymap_changed: false,
            fallbacks: Vec::new(),
            trust_conflicts: Vec::new(),
            secrets: to_save,
            forgets: Vec::new(),
            files: changed_files(local, &next)?,
            base: local.clone(),
            next,
        })
    }

    /// Merge or replace.
    #[must_use]
    pub fn mode(&self) -> ApplyMode {
        self.mode
    }

    /// The platform the plan applies to.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The platform the document was made on, as written in it.
    #[must_use]
    pub fn source_platform(&self) -> &str {
        &self.source_platform
    }

    /// The application version that made the document.
    #[must_use]
    pub fn source_app_version(&self) -> &str {
        &self.source_app_version
    }

    /// When the document was made.
    #[must_use]
    pub fn created_unix(&self) -> u64 {
        self.created_unix
    }

    /// Whether the document carries sealed passwords.
    #[must_use]
    pub fn has_secrets(&self) -> bool {
        self.has_secrets
    }

    /// How many passwords applying will save.
    #[must_use]
    pub fn secrets_to_import(&self) -> usize {
        self.secrets.len()
    }

    /// Records whose saved password applying removes from the vault: the
    /// record is removed, or its sign-in method no longer reads a secret.
    #[must_use]
    pub fn secrets_to_forget(&self) -> &[HostId] {
        &self.forgets
    }

    /// Servers trusted on both sides with different identities.
    #[must_use]
    pub fn trust_conflicts(&self) -> &[TrustConflict] {
        &self.trust_conflicts
    }

    /// Saved connections of every protocol.
    #[must_use]
    pub fn hosts(&self) -> Change {
        self.hosts
    }

    /// Groups (added, removed, or whose group defaults changed).
    #[must_use]
    pub fn groups(&self) -> Change {
        self.groups
    }

    /// Forwarding rules.
    #[must_use]
    pub fn forwards(&self) -> Change {
        self.forwards
    }

    /// Saved commands.
    #[must_use]
    pub fn snippets(&self) -> Change {
        self.snippets
    }

    /// Accepted server identities.
    #[must_use]
    pub fn known_hosts(&self) -> Change {
        self.known_hosts
    }

    /// Runbook notes.
    #[must_use]
    pub fn notes(&self) -> Change {
        self.notes
    }

    /// Non-secret AI provider configurations.
    #[must_use]
    pub fn ai_providers(&self) -> Change {
        self.ai_providers
    }

    /// Whether any preference changes, key bindings included.
    #[must_use]
    pub fn preferences_changed(&self) -> bool {
        self.preferences_changed
    }

    /// Whether this platform's key bindings change.
    #[must_use]
    pub fn keymap_changed(&self) -> bool {
        self.keymap_changed
    }

    /// Records whose private-key path or serial device came from another machine.
    #[must_use]
    pub fn fallbacks(&self) -> &[PlatformFallback] {
        &self.fallbacks
    }

    /// The local data as it will be once applied.
    #[must_use]
    pub fn result(&self) -> &LocalState {
        &self.next
    }

    /// The data files applying will write.
    pub fn files(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.files.iter().map(|(name, _)| *name)
    }

    /// Whether applying would change nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.secrets.is_empty() && self.forgets.is_empty()
    }

    /// Writes the plan into the data directory, for a plan that brings no
    /// password (see [`Self::apply_with_vault`] for one that does).
    ///
    /// The data files are first read again and compared with the data the plan
    /// was made from; when they differ (something was saved after the preview)
    /// nothing is written and the caller plans again.
    ///
    /// Every data file is copied into a new snapshot (named after `reason`)
    /// before the first write; the changed files are then written one by one,
    /// each atomically. When a step fails, every file already written gets its
    /// previous bytes back (or is removed if it did not exist), so the data is
    /// what it was before. The system credential store is never touched: a
    /// record that stopped remembering its password is only reported in
    /// [`Self::secrets_to_forget`].
    ///
    /// # Errors
    ///
    /// Returns [`PortableError::Changed`] when the data changed after planning
    /// (nothing was written), [`PortableError::Local`] when it cannot be read
    /// or when the plan brings passwords and there is no vault to keep them in
    /// (nothing was written), [`PortableError::Snapshot`] when the snapshot
    /// could not be made (nothing was written), and [`PortableError::Apply`]
    /// when a later step failed.
    pub fn apply(&self, data: &LocalData, reason: &str) -> Result<ApplyOutcome, PortableError> {
        self.apply_files(data, reason, &mut write_file)
    }

    /// Writes the plan into the data directory and its passwords into `vault`,
    /// as one step (R4, ADR-6).
    ///
    /// The files are written as [`Self::apply`] writes them. Then every
    /// password the plan brings is set in `vault` as written by `device_id`,
    /// every record that stopped remembering its password gets a tombstone,
    /// and `commit` saves the vault — a vault that holds a record's password
    /// and the file that marks the record as remembering it are written
    /// together. When `commit` fails, every file already written is put back
    /// and [`PortableError::Apply`] says so; `vault` then holds changes that
    /// were never saved, and the caller drops it. `commit` is called whenever
    /// the data is unchanged since planning, even when the plan writes no
    /// file, so a caller can save a vault it changed beside the plan.
    ///
    /// The system credential store is never touched for a host's password.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::apply`], and [`PortableError::Apply`] when
    /// `commit` failed.
    pub fn apply_with_vault(
        &self,
        data: &LocalData,
        vault: &mut VaultContent,
        device_id: &str,
        reason: &str,
        commit: &mut dyn FnMut(&VaultContent) -> Result<(), String>,
    ) -> Result<ApplyOutcome, PortableError> {
        let mut secrets = VaultHostSecrets {
            content: vault,
            device_id,
        };
        let mut save = |secrets: &VaultHostSecrets<'_>| commit(&*secrets.content);
        self.apply_inner(
            data,
            Some((&mut secrets, &mut save)),
            reason,
            &mut write_file,
        )
    }

    fn apply_files(
        &self,
        data: &LocalData,
        reason: &str,
        write: &mut FileWriter<'_>,
    ) -> Result<ApplyOutcome, PortableError> {
        self.apply_inner::<VaultHostSecrets<'_>>(data, None, reason, write)
    }

    fn apply_inner<H: HostSecrets>(
        &self,
        data: &LocalData,
        vault: Option<(&mut H, &mut HostCommit<'_, H>)>,
        reason: &str,
        write: &mut FileWriter<'_>,
    ) -> Result<ApplyOutcome, PortableError> {
        if vault.is_none() && !self.secrets.is_empty() {
            return Err(PortableError::Local {
                label: "encrypted vault",
                reason: "the passwords to import need a vault to be kept in; nothing was changed"
                    .to_owned(),
            });
        }
        if self.files.is_empty() && vault.is_none() {
            if data.load()? != self.base {
                return Err(PortableError::Changed);
            }
            return Ok(ApplyOutcome {
                snapshot: None,
                files_written: Vec::new(),
                secrets_saved: 0,
                secrets_forgotten: 0,
                secrets_not_forgotten: Vec::new(),
                state: self.next.clone(),
            });
        }
        let root = data.root();
        let _lock =
            crate::store::StorageLock::acquire(root).map_err(|error| PortableError::Local {
                label: "storage lock",
                reason: error.to_string(),
            })?;
        if data.load()? != self.base {
            return Err(PortableError::Changed);
        }
        let mut written: Vec<&'static str> = Vec::new();
        let mut previous: Vec<(&'static str, Option<Vec<u8>>)> = Vec::new();
        let snapshot = if self.files.is_empty() {
            None
        } else {
            for name in DATA_FILES {
                let path = root.join(name);
                match std::fs::read(&path) {
                    Ok(bytes) => previous.push((name, Some(bytes))),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        previous.push((name, None));
                    }
                    Err(error) => {
                        return Err(PortableError::Snapshot {
                            path,
                            reason: error.to_string(),
                        });
                    }
                }
            }
            let copies: Vec<(&str, &[u8])> = previous
                .iter()
                .filter_map(|(name, bytes)| bytes.as_deref().map(|bytes| (*name, bytes)))
                .collect();
            let snapshot = data.snapshots().create(reason, now_unix(), &copies)?;
            for (name, bytes) in &self.files {
                if let Err(reason) = write(root, name, bytes) {
                    let restored = restore_files(root, &written, &previous);
                    return Err(PortableError::Apply {
                        step: format!("Writing {name}"),
                        reason,
                        restored,
                        snapshot,
                    });
                }
                written.push(name);
            }
            Some(snapshot)
        };

        let mut secrets_saved = 0;
        let mut secrets_forgotten = 0;
        if let Some((secrets, commit)) = vault {
            for (id, secret) in &self.secrets {
                if secrets.set(*id, secret.clone()) {
                    secrets_saved += 1;
                }
            }
            // A password nobody reads any more becomes a tombstone, so the
            // deletion travels with the vault like every other one.
            for id in &self.forgets {
                if secrets.remove(*id) {
                    secrets_forgotten += 1;
                }
            }
            if let Err(reason) = commit(&*secrets) {
                let restored = restore_files(root, &written, &previous);
                return Err(PortableError::Apply {
                    step: "Saving the encrypted vault".to_owned(),
                    reason,
                    restored,
                    snapshot: snapshot
                        .unwrap_or_else(|| root.join(super::snapshot::SNAPSHOT_DIRECTORY)),
                });
            }
        }

        Ok(ApplyOutcome {
            snapshot,
            files_written: written,
            secrets_saved,
            secrets_forgotten,
            secrets_not_forgotten: Vec::new(),
            state: self.next.clone(),
        })
    }
}

/// Writes one data file atomically: what an apply does outside of tests.
fn write_file(root: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    write_atomic_file(root, name, bytes).map_err(|error| error.to_string())
}

/// Puts back the files written so far; true when every one was restored.
fn restore_files(
    root: &Path,
    written: &[&'static str],
    previous: &[(&'static str, Option<Vec<u8>>)],
) -> bool {
    let mut restored = true;
    for name in written.iter().rev() {
        let before = previous
            .iter()
            .find(|(file, _)| file == name)
            .and_then(|(_, bytes)| bytes.as_deref());
        let outcome = match before {
            Some(bytes) => write_atomic_file(root, name, bytes).is_ok(),
            None => match std::fs::remove_file(root.join(name)) {
                Ok(()) => true,
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            },
        };
        restored &= outcome;
    }
    restored
}

/// The combined host book and what changes in the vault with it.
struct BookPlan {
    book: HostBook,
    /// Passwords from the document to save.
    to_save: Vec<(HostId, SecretString)>,
    /// Records whose password this machine kept and nobody will read any more.
    to_forget: Vec<HostId>,
}

/// Marks whether a record's secret is in the system credential store. An SSH
/// host whose sign-in method reads no secret stays unmarked.
fn set_remembers(record: &mut ConnectionRecord, remember: bool) {
    match record {
        ConnectionRecord::Ssh(host) => host.set_remember_secret(remember),
        ConnectionRecord::Rdp(config) => config.set_remember_secret(remember),
        ConnectionRecord::Vnc(config) => config.set_remember_secret(remember),
        ConnectionRecord::Serial(_) | ConnectionRecord::Telnet(_) => {}
    }
}

/// The same book as a document shares it: no record marked as remembering a
/// password, and no RDP connection carrying its mapped folder.
///
/// Whether a record remembers is a fact about one machine's credential store, and
/// a folder is a path on one machine, so both are left out of the shared records;
/// the folder travels in the platform's own section instead.
pub(super) fn shared_book(book: &HostBook) -> Result<HostBook, PortableError> {
    let local_only = |record: &ConnectionRecord| {
        record.remembers_secret()
            || matches!(record, ConnectionRecord::Rdp(rdp) if rdp.drive_folder().is_some())
    };
    if !book.records().iter().any(local_only) {
        return Ok(book.clone());
    }
    let records: Vec<ConnectionRecord> = book
        .records()
        .into_iter()
        .map(|mut record| {
            set_remembers(&mut record, false);
            if let ConnectionRecord::Rdp(rdp) = &mut record {
                rdp.set_drive_folder(None::<String>)
                    .map_err(|error| PortableError::Corrupt {
                        reason: error.to_string(),
                    })?;
            }
            Ok(record)
        })
        .collect::<Result<_, PortableError>>()?;
    build_book(
        &records,
        book.recents(),
        book.favorites(),
        book.unreadable_connections(),
    )
}

fn plan_book(
    incoming: &HostBook,
    local: &HostBook,
    section: Option<&PlatformData>,
    mode: ApplyMode,
    secrets: Option<&SecretBundle>,
    fallbacks: &mut Vec<PlatformFallback>,
) -> Result<BookPlan, PortableError> {
    let local_records: HashMap<HostId, ConnectionRecord> = local
        .records()
        .into_iter()
        .map(|record| (record.id(), record))
        .collect();
    let mut arriving = Vec::with_capacity(incoming.connection_count());
    for record in incoming.records() {
        let overlay = section.and_then(|section| section.hosts.get(&record.id()));
        let mine = local_records.get(&record.id());
        arriving.push(resolve_platform(record, overlay, mine, fallbacks)?);
    }

    // Records this build could not read are carried, not dropped: the build that
    // wrote them still needs them. A merge keeps the ones only this machine has.
    let unreadable: Vec<UnreadableConnection> = match mode {
        ApplyMode::Replace => incoming.unreadable_connections().to_vec(),
        ApplyMode::Merge => {
            let incoming_ids: HashSet<HostId> = incoming
                .records()
                .iter()
                .map(ConnectionRecord::id)
                .chain(incoming.unreadable_ids())
                .collect();
            local
                .unreadable_connections()
                .iter()
                .filter(|kept| kept.id().is_none_or(|id| !incoming_ids.contains(&id)))
                .chain(incoming.unreadable_connections())
                .cloned()
                .collect()
        }
    };

    let (mut records, recents, favorites) = match mode {
        ApplyMode::Replace => (
            arriving,
            incoming.recents().to_vec(),
            incoming.favorites().to_vec(),
        ),
        ApplyMode::Merge => {
            let mut records = local.records();
            let positions: HashMap<HostId, usize> = records
                .iter()
                .enumerate()
                .map(|(index, record)| (record.id(), index))
                .collect();
            let arriving_ids: HashSet<HostId> = arriving.iter().map(ConnectionRecord::id).collect();
            for record in arriving {
                match positions.get(&record.id()) {
                    Some(&index) => records[index] = record,
                    None => records.push(record),
                }
            }
            // A record the document carries is a favourite exactly when the
            // document says so; a record only this machine has keeps its mark.
            let mut favorites: Vec<HostId> = local
                .favorites()
                .iter()
                .copied()
                .filter(|id| !arriving_ids.contains(id) || incoming.is_favorite(*id))
                .collect();
            for id in incoming.favorites() {
                if !favorites.contains(id) {
                    favorites.push(*id);
                }
            }
            (
                records,
                merge_recents(local.recents(), incoming.recents()),
                favorites,
            )
        }
    };

    // Whether a record remembers its password follows this machine's credential
    // store, never the document: the machine that wrote it had its own store.
    let mut to_save = Vec::new();
    for record in &mut records {
        let id = record.id();
        let secret = secrets.and_then(|bundle| bundle.get(id));
        let kept_here = local_records
            .get(&id)
            .is_some_and(ConnectionRecord::remembers_secret);
        set_remembers(record, secret.is_some() || kept_here);
        // An SSH host that signs in without a password cannot remember one, so
        // its password is not saved either.
        if let Some(secret) = secret
            && record.remembers_secret()
        {
            to_save.push((id, secret.clone()));
        }
    }

    // A password this machine kept is forgotten once its record is gone or no
    // longer reads one, as deleting or editing the record in the application does.
    let remembering: HashSet<HostId> = records
        .iter()
        .filter(|record| record.remembers_secret())
        .map(ConnectionRecord::id)
        .collect();
    let to_forget = local
        .records()
        .iter()
        .filter(|record| record.remembers_secret() && !remembering.contains(&record.id()))
        .map(ConnectionRecord::id)
        .collect();

    Ok(BookPlan {
        book: build_book(&records, &recents, &favorites, &unreadable)?,
        to_save,
        to_forget,
    })
}

/// Puts this machine's private-key path, serial device or mapped folder into a
/// record.
///
/// The platform's own section wins; a record this machine already has keeps its
/// own value; otherwise the shared value stays and is reported. A mapped folder is
/// never taken from the shared record: without a value from this platform the
/// connection maps nothing, and nothing is reported.
fn resolve_platform(
    record: ConnectionRecord,
    overlay: Option<&HostOverlay>,
    mine: Option<&ConnectionRecord>,
    fallbacks: &mut Vec<PlatformFallback>,
) -> Result<ConnectionRecord, PortableError> {
    match record {
        ConnectionRecord::Ssh(mut host) => {
            if let Some(overlay) = overlay {
                host.set_identity_file(overlay.identity_file.clone());
            } else if let Some(ConnectionRecord::Ssh(mine)) = mine {
                host.set_identity_file(mine.identity_file().map(str::to_owned));
            } else if let Some(path) = host.identity_file() {
                fallbacks.push(PlatformFallback {
                    id: host.id(),
                    name: host.name().to_owned(),
                    field: PlatformField::IdentityFile,
                    value: path.to_owned(),
                });
            }
            Ok(ConnectionRecord::Ssh(host))
        }
        ConnectionRecord::Serial(mut serial) => {
            let device = overlay
                .and_then(|overlay| overlay.serial_device.clone())
                .or_else(|| match mine {
                    Some(ConnectionRecord::Serial(mine)) => Some(mine.device().to_owned()),
                    _ => None,
                });
            match device {
                Some(device) => {
                    serial
                        .set_device(device)
                        .map_err(|error| PortableError::Corrupt {
                            reason: format!(
                                "the device of the serial connection {} is unusable: {error}",
                                serial.name()
                            ),
                        })?;
                }
                None => fallbacks.push(PlatformFallback {
                    id: serial.id(),
                    name: serial.name().to_owned(),
                    field: PlatformField::SerialDevice,
                    value: serial.device().to_owned(),
                }),
            }
            Ok(ConnectionRecord::Serial(serial))
        }
        ConnectionRecord::Rdp(mut rdp) => {
            let folder = match (overlay, mine) {
                (Some(overlay), _) => overlay.drive_folder.clone(),
                (None, Some(ConnectionRecord::Rdp(mine))) => mine.drive_folder().map(str::to_owned),
                (None, _) => None,
            };
            rdp.set_drive_folder(folder)
                .map_err(|error| PortableError::Corrupt {
                    reason: format!(
                        "the mapped folder of the RDP connection {} is unusable: {error}",
                        rdp.name()
                    ),
                })?;
            Ok(ConnectionRecord::Rdp(rdp))
        }
        other => Ok(other),
    }
}

/// One record per host, keeping the newer connection time.
fn merge_recents(
    local: &[RecentConnection],
    incoming: &[RecentConnection],
) -> Vec<RecentConnection> {
    let mut merged: Vec<RecentConnection> = local.to_vec();
    for recent in incoming {
        match merged
            .iter_mut()
            .find(|saved| saved.host() == recent.host())
        {
            Some(saved) if saved.last_connected_unix() < recent.last_connected_unix() => {
                *saved = *recent;
            }
            Some(_) => {}
            None => merged.push(*recent),
        }
    }
    merged.sort_by_key(|recent| std::cmp::Reverse(recent.last_connected_unix()));
    merged
}

/// Builds a host book through its stored form, so it passes the same checks a
/// loaded file does.
///
/// `unreadable` are records set aside as written (see [`UnreadableConnection`]);
/// one whose identifier a readable record already uses is dropped, because the
/// readable record is the one this machine can keep.
pub(super) fn build_book(
    records: &[ConnectionRecord],
    recents: &[RecentConnection],
    favorites: &[HostId],
    unreadable: &[UnreadableConnection],
) -> Result<HostBook, PortableError> {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Entry<'a> {
        Record(&'a ConnectionRecord),
        Kept(&'a serde_json::Value),
    }

    #[derive(Serialize)]
    struct BookWire<'a> {
        version: u32,
        hosts: Vec<&'a HostConfig>,
        connections: Vec<Entry<'a>>,
        recents: Vec<&'a RecentConnection>,
        favorites: Vec<HostId>,
    }

    let mut ids: HashSet<HostId> = records.iter().map(ConnectionRecord::id).collect();
    let kept: Vec<&UnreadableConnection> = unreadable
        .iter()
        .filter(|kept| kept.id().is_none_or(|id| ids.insert(id)))
        .collect();
    let mut marked = HashSet::new();
    let wire = BookWire {
        version: FORMAT_VERSION,
        hosts: records
            .iter()
            .filter_map(ConnectionRecord::as_ssh)
            .collect(),
        connections: records
            .iter()
            .filter(|record| !record.is_ssh())
            .map(Entry::Record)
            .chain(kept.iter().map(|kept| Entry::Kept(kept.stored())))
            .collect(),
        recents: recents
            .iter()
            .filter(|recent| ids.contains(&recent.host()))
            .collect(),
        favorites: favorites
            .iter()
            .copied()
            .filter(|id| ids.contains(id) && marked.insert(*id))
            .collect(),
    };
    let book: HostBook = serde_json::to_value(&wire)
        .and_then(serde_json::from_value)
        .map_err(|error| PortableError::Corrupt {
            reason: format!("the combined hosts cannot be stored: {error}"),
        })?;
    book.ensure_valid()
        .map_err(|reason| PortableError::Corrupt { reason })?;
    Ok(book)
}

fn plan_groups(
    incoming: &GroupBook,
    local: &GroupBook,
    mode: ApplyMode,
) -> Result<GroupBook, PortableError> {
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let mut groups = local.clone();
    for path in incoming.paths() {
        if !groups.contains(path) {
            groups
                .insert(path)
                .map_err(|error| PortableError::Corrupt {
                    reason: error.to_string(),
                })?;
        }
    }
    for (path, defaults) in incoming.defaults() {
        groups
            .set_defaults(path, Some(defaults.clone()))
            .map_err(|error| PortableError::Corrupt {
                reason: error.to_string(),
            })?;
    }
    Ok(groups)
}

fn plan_forwards(
    incoming: &ForwardBook,
    local: &ForwardBook,
    mode: ApplyMode,
) -> Result<ForwardBook, PortableError> {
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let mut forwards = local.clone();
    for rule in incoming.rules() {
        let outcome = if forwards.rule(rule.id()).is_some() {
            forwards.update(rule.clone())
        } else {
            forwards.insert(rule.clone())
        };
        outcome.map_err(|error| PortableError::Corrupt {
            reason: error.to_string(),
        })?;
    }
    Ok(forwards)
}

fn plan_snippets(
    incoming: &SnippetBook,
    local: &SnippetBook,
    mode: ApplyMode,
) -> Result<SnippetBook, PortableError> {
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let merged = merge_by(local.snippets(), incoming.snippets(), |snippet| {
        snippet.id()
    });
    let book: SnippetBook = serde_json::from_value(serde_json::json!({
        "version": SNIPPETS_FORMAT_VERSION,
        "snippets": merged,
    }))
    .map_err(|error| PortableError::Corrupt {
        reason: format!("the combined saved commands cannot be stored: {error}"),
    })?;
    book.validate()
        .map_err(|reason| PortableError::Corrupt { reason })?;
    Ok(book)
}

fn plan_notes(
    incoming: &NoteBook,
    local: &NoteBook,
    mode: ApplyMode,
) -> Result<NoteBook, PortableError> {
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let merged = merge_by(local.notes(), incoming.notes(), shellune_core::Note::id);
    let merged_templates = merge_by(local.templates(), incoming.templates(), |tpl| {
        tpl.id.clone()
    });
    let book: NoteBook = serde_json::from_value(serde_json::json!({
        "version": NOTES_FORMAT_VERSION,
        "notes": merged,
        "templates": merged_templates,
    }))
    .map_err(|error| PortableError::Corrupt {
        reason: format!("the combined runbook notes cannot be stored: {error}"),
    })?;
    book.validate()
        .map_err(|reason| PortableError::Corrupt { reason })?;
    Ok(book)
}

fn plan_ai_providers(
    incoming: &AiProviderBook,
    local: &AiProviderBook,
    mode: ApplyMode,
) -> Result<AiProviderBook, PortableError> {
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let merged = merge_by(
        local.providers(),
        incoming.providers(),
        shellune_core::AiProviderConfig::id,
    );
    let default_provider_id = incoming
        .default_provider_id()
        .filter(|id| merged.iter().any(|p| p.id() == *id))
        .or_else(|| {
            local
                .default_provider_id()
                .filter(|id| merged.iter().any(|p| p.id() == *id))
        })
        .or_else(|| merged.first().map(shellune_core::AiProviderConfig::id));
    let global_system_prompt = incoming
        .global_system_prompt()
        .or_else(|| local.global_system_prompt())
        .map(str::to_owned);
    let merged_host_rules = merge_by(
        local.host_system_prompts(),
        incoming.host_system_prompts(),
        |rule| rule.host_id,
    );
    let merged_slash_raw = merge_by(local.slash_templates(), incoming.slash_templates(), |tpl| {
        tpl.id.clone()
    });
    let normalize_cmd = |command: &str| {
        shellune_core::normalize_ai_slash_command(command)
            .unwrap_or_else(|_| command.trim().trim_start_matches('/').to_ascii_lowercase())
    };
    let incoming_ids: std::collections::HashSet<&str> = incoming
        .slash_templates()
        .iter()
        .map(|tpl| tpl.id.as_str())
        .collect();
    let incoming_cmds: std::collections::HashSet<String> = incoming
        .slash_templates()
        .iter()
        .map(|tpl| normalize_cmd(&tpl.command))
        .collect();
    let mut seen_cmds = std::collections::HashSet::new();
    let mut merged_slash = Vec::with_capacity(merged_slash_raw.len());
    for tpl in merged_slash_raw {
        let cmd = normalize_cmd(&tpl.command);
        if !incoming_ids.contains(tpl.id.as_str()) && incoming_cmds.contains(&cmd) {
            continue;
        }
        if seen_cmds.insert(cmd) {
            merged_slash.push(tpl);
        }
    }
    let book: AiProviderBook = serde_json::from_value(serde_json::json!({
        "version": AI_PROVIDERS_FORMAT_VERSION,
        "default_provider_id": default_provider_id,
        "providers": merged,
        "global_system_prompt": global_system_prompt,
        "host_system_prompts": merged_host_rules,
        "slash_templates": merged_slash,
    }))
    .map_err(|error| PortableError::Corrupt {
        reason: format!("the combined AI providers cannot be stored: {error}"),
    })?;
    book.validate()
        .map_err(|reason| PortableError::Corrupt { reason })?;
    Ok(book)
}

/// The combined server identities.
///
/// A merge is a union keyed by `(host, port, algorithm)`: an identity only one
/// side has (including a second algorithm for an already-trusted server) is kept,
/// one both sides agree on takes the document's entry, and when the two differ for
/// the same algorithm this machine's stays, because a stored identity is never
/// replaced by a different one. Every such difference is reported, in both modes.
fn plan_trust(
    incoming: &HostTrust,
    local: &HostTrust,
    mode: ApplyMode,
    conflicts: &mut Vec<TrustConflict>,
) -> Result<HostTrust, PortableError> {
    for entry in incoming.entries() {
        if let Some(mine) = local.entry_for(entry.host(), entry.port(), entry.algorithm())
            && !same_identity(mine, entry)
        {
            conflicts.push(TrustConflict {
                host: entry.host().to_owned(),
                port: entry.port(),
                algorithm: entry.algorithm().to_owned(),
                local_fingerprint: mine.fingerprint().to_owned(),
                document_fingerprint: entry.fingerprint().to_owned(),
            });
        }
    }
    if mode == ApplyMode::Replace {
        return Ok(incoming.clone());
    }
    let agreed: Vec<TrustEntry> = incoming
        .entries()
        .iter()
        .filter(|entry| {
            local
                .entry_for(entry.host(), entry.port(), entry.algorithm())
                .is_none_or(|mine| same_identity(mine, entry))
        })
        .cloned()
        .collect();
    let merged = merge_by(local.entries(), &agreed, |entry| {
        (
            entry.host().to_owned(),
            entry.port(),
            entry.algorithm().to_owned(),
        )
    });
    HostTrust::from_entries(merged).map_err(|reason| PortableError::Corrupt {
        reason: format!("the combined server identities cannot be stored: {reason}"),
    })
}

/// Whether two entries name the same key for their server.
fn same_identity(left: &TrustEntry, right: &TrustEntry) -> bool {
    left.algorithm() == right.algorithm()
        && left.fingerprint() == right.fingerprint()
        && left.public_key() == right.public_key()
}

fn plan_preferences(
    document: &ShelluneData,
    local: &Preferences,
    section: Option<&PlatformData>,
    platform: Platform,
    mode: ApplyMode,
) -> Preferences {
    let merge = mode == ApplyMode::Merge;
    let mut preferences = local.clone();
    document
        .shared()
        .preferences()
        .apply_to(&mut preferences, merge);
    // Without a section for this platform the document knows nothing about this
    // machine's screen or keyboard, so those choices stay as they are.
    if let Some(section) = section {
        if let Some(entries) = &section.keymap {
            let mut keymap = preferences.keymap.take().unwrap_or_default();
            keymap.set_for_platform(platform.as_str(), entries.clone());
            preferences.keymap = (!keymap.is_empty()).then_some(keymap);
        }
        if !merge || section.text_size.is_some() {
            preferences.text_size = section.text_size;
        }
        if !merge || section.ui_density.is_some() {
            preferences.ui_density.clone_from(&section.ui_density);
        }
        if !merge || section.terminal_padding.is_some() {
            preferences
                .terminal_padding
                .clone_from(&section.terminal_padding);
        }
        if !merge || section.sidebar_collapsed.is_some() {
            preferences.sidebar_collapsed = section.sidebar_collapsed;
        }
    }
    preferences
}

/// Records of one kind, matched by `key`: the local order, each record replaced
/// by the incoming one with the same key, then the incoming records that are new.
fn merge_by<T: Clone, K: Eq + Hash>(local: &[T], incoming: &[T], key: impl Fn(&T) -> K) -> Vec<T> {
    let mut merged: Vec<T> = local.to_vec();
    let positions: HashMap<K, usize> = merged
        .iter()
        .enumerate()
        .map(|(index, item)| (key(item), index))
        .collect();
    for item in incoming {
        match positions.get(&key(item)) {
            Some(&index) => merged[index] = item.clone(),
            None => merged.push(item.clone()),
        }
    }
    merged
}

/// Counts what changes between two keyed collections.
fn diff<K: Eq + Hash, T: PartialEq>(
    before: impl Iterator<Item = (K, T)>,
    after: impl Iterator<Item = (K, T)>,
) -> Change {
    let before: HashMap<K, T> = before.collect();
    let mut change = Change::default();
    let mut seen = HashSet::new();
    for (key, item) in after {
        match before.get(&key) {
            None => change.added += 1,
            Some(previous) if *previous != item => change.updated += 1,
            Some(_) => {}
        }
        seen.insert(key);
    }
    change.removed = before.keys().filter(|key| !seen.contains(*key)).count();
    change
}

fn trust_key(entry: &TrustEntry) -> ((String, u16, String), &TrustEntry) {
    (
        (
            entry.host().to_owned(),
            entry.port(),
            entry.algorithm().to_owned(),
        ),
        entry,
    )
}

/// The data files whose content differs, with the bytes to write.
fn changed_files(
    local: &LocalState,
    next: &LocalState,
) -> Result<Vec<(&'static str, Vec<u8>)>, PortableError> {
    fn bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, PortableError> {
        serde_json::to_vec_pretty(value).map_err(|error| PortableError::Encode {
            reason: error.to_string(),
        })
    }
    let pairs = [
        (DATA_FILES[0], bytes(&local.hosts)?, bytes(&next.hosts)?),
        (DATA_FILES[1], bytes(&local.groups)?, bytes(&next.groups)?),
        (
            DATA_FILES[2],
            bytes(&local.forwards)?,
            bytes(&next.forwards)?,
        ),
        (
            DATA_FILES[3],
            bytes(&local.snippets)?,
            bytes(&next.snippets)?,
        ),
        (
            DATA_FILES[4],
            bytes(&local.known_hosts)?,
            bytes(&next.known_hosts)?,
        ),
        (
            DATA_FILES[5],
            bytes(&local.preferences)?,
            bytes(&next.preferences)?,
        ),
        (DATA_FILES[6], bytes(&local.notes)?, bytes(&next.notes)?),
        (
            DATA_FILES[7],
            bytes(&local.ai_providers)?,
            bytes(&next.ai_providers)?,
        ),
    ];
    Ok(pairs
        .into_iter()
        .filter(|(_, before, after)| before != after)
        .map(|(name, _, after)| (name, after))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portable::ExportOptions;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shellune-apply-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn state_with(names: &[&str]) -> LocalState {
        let mut state = LocalState::default();
        for name in names {
            state
                .hosts
                .insert(HostConfig::new(*name, "10.0.0.1", 22, "me").expect("host"))
                .expect("inserted");
        }
        state.snippets.create("one", "echo one").expect("snippet");
        state.preferences.theme = Some("dark".to_owned());
        state
    }

    #[test]
    fn a_failed_write_puts_back_every_file_already_written() {
        let root = scratch("rollback");
        let data = LocalData::at(&root);
        // The machine has hosts and preferences, but no snippet file yet.
        let mut local = state_with(&["old"]);
        local.snippets = SnippetBook::new();
        crate::HostStore::at(&root)
            .save(&local.hosts)
            .expect("hosts");
        crate::PreferencesStore::at(&root)
            .save(&local.preferences)
            .expect("preferences");
        let before_hosts = std::fs::read(root.join("hosts.json")).expect("hosts");
        let before_preferences = std::fs::read(root.join("preferences.json")).expect("prefs");
        let local = data.load().expect("loads");

        let mut incoming = state_with(&["new-a", "new-b"]);
        incoming.preferences.theme = Some("light".to_owned());
        let document = ShelluneData::export_from_vault(
            &incoming,
            &ExportOptions::new(Platform::Windows),
            None,
            None,
        )
        .expect("exported")
        .document;
        let plan = document
            .plan(&local, Platform::Windows, ApplyMode::Replace, None)
            .expect("planned");
        assert_eq!(
            plan.files().collect::<Vec<_>>(),
            vec!["hosts.json", "snippets.json", "preferences.json"]
        );

        // Hosts and snippets are written for real; the preferences write fails.
        let mut calls = Vec::new();
        let error = plan
            .apply_files(&data, "import", &mut |root, name, bytes| {
                calls.push(name.to_owned());
                if name == "preferences.json" {
                    return Err("the disk is full".to_owned());
                }
                write_atomic_file(root, name, bytes).map_err(|error| error.to_string())
            })
            .expect_err("the third write fails");
        assert_eq!(
            calls,
            vec!["hosts.json", "snippets.json", "preferences.json"]
        );
        let PortableError::Apply {
            restored,
            snapshot,
            step,
            reason,
        } = &error
        else {
            panic!("{error}");
        };
        assert!(restored, "{error}");
        assert!(step.contains("preferences.json"));
        assert_eq!(reason, "the disk is full");
        assert!(error.to_string().contains("put back"), "{error}");
        assert_eq!(
            std::fs::read(root.join("hosts.json")).expect("hosts"),
            before_hosts,
            "the written host file has its previous bytes"
        );
        assert!(
            !root.join("snippets.json").exists(),
            "a file that did not exist before is removed again"
        );
        assert_eq!(
            std::fs::read(root.join("preferences.json")).expect("prefs"),
            before_preferences
        );
        assert_eq!(
            std::fs::read(snapshot.join("hosts.json")).expect("copied"),
            before_hosts
        );
        assert_eq!(data.load().expect("loads"), local);
        let _ = std::fs::remove_dir_all(root);

        // Group defaults export/import via ApplyPlan (Merge & Replace) and Vault reference scanning (R5).
        let prod = shellune_core::GroupPath::parse("Prod").expect("path");
        let dev = shellune_core::GroupPath::parse("Dev").expect("path");
        let mut local_groups = GroupBook::from_paths([prod.clone(), dev.clone()]).expect("groups");
        let mut dev_defaults = shellune_core::GroupDefaults::new();
        dev_defaults.set_user(Some("devuser")).expect("user");
        local_groups
            .set_defaults(&dev, Some(dev_defaults.clone()))
            .expect("dev defaults");

        let mut incoming_groups = GroupBook::from_paths([prod.clone()]).expect("groups");
        let key_id = shellune_core::KeyId::new();
        let cred_id = shellune_core::CredentialId::new();
        let mut prod_defaults = shellune_core::GroupDefaults::new();
        prod_defaults.set_user(Some("ops")).expect("user");
        prod_defaults.set_auth(Some(shellune_core::AuthMethodKind::ManagedKey));
        prod_defaults.set_managed_key_id(Some(key_id));
        prod_defaults
            .set_proxy(Some(
                shellune_core::ProxyConfig::new(
                    shellune_core::ProxyKind::Socks5,
                    "proxy.corp",
                    1080,
                )
                .expect("proxy")
                .with_sign_in("px", Some(cred_id))
                .expect("sign-in"),
            ))
            .expect("proxy");
        incoming_groups
            .set_defaults(&prod, Some(prod_defaults.clone()))
            .expect("prod defaults");

        let local_state = LocalState {
            groups: local_groups,
            ..LocalState::default()
        };
        let incoming_state = LocalState {
            groups: incoming_groups,
            ..LocalState::default()
        };
        let doc = ShelluneData::export_from_vault(
            &incoming_state,
            &ExportOptions::new(Platform::Linux),
            None,
            None,
        )
        .expect("export")
        .document;
        let round_tripped = ShelluneData::from_json(&doc.to_json().expect("json")).expect("parse");
        assert_eq!(
            round_tripped.shared().groups().defaults_for(&prod),
            Some(&prod_defaults)
        );
        let merge_plan = round_tripped
            .plan(&local_state, Platform::Linux, ApplyMode::Merge, None)
            .expect("merge plan");
        assert_eq!(merge_plan.groups().updated, 1);
        assert_eq!(
            merge_plan.result().groups.defaults_for(&prod),
            Some(&prod_defaults)
        );
        assert_eq!(
            merge_plan.result().groups.defaults_for(&dev),
            Some(&dev_defaults)
        );

        let replace_plan = round_tripped
            .plan(&local_state, Platform::Linux, ApplyMode::Replace, None)
            .expect("replace plan");
        assert_eq!(replace_plan.groups().removed, 1);
        assert!(replace_plan.result().groups.defaults_for(&dev).is_none());

        // VaultContent reference scanning covers group default keys and credentials.
        assert_eq!(
            VaultContent::group_key_references(&merge_plan.result().groups, key_id),
            vec![prod.clone()]
        );
        assert_eq!(
            VaultContent::group_credential_references(&merge_plan.result().groups, cred_id),
            vec![prod.clone()]
        );
        let empty_vault = VaultContent::new();
        assert!(
            empty_vault
                .validate_group_references(&merge_plan.result().groups)
                .is_err(),
            "missing vault key referenced by group default must fail validation"
        );

        // GroupStore & GroupService disk compatibility: v1 stays v1, v2 with defaults
        // loads/saves, rename migrates defaults, delete materializes inherited user so
        // hosts.json remains loadable, and v3 is refused.
        let g_root = scratch("group-defaults-disk");
        let service = crate::GroupService::at(&g_root);
        let v1_bytes = "{\n  \"version\": 1,\n  \"groups\": [\n    \"Prod\"\n  ]\n}";
        std::fs::create_dir_all(&g_root).expect("dir");
        std::fs::write(service.groups().path(), v1_bytes).expect("write v1");
        let loaded_v1 = service.groups().load().expect("loads v1");
        assert_eq!(loaded_v1.effective_version(), 1);
        service.groups().save(&loaded_v1).expect("save v1");
        assert_eq!(
            std::fs::read_to_string(service.groups().path()).expect("read v1"),
            v1_bytes,
            "v1 groups.json without defaults must remain byte-for-byte identical"
        );

        let saved_v2 = service
            .set_group_defaults(&loaded_v1, &prod, Some(prod_defaults.clone()))
            .expect("save v2");
        assert_eq!(saved_v2.effective_version(), 2);
        let reloaded_v2 = service.groups().load().expect("reloads v2");
        assert_eq!(reloaded_v2.defaults_for(&prod), Some(&prod_defaults));

        // Deleting Prod while moving an inheriting host to ungrouped materializes "ops"
        // onto the host so hosts.json reloads cleanly.
        let inherited_host =
            HostConfig::new_in_group("db-01", "10.0.2.10", 22, None::<String>, prod.clone())
                .expect("host");
        let host_id = inherited_host.id();
        let hosts_before = HostBook::from_hosts(vec![inherited_host]).expect("book");
        service.hosts().save(&hosts_before).expect("save hosts");
        let (deleted_update, _) = service
            .delete_group(&hosts_before, &reloaded_v2, &prod, None)
            .expect("delete group");
        assert_eq!(
            deleted_update.hosts.host(host_id).expect("host").user(),
            "ops"
        );
        let (disk_hosts, disk_groups) = service.load().expect("reloads after delete");
        assert_eq!(disk_hosts.host(host_id).expect("host").user(), "ops");
        assert!(disk_groups.is_empty());

        // Group names that collide with SECRET_KEYS ("Secret", "Password", "Token",
        // "Credentials", "Private_Key") and "Prod/proxy" must survive GroupStore::save/load
        // and ShelluneData::export/from_json cleanly, while actual injected secret keys fail.
        for name in [
            "Secret",
            "Password",
            "Token",
            "Credentials",
            "Private_Key",
            "Prod/proxy",
        ] {
            let gp = shellune_core::GroupPath::parse(name).expect("path");
            let mut gb = GroupBook::from_paths([gp.clone()]).expect("tree");
            let mut gd = shellune_core::GroupDefaults::new();
            gd.set_user(Some("ops")).expect("user");
            gb.set_defaults(&gp, Some(gd.clone())).expect("set");
            service.groups().save(&gb).expect("save sensitive group");
            let loaded = service.groups().load().expect("load sensitive group");
            assert_eq!(loaded.defaults_for(&gp), Some(&gd), "{name}");
            let exported = ShelluneData::export_from_vault(
                &LocalState {
                    groups: gb,
                    ..LocalState::default()
                },
                &ExportOptions::new(Platform::Linux),
                None,
                None,
            )
            .expect("export sensitive group")
            .document;
            let parsed = ShelluneData::from_json(&exported.to_json().expect("json"))
                .expect("from_json sensitive group");
            assert_eq!(
                parsed.shared().groups().defaults_for(&gp),
                Some(&gd),
                "{name}"
            );
        }

        // Finding 2 regression:
        // (a) Direct HostBook::reassign_group(..., None) refuses blank-user SSH hosts.
        let staging = shellune_core::GroupPath::parse("Staging").expect("staging");
        let blank_host =
            HostConfig::new_in_group("db-blank", "10.0.2.20", 22, None::<String>, prod.clone())
                .expect("host");
        let blank_id = blank_host.id();
        let mut raw_book = HostBook::from_hosts(vec![blank_host.clone()]).expect("book");
        assert!(matches!(
            raw_book.reassign_group(&[blank_id], None),
            Err(crate::BookError::Inconsistent { .. })
        ));
        assert_eq!(
            raw_book.host(blank_id).expect("unchanged").group_path(),
            Some(prod.clone()),
            "refused reassign_group must leave book untouched"
        );
        // (b) HostBook::validate rejects ungrouped blank-user SSH host.
        let mut bad_host = blank_host.clone();
        bad_host.set_group_path(None);
        assert!(matches!(
            HostBook::new().insert(bad_host.clone()),
            Err(crate::BookError::Inconsistent { .. })
        ));
        assert!(HostBook::from_hosts(vec![bad_host]).is_err());

        // (c) Moving an inheriting host from Prod (user="ops") into Staging (no default
        // user) via GroupService::move_hosts materializes "ops" so subsequent delete/ungroup
        // succeeds and hosts.json stays loadable.
        let mut two_groups = GroupBook::from_paths([prod.clone(), staging.clone()]).expect("tree");
        two_groups
            .set_defaults(&prod, Some(prod_defaults.clone()))
            .expect("set prod");
        let book_in_prod = HostBook::from_hosts(vec![blank_host.clone()]).expect("book");
        service.hosts().save(&book_in_prod).expect("save hosts");
        service.groups().save(&two_groups).expect("save groups");
        let moved_to_staging = service
            .move_hosts(&book_in_prod, &two_groups, &[blank_id], Some(&staging))
            .expect("move to staging");
        assert_eq!(
            moved_to_staging.hosts.host(blank_id).expect("host").user(),
            "ops",
            "moving into a group without a default user must materialize the inherited user"
        );
        let (_, _) = service
            .delete_group(
                &moved_to_staging.hosts,
                &moved_to_staging.groups,
                &staging,
                None,
            )
            .expect("deleting staging afterwards succeeds");
        let (reloaded_hosts, _) = service
            .load()
            .expect("reloads cleanly after staging delete");
        assert_eq!(reloaded_hosts.host(blank_id).expect("host").user(), "ops");

        // (d) If a host has blank user and its current group has NO default user,
        // move_hosts(..., None) and delete_group(..., None) must reject before writing disk.
        let no_default_groups = GroupBook::from_paths([prod.clone()]).expect("no defaults");
        let book_no_user = HostBook::from_hosts(vec![blank_host]).expect("book");
        service.hosts().save(&book_no_user).expect("save");
        service.groups().save(&no_default_groups).expect("save");
        assert!(matches!(
            service.move_hosts(&book_no_user, &no_default_groups, &[blank_id], None),
            Err(crate::GroupError::Hosts(
                crate::BookError::Inconsistent { .. }
            ))
        ));
        assert!(matches!(
            service.delete_group(&book_no_user, &no_default_groups, &prod, None),
            Err(crate::GroupError::Hosts(
                crate::BookError::Inconsistent { .. }
            ))
        ));
        let (still_ok_hosts, still_ok_groups) = service
            .load()
            .expect("disk files must remain intact and loadable after refusal");
        assert_eq!(
            still_ok_hosts.host(blank_id).expect("host").group_path(),
            Some(prod)
        );
        assert_eq!(still_ok_groups.len(), 1);

        // Newer format version (v3) is refused cleanly.
        std::fs::write(
            service.groups().path(),
            r#"{"version": 3, "groups": ["Prod"]}"#,
        )
        .expect("write v3");
        assert!(matches!(
            service.groups().load(),
            Err(crate::PersistError::UnsupportedVersion {
                found: 3,
                supported: 2,
                ..
            })
        ));
        let _ = std::fs::remove_dir_all(g_root);
    }

    #[test]
    fn a_vault_that_cannot_be_saved_puts_every_written_file_back() {
        let root = scratch("vault-commit");
        let data = LocalData::at(&root);
        let local = state_with(&["old"]);
        crate::HostStore::at(&root)
            .save(&local.hosts)
            .expect("hosts");
        crate::SnippetStore::at(&root)
            .save(&local.snippets)
            .expect("snippets");
        crate::PreferencesStore::at(&root)
            .save(&local.preferences)
            .expect("preferences");
        let local = data.load().expect("loads");
        let before = data_files(&root);

        let document = ShelluneData::export_from_vault(
            &state_with(&["new"]),
            &ExportOptions::new(Platform::Linux),
            None,
            None,
        )
        .expect("exported")
        .document;
        let plan = document
            .plan(&local, Platform::Linux, ApplyMode::Replace, None)
            .expect("planned");
        let mut vault = VaultContent::new();
        let mut commits = 0;
        let error = plan
            .apply_with_vault(&data, &mut vault, "device-a", "import", &mut |_| {
                commits += 1;
                Err("the vault file is locked".to_owned())
            })
            .expect_err("the vault save fails");
        assert_eq!(commits, 1);
        let PortableError::Apply {
            restored, reason, ..
        } = &error
        else {
            panic!("{error}");
        };
        assert!(restored, "{error}");
        assert_eq!(reason, "the vault file is locked");
        assert_eq!(data_files(&root), before, "every data file is as it was");
        assert_eq!(data.load().expect("loads"), local);

        // An unchanged plan still commits, so a vault changed beside it is saved.
        let same = document
            .plan(&local, Platform::Linux, ApplyMode::Replace, None)
            .expect("planned");
        let mut saved = 0;
        let applied = same
            .apply_with_vault(&data, &mut vault, "device-a", "import", &mut |_| {
                saved += 1;
                Ok(())
            })
            .expect("applied");
        assert_eq!(saved, 1);
        assert!(!applied.files_written.is_empty());
        let unchanged =
            ApplyPlan::with_recents(&applied.state, Platform::Linux, &[]).expect("planned");
        let mut saved = 0;
        let outcome = unchanged
            .apply_with_vault(&data, &mut vault, "device-a", "import", &mut |_| {
                saved += 1;
                Ok(())
            })
            .expect("applied");
        assert_eq!(saved, 1, "a plan that writes no file still commits");
        assert!(outcome.snapshot.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    fn data_files(root: &Path) -> Vec<(&'static str, Option<Vec<u8>>)> {
        DATA_FILES
            .iter()
            .map(|name| (*name, std::fs::read(root.join(name)).ok()))
            .collect()
    }
}
