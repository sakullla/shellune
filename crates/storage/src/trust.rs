//! The host trust library: which server identities the user accepted (R6).
//!
//! The file records public material only — the key algorithm, the OpenSSH style
//! SHA-256 fingerprint and the base64 public key — because a trust decision is
//! about an identity, never about a credential. It is kept apart from the host
//! records so forgetting a server identity is a separate, deliberate act.
//!
//! Two rules decide the shape of this module:
//!
//! * an unknown identity is stored only when the user explicitly accepts it, and
//! * a stored identity is never replaced by a different one. [HostTrust::accept]
//!   refuses the change instead of overwriting, so a server that starts presenting
//!   another key cannot inherit a trust decision the user made for the old one.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::error::StorageError;
use crate::store::write_atomic_file;

/// Name of the trust file inside the data directory.
pub const TRUST_FILE_NAME: &str = "known_hosts.json";

/// The legacy v1 format written when every `(host, port)` has at most one algorithm.
pub const TRUST_BASE_FORMAT_VERSION: u32 = 1;

/// The newest format this build reads and writes (multi-algorithm trust per host/port).
pub const TRUST_FORMAT_VERSION: u32 = 2;

/// Prefix every fingerprint carries, so a value from another hash is not mistaken
/// for one this file compares.
const FINGERPRINT_PREFIX: &str = "SHA256:";

/// Length of the base64 body of a SHA-256 fingerprint (32 bytes, unpadded).
const FINGERPRINT_BODY_LEN: usize = 43;

/// One accepted server identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustEntry {
    host: String,
    port: u16,
    algorithm: String,
    fingerprint: String,
    public_key: String,
    accepted_unix: u64,
}

impl TrustEntry {
    fn address_key(&self) -> (&str, u16, &str) {
        (&self.host, self.port, &self.algorithm)
    }

    /// The host name or address the identity belongs to.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port the identity belongs to.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Key algorithm, as the server named it (for example ssh-ed25519).
    #[must_use]
    pub fn algorithm(&self) -> &str {
        &self.algorithm
    }

    /// The SHA256 fingerprint of the accepted key.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Base64 encoding of the accepted public key.
    #[must_use]
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// When the user accepted this identity, in seconds since the Unix epoch.
    #[must_use]
    pub fn accepted_unix(&self) -> u64 {
        self.accepted_unix
    }
}

/// A server identity that was just presented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKey {
    /// Algorithm the server named.
    pub algorithm: String,
    /// The SHA256 fingerprint this build computed from the key.
    pub fingerprint: String,
    /// Base64 of the key's wire encoding, kept so a trust file stays verifiable.
    pub public_key: String,
}

impl HostKey {
    /// Builds a presented identity, refusing values a fingerprint cannot have.
    ///
    /// # Errors
    ///
    /// Returns the reason when the algorithm is empty or the fingerprint is not a
    /// SHA-256 fingerprint this build produced, so a malformed value can never be
    /// stored as if it were verifiable.
    pub fn new(
        algorithm: impl Into<String>,
        fingerprint: impl Into<String>,
        public_key: impl Into<String>,
    ) -> Result<Self, TrustError> {
        let algorithm = algorithm.into();
        let fingerprint = fingerprint.into();
        let public_key = public_key.into();
        if algorithm.trim().is_empty() {
            return Err(TrustError::Invalid {
                reason: "the key algorithm is empty".to_owned(),
            });
        }
        if !is_sha256_fingerprint(&fingerprint) {
            return Err(TrustError::Invalid {
                reason: format!("'{fingerprint}' is not a SHA256 fingerprint"),
            });
        }
        if public_key.trim().is_empty() {
            return Err(TrustError::Invalid {
                reason: "the public key is empty".to_owned(),
            });
        }
        Ok(Self {
            algorithm,
            fingerprint,
            public_key,
        })
    }
}

/// Whether a string is a fingerprint this build writes.
#[must_use]
pub fn is_sha256_fingerprint(value: &str) -> bool {
    let Some(body) = value.strip_prefix(FINGERPRINT_PREFIX) else {
        return false;
    };
    body.len() == FINGERPRINT_BODY_LEN
        && body.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '+' || character == '/'
        })
}

/// What the stored records say about a presented identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustVerdict {
    /// The same host, port, algorithm, and fingerprint were accepted before.
    Trusted,
    /// Nothing is stored for this host and port.
    Unknown,
    /// One or more other algorithms are already trusted for this host and port,
    /// but this presented algorithm has not been accepted yet.
    AdditionalAlgorithm {
        /// All currently trusted entries for this host and port.
        existing: Vec<TrustEntry>,
    },
    /// A different fingerprint is already trusted for this exact host, port, and algorithm.
    Changed {
        /// The identity that was accepted earlier for this algorithm.
        expected: TrustEntry,
    },
}

impl TrustVerdict {
    /// Whether a connection may go ahead without asking the user.
    #[must_use]
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }

    /// Whether the verdict is a strict same-algorithm key mismatch.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        matches!(self, Self::Changed { .. })
    }

    /// Whether the server presented an additional algorithm for an already-trusted host.
    #[must_use]
    pub fn is_additional_algorithm(&self) -> bool {
        matches!(self, Self::AdditionalAlgorithm { .. })
    }
}

/// Why an identity could not be stored.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    /// A different identity is already trusted for this host and port.
    #[error(
        "a different server identity is already trusted for this host: {stored} was accepted, {presented} was presented"
    )]
    IdentityChanged {
        /// Fingerprint that is already trusted.
        stored: String,
        /// Fingerprint that was presented.
        presented: String,
    },
    /// The value is not something that can be trusted.
    #[error("the server identity cannot be trusted: {reason}")]
    Invalid {
        /// What is wrong with it.
        reason: String,
    },
}

/// The accepted server identities, keyed by `(host, port, algorithm)`.
///
/// Serialization uses dynamic minimum versioning: when every `(host, port)` has at
/// most one accepted algorithm, version 1 is written so older builds remain readable;
/// when any `(host, port)` holds two or more algorithms, version 2 is written.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostTrust {
    version: u32,
    entries: Vec<TrustEntry>,
}

impl Serialize for HostTrust {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct HostTrustRef<'a> {
            version: u32,
            entries: &'a [TrustEntry],
        }
        HostTrustRef {
            version: self.effective_version(),
            entries: &self.entries,
        }
        .serialize(serializer)
    }
}

impl Default for HostTrust {
    fn default() -> Self {
        Self {
            version: TRUST_BASE_FORMAT_VERSION,
            entries: Vec::new(),
        }
    }
}

impl HostTrust {
    /// An empty trust library.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a validated trust library from pre-constructed entries with dynamic versioning.
    ///
    /// # Errors
    ///
    /// Returns the validation error if any entry is invalid or duplicates `(host, port, algorithm)`.
    pub fn from_entries(entries: Vec<TrustEntry>) -> Result<Self, String> {
        let mut trust = Self {
            version: TRUST_BASE_FORMAT_VERSION,
            entries,
        };
        trust.version = trust.effective_version();
        trust.validate()?;
        Ok(trust)
    }

    /// The format version the records were read from or currently require.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Whether any `(host, port)` holds two or more distinct algorithms.
    #[must_use]
    pub fn has_multi_algorithm_host(&self) -> bool {
        let mut counts: HashMap<(&str, u16), usize> = HashMap::new();
        for entry in &self.entries {
            let count = counts.entry((entry.host.as_str(), entry.port)).or_insert(0);
            *count += 1;
            if *count > 1 {
                return true;
            }
        }
        false
    }

    /// Dynamic minimum format version needed to represent the current entries.
    #[must_use]
    pub fn effective_version(&self) -> u32 {
        if self.has_multi_algorithm_host() {
            TRUST_FORMAT_VERSION
        } else {
            TRUST_BASE_FORMAT_VERSION
        }
    }

    /// Every accepted identity, in the order it was accepted.
    #[must_use]
    pub fn entries(&self) -> &[TrustEntry] {
        &self.entries
    }

    /// Whether nothing has been accepted yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The first record for one host and port, when there is one.
    ///
    /// Kept for single-entry callers; prefer [`Self::entries_for`] or [`Self::entry_for`]
    /// when a host may trust multiple key algorithms.
    #[must_use]
    pub fn entry(&self, host: &str, port: u16) -> Option<&TrustEntry> {
        let host = normalize_host(host);
        self.entries
            .iter()
            .find(|entry| entry.host == host && entry.port == port)
    }

    /// Every accepted record for one host and port across all algorithms.
    #[must_use]
    pub fn entries_for(&self, host: &str, port: u16) -> Vec<&TrustEntry> {
        let host = normalize_host(host);
        self.entries
            .iter()
            .filter(|entry| entry.host == host && entry.port == port)
            .collect()
    }

    /// The record for one `(host, port, algorithm)` triple, when there is one.
    #[must_use]
    pub fn entry_for(&self, host: &str, port: u16, algorithm: &str) -> Option<&TrustEntry> {
        let host = normalize_host(host);
        let algorithm = normalize_algorithm(algorithm);
        self.entries
            .iter()
            .find(|entry| entry.host == host && entry.port == port && entry.algorithm == algorithm)
    }

    /// What the records say about a presented identity.
    #[must_use]
    pub fn verdict(&self, host: &str, port: u16, key: &HostKey) -> TrustVerdict {
        let existing = self.entries_for(host, port);
        if existing.is_empty() {
            return TrustVerdict::Unknown;
        }
        let algorithm = normalize_algorithm(&key.algorithm);
        if let Some(matched) = existing.iter().find(|entry| entry.algorithm == algorithm) {
            if matched.fingerprint == key.fingerprint {
                return TrustVerdict::Trusted;
            }
            return TrustVerdict::Changed {
                expected: (*matched).clone(),
            };
        }
        TrustVerdict::AdditionalAlgorithm {
            existing: existing.into_iter().cloned().collect(),
        }
    }

    /// Stores an identity the user accepted for `(host, port, key.algorithm)`.
    ///
    /// Accepting the same `(host, port, algorithm, fingerprint)` twice is idempotent and
    /// keeps the original timestamp. Accepting a different algorithm for an already-trusted
    /// `(host, port)` adds it alongside the existing algorithm(s). Accepting a different
    /// fingerprint for an already-trusted `(host, port, algorithm)` is refused.
    ///
    /// # Errors
    ///
    /// Returns [`TrustError::IdentityChanged`] when another fingerprint is already stored
    /// for the same `(host, port, algorithm)`, and [`TrustError::Invalid`] for an invalid
    /// host, port, algorithm, key, or fingerprint.
    pub fn accept(
        &mut self,
        host: &str,
        port: u16,
        key: &HostKey,
        at_unix: u64,
    ) -> Result<(), TrustError> {
        let host = normalize_host(host);
        if host.is_empty() {
            return Err(TrustError::Invalid {
                reason: "the host name is empty".to_owned(),
            });
        }
        if port == 0 {
            return Err(TrustError::Invalid {
                reason: "port 0 is not a usable SSH port".to_owned(),
            });
        }
        let algorithm = normalize_algorithm(&key.algorithm);
        if algorithm.is_empty() {
            return Err(TrustError::Invalid {
                reason: "the key algorithm is empty".to_owned(),
            });
        }
        if !is_sha256_fingerprint(&key.fingerprint) {
            return Err(TrustError::Invalid {
                reason: format!("'{}' is not a SHA256 fingerprint", key.fingerprint),
            });
        }
        if key.public_key.trim().is_empty() {
            return Err(TrustError::Invalid {
                reason: "the public key is empty".to_owned(),
            });
        }

        match self.entries.iter().position(|entry| {
            entry.host == host && entry.port == port && entry.algorithm == algorithm
        }) {
            Some(index) => {
                let stored = &self.entries[index];
                if stored.fingerprint == key.fingerprint {
                    return Ok(());
                }
                Err(TrustError::IdentityChanged {
                    stored: stored.fingerprint.clone(),
                    presented: key.fingerprint.clone(),
                })
            }
            None => {
                self.entries.push(TrustEntry {
                    host,
                    port,
                    algorithm,
                    fingerprint: key.fingerprint.clone(),
                    public_key: key.public_key.trim().to_owned(),
                    accepted_unix: at_unix,
                });
                self.version = self.effective_version();
                Ok(())
            }
        }
    }

    /// Removes all records for one host and port across all algorithms, returning whether any existed.
    pub fn forget(&mut self, host: &str, port: u16) -> bool {
        let host = normalize_host(host);
        let before = self.entries.len();
        self.entries
            .retain(|entry| !(entry.host == host && entry.port == port));
        let removed = self.entries.len() != before;
        if removed {
            self.version = self.effective_version();
        }
        removed
    }

    /// Removes only the record for one `(host, port, algorithm)`, leaving other algorithms intact.
    pub fn forget_algorithm(&mut self, host: &str, port: u16, algorithm: &str) -> bool {
        let host = normalize_host(host);
        let algorithm = normalize_algorithm(algorithm);
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(entry.host == host && entry.port == port && entry.algorithm == algorithm)
        });
        let removed = self.entries.len() != before;
        if removed {
            self.version = self.effective_version();
        }
        removed
    }

    /// Removes an exact `(host, port, algorithm, fingerprint)` record, returning whether it existed.
    pub fn forget_entry(
        &mut self,
        host: &str,
        port: u16,
        algorithm: &str,
        fingerprint: &str,
    ) -> bool {
        let host = normalize_host(host);
        let algorithm = normalize_algorithm(algorithm);
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(entry.host == host
                && entry.port == port
                && entry.algorithm == algorithm
                && entry.fingerprint == fingerprint)
        });
        let removed = self.entries.len() != before;
        if removed {
            self.version = self.effective_version();
        }
        removed
    }

    /// Applies the vault's authority to the local list, retaining local-only
    /// algorithms in their original order. Both libraries have been validated.
    #[must_use]
    pub fn with_authority(&self, vault: &Self) -> Self {
        let covered: HashSet<_> = vault.entries.iter().map(TrustEntry::address_key).collect();
        let mut combined = Self {
            version: TRUST_BASE_FORMAT_VERSION,
            entries: self
                .entries
                .iter()
                .filter(|entry| !covered.contains(&entry.address_key()))
                .chain(&vault.entries)
                .cloned()
                .collect(),
        };
        combined.version = combined.effective_version();
        combined
    }

    /// Removes all the reviewed records in one pass only if each is still
    /// identical. A change to one record leaves the entire selection intact.
    #[must_use]
    pub fn forget_reviewed<'a>(
        &mut self,
        reviewed: impl IntoIterator<Item = &'a TrustEntry>,
    ) -> bool {
        let mut expected = HashMap::new();
        for entry in reviewed {
            if let Some(previous) = expected.insert(entry.address_key(), entry)
                && previous != entry
            {
                return false;
            }
        }
        if expected.is_empty() {
            return true;
        }
        let matched = self
            .entries
            .iter()
            .filter(|entry| expected.get(&entry.address_key()) == Some(entry))
            .count();
        if matched != expected.len() {
            return false;
        }
        self.entries
            .retain(|entry| !expected.contains_key(&entry.address_key()));
        self.version = self.effective_version();
        true
    }

    /// Copies absent identities from another validated library. A key already
    /// trusted here always wins, including when the fingerprint differs.
    pub fn merge_missing_from(&mut self, other: &Self) -> usize {
        let present: HashSet<_> = self.entries.iter().map(TrustEntry::address_key).collect();
        let additions: Vec<_> = other
            .entries
            .iter()
            .filter(|entry| !present.contains(&entry.address_key()))
            .cloned()
            .collect();
        let count = additions.len();
        if count > 0 {
            self.entries.extend(additions);
            self.version = self.effective_version();
        }
        count
    }

    /// Parses an OpenSSH `known_hosts` file and imports non-conflicting entries without
    /// ever overwriting an already-trusted `(host, port, algorithm)` with a different key.
    pub fn import_openssh_known_hosts(
        &mut self,
        text: &str,
        at_unix: u64,
    ) -> KnownHostsImportReport {
        let preview = self.preview_openssh_known_hosts(text, at_unix);
        if !preview.additions.is_empty() {
            self.entries.extend(preview.additions.entries);
            self.version = self.effective_version();
        }
        preview.report
    }

    /// Classifies the file without changing either library. A preview and a
    /// direct import share the same decision for each host, including
    /// duplicates earlier in the same file.
    #[must_use]
    pub fn preview_openssh_known_hosts(&self, text: &str, at_unix: u64) -> KnownHostsPreview {
        let parsed = parse_openssh_known_hosts(text);
        let mut new_indices = Vec::new();
        let mut duplicate_indices = Vec::new();
        let mut conflicts = Vec::new();
        // Parsed records already have canonical addresses and validated keys.
        // Include each accepted line in the index so later duplicates in this
        // same file follow exactly the same rules as existing trust decisions.
        let mut seen: HashMap<_, _> = self
            .entries
            .iter()
            .map(|entry| (entry.address_key(), entry.fingerprint()))
            .collect();
        let mut additions = Vec::new();
        for (index, item) in parsed.entries.iter().enumerate() {
            let address = (item.host.as_str(), item.port, item.key.algorithm.as_str());
            if let Some(&existing) = seen.get(&address) {
                if existing == item.key.fingerprint {
                    duplicate_indices.push(index);
                } else {
                    conflicts.push(KnownHostImportConflict {
                        line: item.line,
                        host: item.host.clone(),
                        port: item.port,
                        algorithm: item.key.algorithm.clone(),
                        existing_fingerprint: existing.to_owned(),
                        presented_fingerprint: item.key.fingerprint.clone(),
                    });
                }
                continue;
            }
            new_indices.push(index);
            seen.insert(address, &item.key.fingerprint);
            additions.push(TrustEntry {
                host: item.host.clone(),
                port: item.port,
                algorithm: item.key.algorithm.clone(),
                fingerprint: item.key.fingerprint.clone(),
                public_key: item.key.public_key.clone(),
                accepted_unix: at_unix,
            });
        }
        let mut additions = Self {
            version: TRUST_BASE_FORMAT_VERSION,
            entries: additions,
        };
        additions.version = additions.effective_version();
        KnownHostsPreview {
            report: KnownHostsImportReport {
                parsed,
                imported: new_indices.len(),
                already_trusted: duplicate_indices.len(),
                conflicts,
            },
            additions,
            new_indices,
            duplicate_indices,
        }
    }

    /// Whether every host, port and algorithm in the other library has a
    /// corresponding entry here. Different fingerprints still occupy a slot.
    #[must_use]
    pub fn covers_addresses(&self, other: &Self) -> bool {
        if other.is_empty() {
            return true;
        }
        let addresses: HashSet<_> = self.entries.iter().map(TrustEntry::address_key).collect();
        other
            .entries
            .iter()
            .all(|entry| addresses.contains(&entry.address_key()))
    }

    /// Checks the invariants a stored document must satisfy.
    ///
    /// # Errors
    ///
    /// Returns the reason a document cannot be used: an unsupported version, an empty
    /// host, port 0, a fingerprint that is not SHA-256, duplicate `(host, port, algorithm)`,
    /// or multiple algorithms stored under format version 1.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != TRUST_BASE_FORMAT_VERSION && self.version != TRUST_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not supported by this build (supports {TRUST_BASE_FORMAT_VERSION}..={TRUST_FORMAT_VERSION})",
                self.version
            ));
        }
        let mut seen_host_port: HashSet<(&str, u16)> = HashSet::new();
        let mut seen_triple: HashSet<(&str, u16, &str)> = HashSet::new();
        for entry in &self.entries {
            if entry.host != normalize_host(&entry.host) || entry.host.is_empty() {
                return Err(format!(
                    "the trust record for '{}' does not use a normalized host",
                    entry.host
                ));
            }
            if entry.port == 0 {
                return Err(format!("the trust record for {} has port 0", entry.host));
            }
            if !is_sha256_fingerprint(&entry.fingerprint) {
                return Err(format!(
                    "the trust record for {} does not hold a SHA256 fingerprint",
                    entry.host
                ));
            }
            let algorithm = normalize_algorithm(&entry.algorithm);
            if algorithm.is_empty()
                || entry.algorithm != algorithm
                || entry.public_key.trim().is_empty()
            {
                return Err(format!(
                    "the trust record for {} is missing its key material",
                    entry.host
                ));
            }
            if !seen_triple.insert((entry.host.as_str(), entry.port, entry.algorithm.as_str())) {
                return Err(format!(
                    "the host {} port {} algorithm {} has two trust records",
                    entry.host, entry.port, entry.algorithm
                ));
            }
            if self.version == TRUST_BASE_FORMAT_VERSION
                && !seen_host_port.insert((entry.host.as_str(), entry.port))
            {
                return Err(format!(
                    "version 1 trust file has two records for host {} port {}",
                    entry.host, entry.port
                ));
            }
        }
        Ok(())
    }
}

/// Lower-cases a host so example.COM and example.com are one identity.
fn normalize_host(host: &str) -> String {
    host.trim().to_lowercase()
}

/// Trims an algorithm name.
fn normalize_algorithm(algorithm: &str) -> String {
    algorithm.trim().to_owned()
}

/// One valid host identity parsed from an OpenSSH `known_hosts` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedKnownHost {
    /// Normalized host name or IP address.
    pub host: String,
    /// SSH port (default 22 unless `[host]:port` was written).
    pub port: u16,
    /// Validated public key and computed SHA-256 fingerprint.
    pub key: HostKey,
    /// One-based line number in the source text.
    pub line: usize,
}

/// Why a line or host entry in an OpenSSH `known_hosts` file was skipped or isolated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnownHostSkipKind {
    /// `@revoked` marker — isolated and never trusted.
    Revoked,
    /// `@cert-authority` marker — CA pins are not imported as host keys.
    CertAuthority,
    /// Hashed hostname (`|1|...`) — cannot be matched to a plain host name.
    HashedHostname,
    /// Wildcard or negated pattern (`*`, `?`, `!`) — not a concrete host pin.
    PatternHostname,
    /// Malformed syntax, invalid port, bad base64, or key blob mismatch.
    Malformed,
}

/// One skipped or isolated item from an OpenSSH `known_hosts` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostSkip {
    /// One-based line number.
    pub line: usize,
    /// Classification of why the line was isolated/skipped.
    pub kind: KnownHostSkipKind,
    /// Safe diagnostic reason.
    pub reason: String,
}

/// Structured result of parsing an OpenSSH `known_hosts` text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownHostsParseReport {
    /// Valid entries ready to import (never including any key marked `@revoked`).
    pub entries: Vec<ParsedKnownHost>,
    /// Detailed skipped/isolated records.
    pub skipped: Vec<KnownHostSkip>,
    /// Count of `@revoked` lines or revoked-key entries isolated.
    pub revoked_count: usize,
    /// Count of `@cert-authority` lines skipped.
    pub cert_authority_count: usize,
    /// Count of hashed (`|1|...`) hostnames skipped.
    pub hashed_count: usize,
    /// Count of wildcard/negated host patterns skipped.
    pub pattern_count: usize,
    /// Count of malformed lines/entries skipped.
    pub malformed_count: usize,
}

/// One entry in an OpenSSH `known_hosts` file that conflicted with an already-trusted key
/// for the same `(host, port, algorithm)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostImportConflict {
    /// One-based source line.
    pub line: usize,
    /// Host name or IP address.
    pub host: String,
    /// SSH port.
    pub port: u16,
    /// Key algorithm.
    pub algorithm: String,
    /// Fingerprint already trusted locally.
    pub existing_fingerprint: String,
    /// Different fingerprint presented in the imported file.
    pub presented_fingerprint: String,
}

/// An OpenSSH file review. Source indices refer to the parsed entries in
/// the report, where a comma-separated line may yield multiple hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostsPreview {
    /// The same counts, parsed material and conflicts a direct import returns.
    pub report: KnownHostsImportReport,
    /// Only identities that would be added to the library.
    pub additions: HostTrust,
    /// Parsed entries for newly trusted identities, in file order.
    pub new_indices: Vec<usize>,
    /// Parsed entries for duplicate identities, in file order.
    pub duplicate_indices: Vec<usize>,
}

/// Result of importing an OpenSSH `known_hosts` file into a [`HostTrust`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownHostsImportReport {
    /// Underlying parse report (including revoked/hashed/malformed counts).
    pub parsed: KnownHostsParseReport,
    /// Newly added trust entries.
    pub imported: usize,
    /// Entries already trusted with the same fingerprint.
    pub already_trusted: usize,
    /// Entries refused because a different fingerprint is already trusted for the same algorithm.
    pub conflicts: Vec<KnownHostImportConflict>,
}

/// Parses an OpenSSH `known_hosts` text, computing SHA-256 fingerprints and safely isolating
/// `@revoked`, `@cert-authority`, hashed (`|1|...`), wildcard, and malformed entries.
#[must_use]
pub fn parse_openssh_known_hosts(text: &str) -> KnownHostsParseReport {
    let mut report = KnownHostsParseReport::default();
    let mut revoked_fingerprints: HashSet<String> = HashSet::new();

    for (index, raw_line) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        let Some(first) = tokens.first().copied() else {
            continue;
        };
        if first.starts_with('@') {
            if first.eq_ignore_ascii_case("@revoked") {
                report.revoked_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::Revoked,
                    reason: format!(
                        "line {line}: @revoked host key entry was isolated and not trusted"
                    ),
                });
                // Record the revoked key fingerprint when parseable so an earlier or later
                // non-marker line in the same file cannot sneak the revoked key through.
                if let (Some(alg), Some(b64)) = (tokens.get(2), tokens.get(3))
                    && let Ok(key) = parse_openssh_host_key(alg, b64)
                {
                    revoked_fingerprints.insert(key.fingerprint);
                }
            } else if first.eq_ignore_ascii_case("@cert-authority") {
                report.cert_authority_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::CertAuthority,
                    reason: format!(
                        "line {line}: @cert-authority entry is not imported as a host key"
                    ),
                });
            } else {
                report.malformed_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::Malformed,
                    reason: format!("line {line}: unrecognized known_hosts marker '{first}'"),
                });
            }
            continue;
        }
        if tokens.len() < 3 {
            report.malformed_count += 1;
            report.skipped.push(KnownHostSkip {
                line,
                kind: KnownHostSkipKind::Malformed,
                reason: format!("line {line}: expected '<hosts> <algorithm> <base64-key>'"),
            });
            continue;
        }
        let hosts_field = tokens[0];
        let algorithm = tokens[1];
        let key_b64 = tokens[2];
        let key = match parse_openssh_host_key(algorithm, key_b64) {
            Ok(key) => key,
            Err(reason) => {
                report.malformed_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::Malformed,
                    reason: format!("line {line}: {reason}"),
                });
                continue;
            }
        };

        for pattern in hosts_field.split(',') {
            if pattern.is_empty() {
                report.malformed_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::Malformed,
                    reason: format!("line {line}: empty host token in host list"),
                });
                continue;
            }
            if pattern.starts_with('|') {
                report.hashed_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::HashedHostname,
                    reason: format!(
                        "line {line}: hashed hostname entry cannot be mapped to a plain host"
                    ),
                });
                continue;
            }
            if pattern.starts_with('!') || pattern.contains('*') || pattern.contains('?') {
                report.pattern_count += 1;
                report.skipped.push(KnownHostSkip {
                    line,
                    kind: KnownHostSkipKind::PatternHostname,
                    reason: format!(
                        "line {line}: wildcard or negated host pattern '{pattern}' was skipped"
                    ),
                });
                continue;
            }
            match parse_known_host_pattern(pattern) {
                Ok((host, port)) => {
                    report.entries.push(ParsedKnownHost {
                        host,
                        port,
                        key: key.clone(),
                        line,
                    });
                }
                Err(reason) => {
                    report.malformed_count += 1;
                    report.skipped.push(KnownHostSkip {
                        line,
                        kind: KnownHostSkipKind::Malformed,
                        reason: format!("line {line}: {reason}"),
                    });
                }
            }
        }
    }

    if !revoked_fingerprints.is_empty() {
        let mut kept = Vec::with_capacity(report.entries.len());
        for entry in report.entries {
            if revoked_fingerprints.contains(&entry.key.fingerprint) {
                report.revoked_count += 1;
                report.skipped.push(KnownHostSkip {
                    line: entry.line,
                    kind: KnownHostSkipKind::Revoked,
                    reason: format!(
                        "line {}: host {}:{} key {} was also marked @revoked and was isolated",
                        entry.line, entry.host, entry.port, entry.key.fingerprint
                    ),
                });
            } else {
                kept.push(entry);
            }
        }
        report.entries = kept;
    }

    report
}

/// Formats a [`HostTrust`] into standard OpenSSH `known_hosts` text.
#[must_use]
pub fn format_openssh_known_hosts(trust: &HostTrust) -> String {
    let mut out = String::new();
    for entry in trust.entries() {
        if entry.port() == 22 {
            out.push_str(entry.host());
        } else {
            out.push('[');
            out.push_str(entry.host());
            out.push_str("]:");
            out.push_str(&entry.port().to_string());
        }
        out.push(' ');
        out.push_str(entry.algorithm());
        out.push(' ');
        out.push_str(entry.public_key());
        out.push('\n');
    }
    out
}

fn parse_openssh_host_key(algorithm: &str, key_b64: &str) -> Result<HostKey, String> {
    let algorithm = algorithm.trim();
    if algorithm.is_empty()
        || !algorithm
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '@' | '_'))
    {
        return Err(format!("invalid SSH key algorithm '{algorithm}'"));
    }
    let blob = STANDARD
        .decode(key_b64.trim())
        .map_err(|_| "public key is not valid base64".to_owned())?;
    if blob.len() < 4 {
        return Err("public key blob is truncated".to_owned());
    }
    let alg_len = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
    if alg_len == 0 || blob.len() <= 4 + alg_len {
        return Err("public key blob has invalid wire framing".to_owned());
    }
    let wire_alg = std::str::from_utf8(&blob[4..4 + alg_len])
        .map_err(|_| "public key blob algorithm header is not UTF-8".to_owned())?;
    if wire_alg != algorithm {
        return Err(format!(
            "public key algorithm header '{wire_alg}' does not match declared algorithm '{algorithm}'"
        ));
    }
    let digest = Sha256::digest(&blob);
    let fingerprint = shellune_core::sha256_fingerprint(&digest)
        .ok_or_else(|| "could not compute SHA-256 fingerprint".to_owned())?;
    HostKey::new(algorithm.to_owned(), fingerprint, key_b64.trim().to_owned())
        .map_err(|error| error.to_string())
}

fn parse_known_host_pattern(pattern: &str) -> Result<(String, u16), String> {
    if let Some(rest) = pattern.strip_prefix('[') {
        let Some((host_raw, port_raw)) = rest.rsplit_once("]:") else {
            return Err(format!("invalid bracketed host:port '{pattern}'"));
        };
        let host = normalize_host(host_raw);
        if host.is_empty() || host.contains(['[', ']']) || host.chars().any(char::is_whitespace) {
            return Err(format!("invalid host name in '{pattern}'"));
        }
        let port = port_raw
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| format!("invalid port '{port_raw}' in '{pattern}'"))?;
        Ok((host, port))
    } else {
        if pattern.contains(['[', ']']) || pattern.chars().any(char::is_whitespace) {
            return Err(format!("invalid host name '{pattern}'"));
        }
        let host = normalize_host(pattern);
        if host.is_empty() {
            return Err("empty host name".to_owned());
        }
        Ok((host, 22))
    }
}

/// A trust file at a known location.
#[derive(Clone, Debug)]
pub struct TrustStore {
    root: PathBuf,
}

impl TrustStore {
    /// A trust file inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A trust file beside the host records in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file itself.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(TRUST_FILE_NAME)
    }

    /// Desktop TLS exceptions are local to the protocol, hostname and port.
    /// Separate files keep simultaneous decisions for different hosts independent.
    fn certificate_name(protocol: &str, host: &str, port: u16) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("{protocol}\0{}\0{port}", host.to_ascii_lowercase()));
        format!("{digest:x}")
    }

    pub fn desktop_certificate(
        &self,
        protocol: &str,
        host: &str,
        port: u16,
    ) -> std::io::Result<Option<String>> {
        let path = self
            .root
            .join("desktop-certificates")
            .join(Self::certificate_name(protocol, host, port));
        match std::fs::read_to_string(path) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn remember_desktop_certificate(
        &self,
        protocol: &str,
        host: &str,
        port: u16,
        fingerprint: &str,
    ) -> Result<(), StorageError> {
        write_atomic_file(
            &self.root.join("desktop-certificates"),
            &Self::certificate_name(protocol, host, port),
            fingerprint.as_bytes(),
        )
    }

    /// Reads the accepted identities.
    ///
    /// A missing file is the first run and yields an empty library, because an empty
    /// list is a real answer: no identity has been accepted yet.
    ///
    /// # Errors
    ///
    /// Returns the read failure when the file exists but cannot be read, the
    /// corruption when it is not a document this build understands, and the
    /// unsupported-version failure when a newer build wrote it.
    pub fn load(&self) -> Result<HostTrust, StorageError> {
        let path = self.path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HostTrust::default());
            }
            Err(error) => {
                return Err(StorageError::Read {
                    path,
                    reason: error.to_string(),
                });
            }
        };

        #[derive(Deserialize)]
        struct VersionProbe {
            version: u32,
        }

        let probe: VersionProbe =
            serde_json::from_str(&text).map_err(|error| StorageError::Corrupt {
                path: path.clone(),
                reason: error.to_string(),
            })?;
        if probe.version > TRUST_FORMAT_VERSION {
            return Err(StorageError::UnsupportedVersion {
                path,
                found: probe.version,
                supported: TRUST_FORMAT_VERSION,
            });
        }
        if probe.version == 0 {
            return Err(StorageError::Corrupt {
                path,
                reason: "format version 0 was never written by Shellune".to_owned(),
            });
        }

        let trust: HostTrust =
            serde_json::from_str(&text).map_err(|error| StorageError::Corrupt {
                path: path.clone(),
                reason: error.to_string(),
            })?;
        trust
            .validate()
            .map_err(|reason| StorageError::Corrupt { path, reason })?;
        Ok(trust)
    }

    /// Writes the accepted identities atomically.
    ///
    /// # Errors
    ///
    /// Returns the directory, write or replace failure, keeping the previous file
    /// untouched; a trust decision that could not be written is never reported as
    /// saved.
    pub fn save(&self, trust: &HostTrust) -> Result<(), StorageError> {
        trust.validate().map_err(|reason| StorageError::Corrupt {
            path: self.path(),
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(trust).map_err(|error| StorageError::Encode {
            reason: error.to_string(),
        })?;
        write_atomic_file(&self.root, TRUST_FILE_NAME, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch_root() -> PathBuf {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "shellune-trust-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(unique)
    }

    fn key(algorithm: &str, byte: u8) -> HostKey {
        let fingerprint = shellune_core::sha256_fingerprint(&[byte; 32]).expect("a digest");
        HostKey::new(algorithm, fingerprint, format!("public-key-{byte}"))
            .expect("a valid identity")
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn remembered_certificates_are_scoped_to_protocol_host_and_port() {
        let root = scratch_root();
        let store = TrustStore::at(&root);
        store
            .remember_desktop_certificate("RDP", "Desk", 3389, "first")
            .unwrap();
        let reopened = TrustStore::at(&root);
        assert_eq!(
            reopened
                .desktop_certificate("RDP", "desk", 3389)
                .unwrap()
                .as_deref(),
            Some("first")
        );
        for (protocol, host, port) in [
            ("VNC", "desk", 3389),
            ("RDP", "desk", 3390),
            ("RDP", "other", 3389),
        ] {
            assert_eq!(
                reopened.desktop_certificate(protocol, host, port).unwrap(),
                None
            );
        }
        reopened
            .remember_desktop_certificate("RDP", "desk", 3389, "replacement")
            .unwrap();
        assert_eq!(
            store
                .desktop_certificate("RDP", "desk", 3389)
                .unwrap()
                .as_deref(),
            Some("replacement")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unknown_identity_becomes_trusted_only_when_it_is_accepted() {
        let presented = key("ssh-ed25519", 1);
        let mut trust = HostTrust::new();

        assert_eq!(
            trust.verdict("web.example.org", 22, &presented),
            TrustVerdict::Unknown
        );
        assert!(trust.is_empty());

        trust
            .accept("web.example.org", 22, &presented, 1_700_000_000)
            .expect("the user accepted the identity");
        assert_eq!(
            trust.verdict("web.example.org", 22, &presented),
            TrustVerdict::Trusted
        );
        let entry = trust
            .entry("web.example.org", 22)
            .expect("the record is there");
        assert_eq!(entry.algorithm(), "ssh-ed25519");
        assert_eq!(entry.fingerprint(), presented.fingerprint);
        assert_eq!(entry.accepted_unix(), 1_700_000_000);
    }

    #[test]
    fn a_changed_identity_is_reported_and_never_overwrites_the_stored_one() {
        let accepted = key("ssh-ed25519", 1);
        let presented = key("ssh-ed25519", 2);
        let mut trust = HostTrust::new();
        trust
            .accept("web.example.org", 22, &accepted, 1)
            .expect("accepted");

        assert!(matches!(
            trust.verdict("web.example.org", 22, &presented),
            TrustVerdict::Changed { ref expected }
                if expected.algorithm() == "ssh-ed25519"
                    && expected.fingerprint() == accepted.fingerprint
        ));
        let error = trust
            .accept("web.example.org", 22, &presented, 2)
            .expect_err("a different identity must not be stored over the accepted one");
        assert!(matches!(error, TrustError::IdentityChanged { .. }));
        assert!(
            error.to_string().contains(&accepted.fingerprint),
            "the reason names the fingerprint that is trusted: {error}"
        );

        let entry = trust.entry("web.example.org", 22).expect("still stored");
        assert_eq!(
            entry.fingerprint(),
            accepted.fingerprint,
            "the old record survives the refused replacement"
        );
        assert_eq!(entry.accepted_unix(), 1, "and keeps its acceptance time");
    }

    #[test]
    fn a_second_host_on_the_same_machine_is_its_own_identity() {
        let first = key("ssh-ed25519", 3);
        let second = key("ssh-ed25519", 4);
        let mut trust = HostTrust::new();
        trust.accept("10.0.0.7", 22, &first, 1).expect("accepted");
        assert_eq!(
            trust.verdict("10.0.0.7", 2222, &second),
            TrustVerdict::Unknown,
            "another port is another trust decision"
        );
        trust
            .accept("10.0.0.7", 2222, &second, 2)
            .expect("accepted");
        assert_eq!(trust.entries().len(), 2);
    }

    #[test]
    fn host_names_are_compared_without_case_or_surrounding_space() {
        let presented = key("ssh-ed25519", 5);
        let mut trust = HostTrust::new();
        trust
            .accept("  Web.Example.ORG  ", 22, &presented, 1)
            .expect("accepted");
        assert_eq!(
            trust.verdict("web.example.org", 22, &presented),
            TrustVerdict::Trusted
        );
        assert!(trust.forget("WEB.EXAMPLE.ORG", 22));
        assert!(!trust.forget("web.example.org", 22));
        assert!(trust.is_empty());
    }

    #[test]
    fn accepting_the_same_identity_twice_keeps_the_first_decision() {
        let presented = key("ssh-ed25519", 6);
        let mut trust = HostTrust::new();
        trust.accept("web", 22, &presented, 10).expect("accepted");
        trust
            .accept("web", 22, &presented, 20)
            .expect("accepting the same identity again is not a conflict");
        let entry = trust.entry("web", 22).expect("stored");
        assert_eq!(entry.accepted_unix(), 10);
        assert_eq!(trust.entries().len(), 1);
    }

    #[test]
    fn an_identity_that_cannot_be_compared_is_refused() {
        assert!(HostKey::new("", "SHA256:abc", "key").is_err());
        assert!(HostKey::new("ssh-ed25519", "MD5:aa:bb", "key").is_err());
        assert!(HostKey::new("ssh-ed25519", "SHA256:short", "key").is_err());
        assert!(HostKey::new("ssh-ed25519", "SHA256:abc", "  ").is_err());

        let mut trust = HostTrust::new();
        let valid = key("ssh-ed25519", 7);
        assert!(matches!(
            trust.accept("  ", 22, &valid, 0),
            Err(TrustError::Invalid { .. })
        ));
        assert!(matches!(
            trust.accept("web", 0, &valid, 0),
            Err(TrustError::Invalid { .. })
        ));
    }

    #[test]
    fn a_saved_file_round_trips_and_holds_no_credential_field() {
        let root = scratch_root();
        let store = TrustStore::at(&root);
        let presented = key("ssh-ed25519", 8);
        let mut trust = HostTrust::new();
        trust
            .accept("web.example.org", 22, &presented, 1_700_000_000)
            .expect("accepted");
        store.save(&trust).expect("the trust file is written");

        let reloaded = store.load().expect("the trust file is read");
        assert_eq!(reloaded, trust);
        assert!(store.path().exists());

        let text = std::fs::read_to_string(store.path()).expect("readable");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let mut keys: Vec<&str> = value["entries"][0]
            .as_object()
            .expect("an entry is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "accepted_unix",
                "algorithm",
                "fingerprint",
                "host",
                "port",
                "public_key"
            ],
            "a trust record may not grow a field that could hold a secret"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_first_run_reads_as_an_empty_library() {
        let root = scratch_root();
        let trust = TrustStore::at(&root)
            .load()
            .expect("a missing file is a first run");
        assert!(trust.is_empty());
        assert_eq!(trust.version(), TRUST_BASE_FORMAT_VERSION);
    }

    #[test]
    fn a_damaged_or_newer_file_is_named_as_such() {
        let root = scratch_root();
        let store = TrustStore::at(&root);
        std::fs::create_dir_all(&root).expect("directory");

        std::fs::write(store.path(), "{ not json").expect("write");
        assert!(matches!(store.load(), Err(StorageError::Corrupt { .. })));

        std::fs::write(store.path(), r#"{"version":0,"entries":[]}"#).expect("write");
        assert!(matches!(store.load(), Err(StorageError::Corrupt { .. })));

        std::fs::write(store.path(), r#"{"version":999,"entries":[]}"#).expect("write");
        match store.load() {
            Err(StorageError::UnsupportedVersion {
                found, supported, ..
            }) => {
                assert_eq!(found, 999);
                assert_eq!(supported, TRUST_FORMAT_VERSION);
            }
            other => panic!("a newer file must be named as newer, got {other:?}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_file_with_two_records_for_one_identity_is_rejected() {
        let root = scratch_root();
        let store = TrustStore::at(&root);
        std::fs::create_dir_all(&root).expect("directory");
        let presented = key("ssh-ed25519", 9);
        let document = format!(
            r#"{{"version":1,"entries":[
                {{"host":"web","port":22,"algorithm":"ssh-ed25519","fingerprint":"{}","public_key":"a","accepted_unix":1}},
                {{"host":"web","port":22,"algorithm":"ssh-ed25519","fingerprint":"{}","public_key":"a","accepted_unix":2}}
            ]}}"#,
            presented.fingerprint, presented.fingerprint
        );
        std::fs::write(store.path(), document).expect("write");
        assert!(matches!(store.load(), Err(StorageError::Corrupt { .. })));
        std::fs::remove_dir_all(&root).ok();
    }

    fn wire_public_key(algorithm: &str, payload: &[u8]) -> (String, String) {
        let mut blob = Vec::new();
        blob.extend_from_slice(&(algorithm.len() as u32).to_be_bytes());
        blob.extend_from_slice(algorithm.as_bytes());
        blob.extend_from_slice(payload);
        let b64 = STANDARD.encode(&blob);
        let digest = Sha256::digest(&blob);
        let fp = shellune_core::sha256_fingerprint(&digest).expect("sha256");
        (b64, fp)
    }

    #[test]
    fn multi_algorithm_trust_uses_dynamic_v1_v2_and_four_state_verdict() {
        let root = scratch_root();
        let store = TrustStore::at(&root);
        let rsa = key("ssh-rsa", 10);
        let ed = key("ssh-ed25519", 11);
        let ed_tampered = key("ssh-ed25519", 12);

        let mut trust = HostTrust::new();
        trust.accept("web.example.org", 22, &rsa, 100).expect("rsa");
        assert_eq!(trust.effective_version(), TRUST_BASE_FORMAT_VERSION);
        store.save(&trust).expect("saves v1");
        let saved_v1 = std::fs::read_to_string(store.path()).expect("read");
        assert!(saved_v1.contains("\"version\": 1"), "{saved_v1}");

        // Presenting a new algorithm for the same host/port yields AdditionalAlgorithm, not Changed.
        match trust.verdict("web.example.org", 22, &ed) {
            TrustVerdict::AdditionalAlgorithm { existing } => {
                assert_eq!(existing.len(), 1);
                assert_eq!(existing[0].algorithm(), "ssh-rsa");
            }
            other => panic!("expected AdditionalAlgorithm, got {other:?}"),
        }

        // Accepting the second algorithm upgrades serialization dynamically to v2.
        trust.accept("web.example.org", 22, &ed, 200).expect("ed");
        assert_eq!(trust.effective_version(), TRUST_FORMAT_VERSION);
        assert_eq!(trust.entries_for("web.example.org", 22).len(), 2);
        assert_eq!(
            trust.verdict("web.example.org", 22, &rsa),
            TrustVerdict::Trusted
        );
        assert_eq!(
            trust.verdict("web.example.org", 22, &ed),
            TrustVerdict::Trusted
        );
        // Same-algorithm tamper is still strictly Changed.
        assert!(matches!(
            trust.verdict("web.example.org", 22, &ed_tampered),
            TrustVerdict::Changed { ref expected } if expected.fingerprint() == ed.fingerprint
        ));
        assert!(matches!(
            trust.accept("web.example.org", 22, &ed_tampered, 300),
            Err(TrustError::IdentityChanged { .. })
        ));

        store.save(&trust).expect("saves v2");
        let saved_v2 = std::fs::read_to_string(store.path()).expect("read");
        assert!(saved_v2.contains("\"version\": 2"), "{saved_v2}");
        let reloaded = store.load().expect("reloads v2");
        assert_eq!(reloaded, trust);

        // Removing one algorithm drops back to dynamic v1 cleanly.
        assert!(trust.forget_algorithm("web.example.org", 22, "ssh-rsa"));
        assert_eq!(trust.effective_version(), TRUST_BASE_FORMAT_VERSION);
        assert_eq!(trust.entries_for("web.example.org", 22).len(), 1);
        store.save(&trust).expect("saves v1 again");
        let saved_back_v1 = std::fs::read_to_string(store.path()).expect("read");
        assert!(saved_back_v1.contains("\"version\": 1"), "{saved_back_v1}");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_reviewed_group_is_exact_and_preserves_other_algorithms() {
        let mut local = HostTrust::new();
        local
            .accept("web", 22, &key("ssh-ed25519", 1), 100)
            .unwrap();
        local.accept("web", 22, &key("ssh-rsa", 2), 101).unwrap();
        local.accept("db", 22, &key("ssh-ed25519", 3), 102).unwrap();
        let mut vault = HostTrust::new();
        vault
            .accept("web", 22, &key("ssh-ed25519", 4), 103)
            .unwrap();
        let mut effective = local.with_authority(&vault);
        assert_eq!(effective.entries().len(), 3);
        assert_eq!(
            effective.entry_for("web", 22, "ssh-ed25519"),
            vault.entry("web", 22)
        );
        assert_eq!(effective.version(), TRUST_FORMAT_VERSION);
        let before = effective.clone();
        assert!(!effective.forget_reviewed([&local.entries()[0], &local.entries()[2]]));
        assert_eq!(effective, before);
        assert!(!effective.forget_reviewed([&local.entries()[0], &vault.entries()[0]]));
        assert_eq!(effective, before);
        assert!(effective.forget_reviewed([&vault.entries()[0], &local.entries()[2]]));
        assert_eq!(effective.entries(), &local.entries()[1..2]);
        assert_eq!(effective.version(), TRUST_BASE_FORMAT_VERSION);
        assert_eq!(vault.merge_missing_from(&local), 2);
        assert_eq!(vault.merge_missing_from(&local), 0);
        assert_eq!(
            vault.entry("web", 22),
            before.entry_for("web", 22, "ssh-ed25519")
        );
        assert!(vault.validate().is_ok());
    }

    #[test]
    fn importing_a_large_list_keeps_the_first_line_on_an_in_file_conflict() {
        let (first, fingerprint) = wire_public_key("ssh-ed25519", &[7; 32]);
        let (other, _) = wire_public_key("ssh-ed25519", &[9; 32]);
        let text = (0..2048)
            .map(|n| format!("web-{n} ssh-ed25519 {first}\n"))
            .collect::<String>();
        let mut trust = HostTrust::new();
        let mixed = format!("{text}WEB-1 ssh-ed25519 {first}\nweb-1 ssh-ed25519 {other}");
        let preview = trust.preview_openssh_known_hosts(&mixed, 11);
        assert!(trust.is_empty());
        assert_eq!(preview.new_indices.len(), 2048);
        assert_eq!(preview.duplicate_indices, [2048]);
        let result = trust.import_openssh_known_hosts(&mixed, 11);
        assert_eq!(preview.report, result);
        assert_eq!(preview.additions, trust);
        assert!(trust.covers_addresses(&preview.additions));
        assert_eq!(result.imported, 2048);
        assert_eq!(result.already_trusted, 1);
        assert_eq!(result.conflicts.len(), 1);
        assert_eq!(result.conflicts[0].line, 2050);
        assert_eq!(trust.entry("web-1", 22).unwrap().fingerprint(), fingerprint);
        assert_eq!(
            trust.import_openssh_known_hosts(&text, 22).already_trusted,
            2048
        );
        assert_eq!(trust.entry("web-1", 22).unwrap().accepted_unix(), 11);
        assert!(trust.validate().is_ok());
    }

    #[test]
    fn openssh_known_hosts_round_trips_and_isolates_revoked_hashed_and_malformed() {
        let (ed_b64, ed_fp) = wire_public_key("ssh-ed25519", &[1_u8; 32]);
        let (rsa_b64, rsa_fp) = wire_public_key("ssh-rsa", &[2_u8; 64]);
        let (revoked_b64, _) = wire_public_key("ssh-ed25519", &[9_u8; 32]);

        let text = format!(
            "\
# comment line

web.example.org,192.0.2.10 ssh-ed25519 {ed_b64} prod@host
[web.example.org]:2222 ssh-rsa {rsa_b64}
[2001:db8::1]:2200 ssh-ed25519 {ed_b64}
@revoked bad.example.org ssh-ed25519 {revoked_b64}
sneaky.example.org ssh-ed25519 {revoked_b64}
@cert-authority *.corp.example ssh-ed25519 {ed_b64}
|1|abc123=|def456= ssh-ed25519 {ed_b64}
*.wildcard.example ssh-ed25519 {ed_b64}
broken-line-only-two-tokens ssh-ed25519
badhost ssh-ed25519 not-valid-base64!!!
[badport]:0 ssh-ed25519 {ed_b64}
mismatch.example ssh-rsa {ed_b64}
"
        );

        let report = parse_openssh_known_hosts(&text);
        assert_eq!(report.entries.len(), 4);
        assert_eq!(
            report.revoked_count, 2,
            "both @revoked and sneaky reuse are isolated"
        );
        assert_eq!(report.cert_authority_count, 1);
        assert_eq!(report.hashed_count, 1);
        assert_eq!(report.pattern_count, 1);
        assert_eq!(report.malformed_count, 4);
        assert!(
            !report
                .entries
                .iter()
                .any(|entry| entry.host == "sneaky.example.org" || entry.host == "bad.example.org"),
            "revoked keys must never be imported"
        );

        let mut trust = HostTrust::new();
        let imported = trust.import_openssh_known_hosts(&text, 1_700_000_000);
        assert_eq!(imported.imported, 4);
        assert_eq!(imported.already_trusted, 0);
        assert!(imported.conflicts.is_empty());

        assert_eq!(
            trust
                .entry_for("web.example.org", 22, "ssh-ed25519")
                .expect("web 22")
                .fingerprint(),
            ed_fp
        );
        assert_eq!(
            trust
                .entry_for("192.0.2.10", 22, "ssh-ed25519")
                .expect("ip 22")
                .fingerprint(),
            ed_fp
        );
        assert_eq!(
            trust
                .entry_for("web.example.org", 2222, "ssh-rsa")
                .expect("web 2222")
                .fingerprint(),
            rsa_fp
        );
        assert_eq!(
            trust
                .entry_for("2001:db8::1", 2200, "ssh-ed25519")
                .expect("ipv6 2200")
                .fingerprint(),
            ed_fp
        );

        // Export and re-parse round-trips every entry cleanly.
        let exported = format_openssh_known_hosts(&trust);
        assert!(
            exported.contains("[web.example.org]:2222 ssh-rsa "),
            "{exported}"
        );
        assert!(
            exported.contains("[2001:db8::1]:2200 ssh-ed25519 "),
            "{exported}"
        );
        let reparsed = parse_openssh_known_hosts(&exported);
        assert_eq!(reparsed.entries.len(), 4);
        assert_eq!(reparsed.malformed_count, 0);
        assert_eq!(reparsed.revoked_count, 0);

        // Importing a conflicting key for the same (host, port, algorithm) never overwrites.
        let (other_ed_b64, other_ed_fp) = wire_public_key("ssh-ed25519", &[7_u8; 32]);
        let conflict_line = format!("web.example.org ssh-ed25519 {other_ed_b64}\n");
        let conflict_report = trust.import_openssh_known_hosts(&conflict_line, 1_700_000_001);
        assert_eq!(conflict_report.imported, 0);
        assert_eq!(conflict_report.conflicts.len(), 1);
        assert_eq!(conflict_report.conflicts[0].existing_fingerprint, ed_fp);
        assert_eq!(
            conflict_report.conflicts[0].presented_fingerprint,
            other_ed_fp
        );
        assert_eq!(
            trust
                .entry_for("web.example.org", 22, "ssh-ed25519")
                .expect("unchanged")
                .fingerprint(),
            ed_fp
        );
    }
}
