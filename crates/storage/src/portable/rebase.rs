//! Edits made while another writer replaced the data files (R8, R10).
//!
//! A sync pull or a backup import writes the data files on a background thread, and
//! the window reads them again afterwards. An edit the window makes in between must
//! neither be written over the files the other writer just put there (that would
//! silently drop the records that arrived) nor be thrown away. So the window holds
//! such edits back, and once the other writer is done they are *rebased*: each
//! document the window changed is merged three ways —
//!
//! * `base`: the files as they were when the other writer started,
//! * `ours`: what the window holds now (`base` plus its edits),
//! * `theirs`: the files as the other writer left them —
//!
//! keeping every change of either side. Records are matched by their `id`; when both
//! sides changed the same field of the same record, the window's edit (the newer
//! intent) wins. A document whose combination would not be a valid file keeps the
//! other writer's version, and is reported, so nothing invalid is ever written and
//! nothing that arrived is overwritten.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use shellune_core::{GroupBook, GroupPath};

use super::{LocalData, LocalState, PortableError};
use crate::ai_providers::AiProviderStore;
use crate::forwarding::ForwardStore;
use crate::group::GroupStore;
use crate::notes::NoteStore;
use crate::preferences::PreferencesStore;
use crate::snippets::SnippetStore;
use crate::store::HostStore;
use crate::trust::TrustStore;

/// The documents the window changed while the files were being replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Touched {
    /// `hosts.json`: hosts, other connections, recents, favourites.
    pub hosts: bool,
    /// `groups.json`.
    pub groups: bool,
    /// `forwards.json`.
    pub forwards: bool,
    /// `snippets.json`.
    pub snippets: bool,
    /// `known_hosts.json`.
    pub known_hosts: bool,
    /// `preferences.json`.
    pub preferences: bool,
    /// `notes.json`.
    pub notes: bool,
    /// `ai_providers.json`.
    pub ai_providers: bool,
}

impl Touched {
    /// Whether any document was changed.
    #[must_use]
    pub fn any(self) -> bool {
        self.hosts
            || self.groups
            || self.forwards
            || self.snippets
            || self.known_hosts
            || self.preferences
            || self.notes
            || self.ai_providers
    }
}

/// What rebasing did.
#[derive(Clone, Debug)]
pub struct Rebased {
    /// The data as it is on disk afterwards.
    pub state: LocalState,
    /// Whether any file was written.
    pub written: bool,
    /// The documents whose edits could not be combined with the files on disk
    /// (named as [`LocalData::load`] names them). Their files were left as the
    /// other writer wrote them.
    pub dropped: Vec<&'static str>,
}

/// Names of the documents, as the load errors name them.
const HOSTS: &str = "saved hosts";
const GROUPS: &str = "host groups";
const FORWARDS: &str = "forwarding rules";
const SNIPPETS: &str = "saved commands";
const TRUST: &str = "trusted server identities";
const PREFERENCES: &str = "preferences";
const NOTES: &str = "runbook notes";
const AI_PROVIDERS: &str = "AI providers";

impl LocalData {
    /// Re-applies the edits in `ours` (made since `base` was read) to the files as
    /// they are now, and writes every document that changed.
    ///
    /// Only the documents in `touched` are considered; the others are left as they
    /// are on disk.
    ///
    /// # Errors
    ///
    /// Returns [`PortableError::Local`] when the files cannot be read, and
    /// [`PortableError::Write`] when one could not be written (the documents written
    /// before it stay written; each write is atomic).
    pub fn rebase(
        &self,
        base: &LocalState,
        ours: &LocalState,
        touched: Touched,
    ) -> Result<Rebased, PortableError> {
        let theirs = self.load()?;
        let (state, dropped) = rebase_state(base, ours, &theirs, touched);
        let root = self.root();
        let mut written = false;
        let failed =
            |path: std::path::PathBuf, error: &dyn std::fmt::Display| PortableError::Write {
                path,
                reason: error.to_string(),
            };
        if state.hosts != theirs.hosts {
            let store = HostStore::at(root);
            store
                .save(&state.hosts)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.groups != theirs.groups {
            let store = GroupStore::at(root);
            store
                .save(&state.groups)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.forwards != theirs.forwards {
            let store = ForwardStore::at(root);
            store
                .save(&state.forwards)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.snippets != theirs.snippets {
            let store = SnippetStore::at(root);
            store
                .save(&state.snippets)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.known_hosts != theirs.known_hosts {
            let store = TrustStore::at(root);
            store
                .save(&state.known_hosts)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.preferences != theirs.preferences {
            let store = PreferencesStore::at(root);
            store
                .save(&state.preferences)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.notes != theirs.notes {
            let store = NoteStore::at(root);
            store
                .save(&state.notes)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        if state.ai_providers != theirs.ai_providers {
            let store = AiProviderStore::at(root);
            store
                .save(&state.ai_providers)
                .map_err(|error| failed(store.path(), &error))?;
            written = true;
        }
        Ok(Rebased {
            state,
            written,
            dropped,
        })
    }
}

/// Merges the touched documents of `ours` onto `theirs`; returns the result and the
/// documents whose edits had to be dropped.
#[must_use]
pub fn rebase_state(
    base: &LocalState,
    ours: &LocalState,
    theirs: &LocalState,
    touched: Touched,
) -> (LocalState, Vec<&'static str>) {
    let mut dropped = Vec::new();
    let mut state = theirs.clone();
    if touched.hosts {
        let merged = rebase_document(
            &base.hosts,
            &ours.hosts,
            &theirs.hosts,
            repair_hosts,
            crate::book::HostBook::ensure_valid,
        );
        take(HOSTS, merged, &mut state.hosts, &mut dropped);
    }
    if touched.groups {
        let merged = rebase_document(
            &base.groups,
            &ours.groups,
            &theirs.groups,
            repair_groups,
            GroupBook::validate,
        );
        take(GROUPS, merged, &mut state.groups, &mut dropped);
    }
    if touched.forwards {
        let merged = rebase_document(
            &base.forwards,
            &ours.forwards,
            &theirs.forwards,
            |_| {},
            shellune_core::ForwardBook::validate,
        );
        take(FORWARDS, merged, &mut state.forwards, &mut dropped);
    }
    if touched.snippets {
        let merged = rebase_document(
            &base.snippets,
            &ours.snippets,
            &theirs.snippets,
            |_| {},
            shellune_core::SnippetBook::validate,
        );
        take(SNIPPETS, merged, &mut state.snippets, &mut dropped);
    }
    if touched.known_hosts {
        let merged = rebase_document(
            &base.known_hosts,
            &ours.known_hosts,
            &theirs.known_hosts,
            repair_known_hosts_version,
            crate::trust::HostTrust::validate,
        );
        take(TRUST, merged, &mut state.known_hosts, &mut dropped);
    }
    if touched.preferences {
        let merged = rebase_document(
            &base.preferences,
            &ours.preferences,
            &theirs.preferences,
            |_| {},
            |_| Ok(()),
        );
        take(PREFERENCES, merged, &mut state.preferences, &mut dropped);
    }
    if touched.notes {
        let merged = rebase_document_with(
            &base.notes,
            &ours.notes,
            &theirs.notes,
            normalize_note_tags,
            repair_note_timestamps,
            shellune_core::NoteBook::validate,
        );
        take(NOTES, merged, &mut state.notes, &mut dropped);
    }
    if touched.ai_providers {
        let merged = rebase_document_with(
            &base.ai_providers,
            &ours.ai_providers,
            &theirs.ai_providers,
            normalize_ai_providers,
            |merged, ours, theirs| repair_ai_providers(merged, &[ours, theirs]),
            shellune_core::AiProviderBook::validate,
        );
        take(AI_PROVIDERS, merged, &mut state.ai_providers, &mut dropped);
    }
    (state, dropped)
}

/// Puts a merged document in place, or names the document whose edits were dropped.
fn take<T>(label: &'static str, merged: Option<T>, slot: &mut T, dropped: &mut Vec<&'static str>) {
    match merged {
        Some(value) => *slot = value,
        None => dropped.push(label),
    }
}

/// Merges one document three ways; `None` when the result is not a valid document.
fn rebase_document<T>(
    base: &T,
    ours: &T,
    theirs: &T,
    repair: impl FnOnce(&mut Value),
    check: impl FnOnce(&T) -> Result<(), String>,
) -> Option<T>
where
    T: Serialize + DeserializeOwned + PartialEq + Clone,
{
    rebase_document_with(
        base,
        ours,
        theirs,
        |_| {},
        |merged, _, _| repair(merged),
        check,
    )
}

/// Three-way merge with optional pre-merge normalization and source-aware post-merge repair.
fn rebase_document_with<T>(
    base: &T,
    ours: &T,
    theirs: &T,
    normalize: impl Fn(&mut Value),
    repair: impl FnOnce(&mut Value, &Value, &Value),
    check: impl FnOnce(&T) -> Result<(), String>,
) -> Option<T>
where
    T: Serialize + DeserializeOwned + PartialEq + Clone,
{
    if ours == base {
        return Some(theirs.clone());
    }
    if theirs == base || ours == theirs {
        return Some(ours.clone());
    }
    let mut base = serde_json::to_value(base).ok()?;
    let mut ours = serde_json::to_value(ours).ok()?;
    let mut theirs = serde_json::to_value(theirs).ok()?;
    normalize(&mut base);
    normalize(&mut ours);
    normalize(&mut theirs);
    let mut merged = merge(Some(&base), Some(&ours), Some(&theirs))?;
    repair(&mut merged, &ours, &theirs);
    let document: T = serde_json::from_value(merged).ok()?;
    check(&document).ok()?;
    Some(document)
}

/// The three-way merge of one JSON value. `None` is "absent".
///
/// A side that did not change takes the other side; objects merge field by field;
/// arrays of records with an `id` merge record by record, other arrays as sets; two
/// different changes to one scalar keep ours.
fn merge(base: Option<&Value>, ours: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if ours == base {
        return theirs.cloned();
    }
    if theirs == base || ours == theirs {
        return ours.cloned();
    }
    match (ours, theirs) {
        (Some(Value::Object(ours_map)), Some(Value::Object(theirs_map))) => {
            if is_tagged_enum_mismatch(ours_map, theirs_map) {
                return ours.cloned();
            }
            let base = match base {
                Some(Value::Object(base)) => Some(base),
                _ => None,
            };
            let mut out = Map::new();
            let keys = theirs_map
                .keys()
                .chain(ours_map.keys().filter(|key| !theirs_map.contains_key(*key)));
            for key in keys {
                let merged = merge(
                    base.and_then(|base| base.get(key)),
                    ours_map.get(key),
                    theirs_map.get(key),
                );
                if let Some(value) = merged {
                    out.insert(key.clone(), value);
                }
            }
            Some(Value::Object(out))
        }
        (Some(Value::Array(ours)), Some(Value::Array(theirs))) => {
            let base = match base {
                Some(Value::Array(base)) => base.as_slice(),
                _ => &[],
            };
            Some(Value::Array(merge_arrays(base, ours, theirs)))
        }
        _ => ours.cloned(),
    }
}

/// The `id` of a record, when it has a plain one (or `host_id` for `AiHostRule`).
fn record_id(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    if let Some(id) = object.get("id") {
        return (id.is_string() || id.is_number()).then(|| id.to_string());
    }
    if object.contains_key("prompt")
        && let Some(host_id) = object.get("host_id")
        && host_id.is_string()
    {
        return Some(host_id.to_string());
    }
    None
}

/// The ids of a list of records, when every item has one and no two share it.
fn record_ids(list: &[Value]) -> Option<Vec<String>> {
    let ids: Vec<String> = list.iter().map(record_id).collect::<Option<_>>()?;
    let unique: HashSet<&String> = ids.iter().collect();
    (unique.len() == ids.len()).then_some(ids)
}

fn merge_arrays(base: &[Value], ours: &[Value], theirs: &[Value]) -> Vec<Value> {
    if let (Some(base_ids), Some(our_ids), Some(their_ids)) =
        (record_ids(base), record_ids(ours), record_ids(theirs))
    {
        let base: HashMap<String, &Value> = base_ids.into_iter().zip(base).collect();
        let ours_by_id: HashMap<&String, &Value> = our_ids.iter().zip(ours).collect();
        let mut out = Vec::with_capacity(theirs.len().max(ours.len()));
        let mut seen = HashSet::new();
        for (id, their) in their_ids.iter().zip(theirs) {
            seen.insert(id.clone());
            let ours = ours_by_id.get(id).copied();
            if let Some(value) = merge(base.get(id).copied(), ours, Some(their)) {
                out.push(value);
            }
        }
        for (id, our) in our_ids.iter().zip(ours) {
            if seen.contains(id) {
                continue;
            }
            if let Some(value) = merge(base.get(id).copied(), Some(our), None) {
                out.push(value);
            }
        }
        return out;
    }
    // A set: what theirs holds, minus what ours removed, plus what ours added.
    let mut out: Vec<Value> = theirs
        .iter()
        .filter(|item| !(base.contains(item) && !ours.contains(item)))
        .cloned()
        .collect();
    for item in ours {
        if !base.contains(item) && !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// Keeps a merged host book consistent: a recent connection or a favourite of a
/// record that is gone is dropped, a host has one recent record (the newest), and
/// recents are newest first.
pub(super) fn repair_hosts(book: &mut Value) {
    let Some(book) = book.as_object_mut() else {
        return;
    };
    let mut ids = HashSet::new();
    for list in ["hosts", "connections"] {
        if let Some(Value::Array(records)) = book.get(list) {
            ids.extend(records.iter().filter_map(record_id));
        }
    }
    if let Some(Value::Array(recents)) = book.get_mut("recents") {
        let when = |recent: &Value| {
            recent
                .get("last_connected_unix")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        };
        let host = |recent: &Value| recent.get("host").map(Value::to_string);
        let mut newest: HashMap<String, Value> = HashMap::new();
        for recent in recents.drain(..) {
            let Some(id) = host(&recent).filter(|id| ids.contains(id)) else {
                continue;
            };
            match newest.get(&id) {
                Some(kept) if when(kept) >= when(&recent) => {}
                _ => {
                    newest.insert(id, recent);
                }
            }
        }
        let mut kept: Vec<Value> = newest.into_values().collect();
        kept.sort_by(|a, b| when(b).cmp(&when(a)).then_with(|| host(a).cmp(&host(b))));
        *recents = kept;
    }
    if let Some(Value::Array(favorites)) = book.get_mut("favorites") {
        let mut marked = HashSet::new();
        favorites.retain(|favorite| {
            let id = favorite.to_string();
            ids.contains(&id) && marked.insert(id)
        });
    }
}

/// Deduplicates identical `(host, port, algorithm, fingerprint, public_key)` entries
/// (keeping the earliest `accepted_unix`) and sets `known_hosts.version` to the dynamic
/// minimum format version (2 when any `(host, port)` holds multiple algorithms, else 1).
///
/// Entries with differing fingerprints for the same `(host, port, algorithm)` are never
/// merged silently here so `HostTrust::validate` catches and rejects conflicting keys.
pub(super) fn repair_known_hosts_version(known_hosts: &mut Value) {
    let Some(map) = known_hosts.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(entries)) = map.get_mut("entries") {
        let mut deduped: Vec<Value> = Vec::with_capacity(entries.len());
        let mut positions: HashMap<(String, u64, String, String, String), usize> = HashMap::new();
        for entry in entries.drain(..) {
            let key = entry.as_object().and_then(|obj| {
                Some((
                    obj.get("host")?.as_str()?.to_owned(),
                    obj.get("port")?.as_u64()?,
                    obj.get("algorithm")?.as_str()?.to_owned(),
                    obj.get("fingerprint")?.as_str()?.to_owned(),
                    obj.get("public_key")?.as_str()?.to_owned(),
                ))
            });
            if let Some(key) = key {
                if let Some(&idx) = positions.get(&key) {
                    if let (Some(existing), Some(incoming)) = (
                        deduped[idx].get("accepted_unix").and_then(Value::as_u64),
                        entry.get("accepted_unix").and_then(Value::as_u64),
                    ) && incoming < existing
                        && let Some(obj) = deduped[idx].as_object_mut()
                    {
                        obj.insert("accepted_unix".to_owned(), Value::from(incoming));
                    }
                    continue;
                }
                positions.insert(key, deduped.len());
            }
            deduped.push(entry);
        }
        *entries = deduped;
    }
    let multi = map
        .get("entries")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            let mut seen: HashSet<(String, u64)> = HashSet::new();
            entries.iter().any(|entry| {
                let Some(obj) = entry.as_object() else {
                    return false;
                };
                let Some(host) = obj.get("host").and_then(Value::as_str) else {
                    return false;
                };
                let Some(port) = obj.get("port").and_then(Value::as_u64) else {
                    return false;
                };
                !seen.insert((host.to_owned(), port))
            })
        });
    let version = if multi {
        crate::trust::TRUST_FORMAT_VERSION
    } else {
        crate::trust::TRUST_BASE_FORMAT_VERSION
    };
    map.insert("version".to_owned(), Value::from(version));
}

/// Keeps a merged group tree drawable: a path whose parent the other side removed
/// gets the parent back, and a path is listed once.
pub(super) fn repair_groups(book: &mut Value) {
    let Some(Value::Array(groups)) = book.get_mut("groups") else {
        return;
    };
    let mut tree = GroupBook::new();
    for path in groups.iter() {
        if let Ok(path) = serde_json::from_value::<GroupPath>(path.clone()) {
            let _ = tree.insert(&path);
        }
    }
    if let Ok(Value::Array(repaired)) = serde_json::to_value(tree.paths()) {
        *groups = repaired;
    }
}

/// Whether two JSON objects carry different string `"kind"` discriminants
/// (internally tagged enums such as `NoteScope`). Such objects must be treated
/// atomically rather than merged field-by-field across incompatible variants.
pub(super) fn is_tagged_enum_mismatch(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
) -> bool {
    matches!(
        (left.get("kind"), right.get("kind")),
        (Some(Value::String(l)), Some(Value::String(r))) if l != r
    )
}

/// Ensures every note and custom template inside a serialized `NoteBook` carries
/// explicit `"tags": []`, `"pinned": false`, and top-level `"templates": []`
/// defaults before three-way merging so removing the last tag or template on one
/// side while adding on the other merges cleanly (including against v0.4.56/v0.6.2
/// documents).
pub(super) fn normalize_note_tags(book: &mut Value) {
    let Some(book_obj) = book.as_object_mut() else {
        return;
    };
    book_obj
        .entry("notes".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    book_obj
        .entry("templates".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(notes) = book_obj.get_mut("notes").and_then(Value::as_array_mut) {
        for note in notes {
            if let Some(object) = note.as_object_mut() {
                object
                    .entry("tags".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                object
                    .entry("pinned".to_owned())
                    .or_insert_with(|| Value::Bool(false));
            }
        }
    }
    if let Some(templates) = book_obj.get_mut("templates").and_then(Value::as_array_mut) {
        for tpl in templates {
            if let Some(object) = tpl.as_object_mut() {
                object
                    .entry("tags".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
            }
        }
    }
}

/// Ensures optional skipped-when-empty arrays inside a serialized `AiProviderBook`
/// (`providers`, `providers[*].models`, `host_system_prompts`, `slash_templates`)
/// are materialized as empty arrays before three-way merging so concurrent adds
/// and removals merge cleanly record-by-record / set-by-set (including against
/// v0.6.2 documents).
pub(super) fn normalize_ai_providers(book: &mut Value) {
    let Some(book_obj) = book.as_object_mut() else {
        return;
    };
    book_obj
        .entry("providers".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    book_obj
        .entry("host_system_prompts".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    book_obj
        .entry("slash_templates".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(providers) = book_obj.get_mut("providers").and_then(Value::as_array_mut) {
        for provider in providers {
            if let Some(object) = provider.as_object_mut() {
                object
                    .entry("models".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
            }
        }
    }
}

/// Keeps each merged note's `updated_unix` at `max(ours, theirs)` when both
/// sides hold that note.
fn repair_note_timestamps(book: &mut Value, ours: &Value, theirs: &Value) {
    let timestamps = |doc: &Value| -> HashMap<String, u64> {
        doc.get("notes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = record_id(item)?;
                        let ts = item.get("updated_unix").and_then(Value::as_u64)?;
                        Some((id, ts))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let our_ts = timestamps(ours);
    let their_ts = timestamps(theirs);
    let Some(notes) = book.get_mut("notes").and_then(Value::as_array_mut) else {
        return;
    };
    for note in notes {
        let Some(id) = record_id(note) else {
            continue;
        };
        if let (Some(&o), Some(&t)) = (our_ts.get(&id), their_ts.get(&id))
            && let Some(object) = note.as_object_mut()
        {
            object.insert("updated_unix".to_owned(), Value::from(o.max(t)));
        }
    }
}

/// Keeps a merged AI provider book consistent:
/// 1. If `default_provider_id` points at a removed provider, falls back to the
///    first remaining provider (or removes the field when empty).
/// 2. Reconciles `allow_insecure_http` with the resolved `base_url`: clears it
///    when the resolved URL does not require insecure-HTTP confirmation, and
///    preserves `allow_insecure_http: true` when a source side explicitly
///    confirmed that exact non-loopback `http://` URL (never synthesizing
///    confirmation for an unconfirmed URL).
/// 3. Deduplicates `slash_templates` sharing the same normalized `command`
///    (via [`shellune_core::normalize_ai_slash_command`]), preferring the
///    record present in `sources[0]` (`ours` / newer local intent) when
///    concurrent writers independently created templates with the same command.
pub(super) fn repair_ai_providers(book: &mut Value, sources: &[&Value]) {
    let Some(object) = book.as_object_mut() else {
        return;
    };
    let ids: Vec<Value> = object
        .get("providers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").cloned())
                .collect()
        })
        .unwrap_or_default();
    let valid = object
        .get("default_provider_id")
        .is_some_and(|default_id| ids.contains(default_id));
    if !valid {
        match ids.first().cloned() {
            Some(first) => {
                object.insert("default_provider_id".to_owned(), first);
            }
            None => {
                object.remove("default_provider_id");
            }
        }
    }
    if let Some(providers) = object.get_mut("providers").and_then(Value::as_array_mut) {
        for provider in providers {
            let Some(provider_obj) = provider.as_object_mut() else {
                continue;
            };
            if let Some(Value::Array(models)) = provider_obj.get_mut("models") {
                let mut seen_models = HashSet::new();
                models.retain(|item| {
                    item.as_str()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .is_some_and(|m| seen_models.insert(m.to_owned()))
                });
            }
            let Some(resolved_url) = provider_obj
                .get("base_url")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                continue;
            };
            let needs_insecure =
                shellune_core::ai_requires_insecure_http_confirmation(&resolved_url).is_some();
            if !needs_insecure {
                provider_obj.remove("allow_insecure_http");
                continue;
            }
            let Some(id) = provider_obj.get("id").cloned() else {
                continue;
            };
            let explicitly_confirmed = sources.iter().any(|source| {
                source
                    .get("providers")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items.iter().any(|item| {
                            item.get("id") == Some(&id)
                                && item.get("base_url").and_then(Value::as_str)
                                    == Some(resolved_url.as_str())
                                && item.get("allow_insecure_http").and_then(Value::as_bool)
                                    == Some(true)
                        })
                    })
            });
            if explicitly_confirmed {
                provider_obj.insert("allow_insecure_http".to_owned(), Value::Bool(true));
            }
        }
    }
    let preferred_slash_ids: HashMap<String, String> = sources
        .first()
        .and_then(|source| source.get("slash_templates"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = record_id(item)?;
                    let cmd = item
                        .get("command")
                        .and_then(Value::as_str)
                        .and_then(|raw| shellune_core::normalize_ai_slash_command(raw).ok())?;
                    Some((cmd, id))
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(templates) = object
        .get_mut("slash_templates")
        .and_then(Value::as_array_mut)
    {
        let present_cmd_ids: HashSet<(String, String)> = templates
            .iter()
            .filter_map(|item| {
                let id = record_id(item)?;
                let cmd = item
                    .get("command")
                    .and_then(Value::as_str)
                    .and_then(|raw| shellune_core::normalize_ai_slash_command(raw).ok())?;
                Some((cmd, id))
            })
            .collect();
        let mut seen_cmds = HashSet::new();
        templates.retain(|item| {
            let Some(cmd) = item
                .get("command")
                .and_then(Value::as_str)
                .and_then(|raw| shellune_core::normalize_ai_slash_command(raw).ok())
            else {
                return true;
            };
            if let Some(preferred_id) = preferred_slash_ids.get(&cmd)
                && present_cmd_ids.contains(&(cmd.clone(), preferred_id.clone()))
                && record_id(item).as_deref() != Some(preferred_id.as_str())
            {
                return false;
            }
            seen_cmds.insert(cmd)
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use shellune_core::HostConfig;

    use super::*;
    use crate::book::HostBook;

    fn host(name: &str) -> HostConfig {
        HostConfig::new(name, "10.0.0.1", 22, "root").expect("a valid host")
    }

    fn names(book: &HostBook) -> Vec<String> {
        let mut names: Vec<String> = book
            .hosts()
            .iter()
            .map(|host| host.name().to_owned())
            .collect();
        names.sort();
        names
    }

    fn state(hosts: HostBook) -> LocalState {
        LocalState {
            hosts,
            ..LocalState::default()
        }
    }

    fn touched_hosts() -> Touched {
        Touched {
            hosts: true,
            ..Touched::default()
        }
    }

    #[test]
    fn a_change_on_one_side_takes_that_side() {
        let base = json!({"a": 1, "list": [{"id": "x", "v": 1}]});
        let ours = json!({"a": 2, "list": [{"id": "x", "v": 1}]});
        let theirs = json!({"a": 1, "list": [{"id": "x", "v": 3}, {"id": "y", "v": 1}]});
        assert_eq!(
            merge(Some(&base), Some(&ours), Some(&theirs)),
            Some(json!({"a": 2, "list": [{"id": "x", "v": 3}, {"id": "y", "v": 1}]}))
        );
    }

    #[test]
    fn records_are_matched_by_id_and_deletions_on_either_side_hold() {
        let base = json!([{"id": 1, "v": "a"}, {"id": 2, "v": "b"}, {"id": 3, "v": "c"}]);
        // Ours removed 1 and edited 3; theirs removed 2 and added 4.
        let ours = json!([{"id": 2, "v": "b"}, {"id": 3, "v": "C"}, {"id": 5, "v": "e"}]);
        let theirs = json!([{"id": 1, "v": "a"}, {"id": 3, "v": "c"}, {"id": 4, "v": "d"}]);
        assert_eq!(
            merge(Some(&base), Some(&ours), Some(&theirs)),
            Some(json!([{"id": 3, "v": "C"}, {"id": 4, "v": "d"}, {"id": 5, "v": "e"}]))
        );
    }

    #[test]
    fn a_record_edited_here_survives_its_removal_there() {
        let base = json!([{"id": 1, "v": "a"}]);
        let ours = json!([{"id": 1, "v": "A"}]);
        let theirs = json!([]);
        assert_eq!(
            merge(Some(&base), Some(&ours), Some(&theirs)),
            Some(json!([{"id": 1, "v": "A"}]))
        );
    }

    #[test]
    fn plain_lists_merge_as_sets() {
        let base = json!(["a", "b"]);
        let ours = json!(["a", "c"]);
        let theirs = json!(["a", "b", "d"]);
        assert_eq!(
            merge(Some(&base), Some(&ours), Some(&theirs)),
            Some(json!(["a", "d", "c"]))
        );
    }

    #[test]
    fn a_favourite_made_here_lands_on_the_hosts_that_arrived() {
        let alpha = host("alpha");
        let alpha_id = alpha.id();
        let base = HostBook::from_hosts(vec![alpha]).expect("a book");
        let mut ours = base.clone();
        ours.set_favorite(alpha_id, true).expect("marked");
        ours.record_connection(alpha_id, 100).expect("recorded");
        let mut theirs = base.clone();
        theirs.insert(host("beta")).expect("added");

        let (merged, dropped) =
            rebase_state(&state(base), &state(ours), &state(theirs), touched_hosts());
        assert!(dropped.is_empty());
        assert_eq!(names(&merged.hosts), vec!["alpha", "beta"]);
        assert!(merged.hosts.is_favorite(alpha_id));
        assert_eq!(merged.hosts.recents().len(), 1);
        merged.hosts.ensure_valid().expect("a valid book");
    }

    #[test]
    fn marks_on_a_record_removed_there_are_dropped_with_it() {
        let alpha = host("alpha");
        let beta = host("beta");
        let beta_id = beta.id();
        let base = HostBook::from_hosts(vec![alpha, beta]).expect("a book");
        let mut ours = base.clone();
        ours.set_favorite(beta_id, true).expect("marked");
        ours.record_connection(beta_id, 100).expect("recorded");
        let mut theirs = base.clone();
        theirs.remove(beta_id).expect("removed there");

        let (merged, dropped) =
            rebase_state(&state(base), &state(ours), &state(theirs), touched_hosts());
        assert!(dropped.is_empty());
        assert_eq!(names(&merged.hosts), vec!["alpha"]);
        assert!(merged.hosts.favorite_hosts().is_empty());
        assert!(merged.hosts.recents().is_empty());
    }

    #[test]
    fn both_sides_connecting_keep_one_recent_record_the_newest() {
        let alpha = host("alpha");
        let alpha_id = alpha.id();
        let base = HostBook::from_hosts(vec![alpha]).expect("a book");
        let mut ours = base.clone();
        ours.record_connection(alpha_id, 100).expect("recorded");
        let mut theirs = base.clone();
        theirs.record_connection(alpha_id, 200).expect("recorded");
        theirs.insert(host("beta")).expect("added");
        let (merged, _) = rebase_state(&state(base), &state(ours), &state(theirs), touched_hosts());
        assert_eq!(merged.hosts.recents().len(), 1);
        merged.hosts.ensure_valid().expect("a valid book");
        assert_eq!(names(&merged.hosts), vec!["alpha", "beta"]);
    }

    #[test]
    fn a_group_whose_parent_was_removed_there_gets_it_back() {
        let path = |text: &str| GroupPath::parse(text).expect("a path");
        let mut base = GroupBook::new();
        base.insert(&path("Prod")).expect("added");
        let mut ours = base.clone();
        ours.insert(&path("Prod/Web")).expect("added");
        let theirs = GroupBook::new();
        let touched = Touched {
            groups: true,
            ..Touched::default()
        };
        let (merged, dropped) = rebase_state(
            &LocalState {
                groups: base,
                ..LocalState::default()
            },
            &LocalState {
                groups: ours,
                ..LocalState::default()
            },
            &LocalState {
                groups: theirs,
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped.is_empty());
        assert!(merged.groups.contains(&path("Prod/Web")));
        assert!(merged.groups.contains(&path("Prod")));
    }

    #[test]
    fn untouched_documents_stay_as_they_are_on_disk() {
        let base = LocalState::default();
        let mut ours = base.clone();
        let mut snippets = shellune_core::SnippetBook::new();
        snippets.create("list", "ls -la").expect("created");
        ours.snippets = snippets;
        let mut theirs = base.clone();
        theirs.hosts = HostBook::from_hosts(vec![host("alpha")]).expect("a book");
        let (merged, _) = rebase_state(&base, &ours, &theirs, Touched::default());
        assert_eq!(merged, theirs, "nothing was touched, so nothing is merged");
    }

    #[test]
    fn rebasing_writes_the_merged_files() {
        let dir = std::env::temp_dir().join(format!(
            "shellune-rebase-{}-{}",
            std::process::id(),
            super::super::now_unix()
        ));
        let data = LocalData::at(&dir);
        let alpha = host("alpha");
        let alpha_id = alpha.id();
        let base = HostBook::from_hosts(vec![alpha]).expect("a book");
        HostStore::at(&dir).save(&base).expect("written");
        let base_state = data.load().expect("reads");

        // Another writer adds beta on disk; the window marked alpha meanwhile.
        let mut theirs = base.clone();
        theirs.insert(host("beta")).expect("added");
        HostStore::at(&dir).save(&theirs).expect("written");
        let mut ours = base_state.clone();
        ours.hosts.set_favorite(alpha_id, true).expect("marked");

        let rebased = data
            .rebase(&base_state, &ours, touched_hosts())
            .expect("rebased");
        assert!(rebased.written);
        let on_disk = HostStore::at(&dir).load().expect("reads");
        assert_eq!(names(&on_disk), vec!["alpha", "beta"]);
        assert!(on_disk.is_favorite(alpha_id));
        assert_eq!(rebased.state.hosts, on_disk);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebasing_note_scope_rebinds_across_variants_keeps_ours_and_merges_tags() {
        use shellune_core::{HostId, NoteBook, NoteScope};

        let host_a = HostId::new();
        let host_b = HostId::new();
        let prod = GroupPath::parse("Prod/Web").expect("path");
        let touched = Touched {
            notes: true,
            ..Touched::default()
        };

        // Case 1: Global -> Host(A) (ours) vs Global -> Group(Prod/Web) (theirs),
        // plus removing last tag (ours) vs adding tag (theirs).
        let mut base = NoteBook::new();
        let id = base
            .create("Ops", ["ops".to_owned()], NoteScope::Global, "body", 100)
            .expect("created");
        let mut ours = base.clone();
        ours.update(
            id,
            "Ops",
            [],
            NoteScope::Host { host_id: host_a },
            "body",
            200,
        )
        .expect("ours");
        let mut theirs = base.clone();
        theirs
            .update(
                id,
                "Ops",
                ["ops".to_owned(), "linux".to_owned()],
                NoteScope::Group { group_path: prod },
                "body updated",
                205,
            )
            .expect("theirs");

        let (merged, dropped) = rebase_state(
            &LocalState {
                notes: base,
                ..LocalState::default()
            },
            &LocalState {
                notes: ours,
                ..LocalState::default()
            },
            &LocalState {
                notes: theirs,
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped.is_empty(), "{dropped:?}");
        let note = merged.notes.get(id).expect("note");
        assert_eq!(note.scope(), &NoteScope::Host { host_id: host_a });
        assert_eq!(note.body(), "body updated");
        assert_eq!(note.tags(), &["linux"]);
        assert_eq!(note.updated_unix(), 205);

        // Case 2: Host(A) -> Global (ours) vs Host(A) -> Host(B) (theirs).
        let mut base2 = NoteBook::new();
        let id2 = base2
            .create("Host", [], NoteScope::Host { host_id: host_a }, "body", 100)
            .expect("created");
        let mut ours2 = base2.clone();
        ours2
            .rebind_scope(id2, NoteScope::Global, 210)
            .expect("ours2");
        let mut theirs2 = base2.clone();
        theirs2
            .rebind_scope(id2, NoteScope::Host { host_id: host_b }, 211)
            .expect("theirs2");

        let (merged2, dropped2) = rebase_state(
            &LocalState {
                notes: base2,
                ..LocalState::default()
            },
            &LocalState {
                notes: ours2,
                ..LocalState::default()
            },
            &LocalState {
                notes: theirs2,
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped2.is_empty(), "{dropped2:?}");
        assert_eq!(
            merged2.notes.get(id2).expect("note").scope(),
            &NoteScope::Global
        );
    }

    #[test]
    fn rebasing_confirmed_http_provider_against_https_switch_preserves_edits_without_forging() {
        use shellune_core::{AiProtocol, AiProviderBook};

        let touched = Touched {
            ai_providers: true,
            ..Touched::default()
        };
        let mut base = AiProviderBook::new();
        let id = base
            .create(
                "Gateway",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.1:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("created");

        // Ours updates confirmed non-loopback http://; theirs switches to https://.
        let mut ours = base.clone();
        ours.update(
            id,
            "Gateway",
            AiProtocol::OpenAiCompatible,
            "http://10.0.0.2:8080/v1",
            "llama3",
            true,
            false,
        )
        .expect("ours");
        let mut theirs = base.clone();
        theirs
            .update(
                id,
                "Gateway",
                AiProtocol::OpenAiCompatible,
                "https://api.example.com/v1",
                "llama3-70b",
                false,
                false,
            )
            .expect("theirs");

        let (merged, dropped) = rebase_state(
            &LocalState {
                ai_providers: base.clone(),
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: ours.clone(),
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: theirs.clone(),
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped.is_empty(), "{dropped:?}");
        let provider = merged.ai_providers.get(id).expect("provider");
        assert_eq!(provider.base_url(), "http://10.0.0.2:8080/v1");
        assert!(provider.allow_insecure_http());
        assert_eq!(provider.model(), "llama3-70b");

        // Symmetric case: ours switches to https:// while theirs updated http:// -> clears flag.
        let (merged_https, dropped_https) = rebase_state(
            &LocalState {
                ai_providers: base,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: theirs,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: ours,
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped_https.is_empty(), "{dropped_https:?}");
        let provider_https = merged_https.ai_providers.get(id).expect("provider");
        assert_eq!(provider_https.base_url(), "https://api.example.com/v1");
        assert!(!provider_https.allow_insecure_http());

        // Never synthesizes allow_insecure_http: true for an unconfirmed URL.
        let mut unconfirmed = json!({
            "version": 1,
            "providers": [{
                "id": id.to_string(),
                "name": "Bad",
                "protocol": "openai_compatible",
                "base_url": "http://10.0.0.99:8080/v1",
                "model": "llama3"
            }]
        });
        let source_with_different_url = json!({
            "version": 1,
            "providers": [{
                "id": id.to_string(),
                "name": "Old",
                "protocol": "openai_compatible",
                "base_url": "http://10.0.0.1:8080/v1",
                "model": "llama3",
                "allow_insecure_http": true
            }]
        });
        repair_ai_providers(&mut unconfirmed, &[&source_with_different_url]);
        assert!(
            unconfirmed["providers"][0]
                .get("allow_insecure_http")
                .is_none(),
            "must never synthesize confirmation for an unconfirmed URL"
        );
    }

    #[test]
    fn concurrent_multi_algorithm_known_hosts_rebase_upgrades_version_to_v2_without_dropping() {
        use crate::trust::{HostKey, HostTrust, TRUST_BASE_FORMAT_VERSION, TRUST_FORMAT_VERSION};

        let make_key = |alg: &str, seed: u8| {
            let fp = shellune_core::sha256_fingerprint(&[seed; 32]).expect("fp");
            HostKey::new(alg, fp, format!("{alg} AAAA-{seed}")).expect("key")
        };
        let rsa = make_key("ssh-rsa", 1);
        let ed = make_key("ssh-ed25519", 2);

        // Start from an empty v1 baseline; ours adds ssh-rsa (v1), theirs adds ssh-ed25519 (v1).
        let base = HostTrust::new();
        assert_eq!(base.version(), TRUST_BASE_FORMAT_VERSION);

        let mut ours = base.clone();
        ours.accept("web.example", 22, &rsa, 100).expect("rsa");
        assert_eq!(ours.effective_version(), TRUST_BASE_FORMAT_VERSION);

        let mut theirs = base.clone();
        theirs.accept("web.example", 22, &ed, 200).expect("ed");
        assert_eq!(theirs.effective_version(), TRUST_BASE_FORMAT_VERSION);

        let touched = Touched {
            known_hosts: true,
            ..Touched::default()
        };
        let (rebased, dropped) = rebase_state(
            &LocalState {
                known_hosts: base.clone(),
                ..LocalState::default()
            },
            &LocalState {
                known_hosts: ours,
                ..LocalState::default()
            },
            &LocalState {
                known_hosts: theirs.clone(),
                ..LocalState::default()
            },
            touched,
        );
        assert!(
            dropped.is_empty(),
            "must not drop local trust edits: {dropped:?}"
        );
        assert_eq!(rebased.known_hosts.version(), TRUST_FORMAT_VERSION);
        assert_eq!(rebased.known_hosts.entries_for("web.example", 22).len(), 2);
        assert!(
            rebased
                .known_hosts
                .entry_for("web.example", 22, "ssh-rsa")
                .is_some()
        );
        assert!(
            rebased
                .known_hosts
                .entry_for("web.example", 22, "ssh-ed25519")
                .is_some()
        );

        // Identical key accepted concurrently at different timestamps also rebases cleanly.
        let mut ours_same = base.clone();
        ours_same.accept("web.example", 22, &ed, 150).expect("ed");
        let (rebased_same, dropped_same) = rebase_state(
            &LocalState {
                known_hosts: base,
                ..LocalState::default()
            },
            &LocalState {
                known_hosts: ours_same,
                ..LocalState::default()
            },
            &LocalState {
                known_hosts: theirs,
                ..LocalState::default()
            },
            touched,
        );
        assert!(dropped_same.is_empty(), "{dropped_same:?}");
        assert_eq!(
            rebased_same.known_hosts.version(),
            TRUST_BASE_FORMAT_VERSION
        );
        assert_eq!(
            rebased_same
                .known_hosts
                .entry_for("web.example", 22, "ssh-ed25519")
                .expect("kept")
                .accepted_unix(),
            150
        );
    }

    #[test]
    fn concurrent_ai_models_host_rules_slash_templates_and_note_templates_rebase_cleanly() {
        use shellune_core::{AiProtocol, AiProviderBook, HostId, NoteBook};

        let host_a = HostId::new();
        let host_b = HostId::new();
        let mut base_ai = AiProviderBook::new();
        let provider_id = base_ai
            .create(
                "OpenAI",
                AiProtocol::OpenAiCompatible,
                "https://api.openai.com/v1",
                "gpt-4.1",
                false,
                true,
            )
            .expect("provider");
        base_ai
            .set_host_system_prompt(host_a, "Original A")
            .expect("base host A");
        let base_notes = NoteBook::new();

        let mut ours_ai = base_ai.clone();
        ours_ai
            .set_provider_models(provider_id, ["gpt-4.1-mini".to_owned()])
            .expect("ours models");
        ours_ai
            .set_host_system_prompt(host_a, "Updated A locally")
            .expect("ours host A");
        let slash_ours = ours_ai
            .create_slash_template("ours", "Ours", "Local prompt")
            .expect("slash ours");
        let mut ours_notes = base_notes.clone();
        let tpl_ours = ours_notes
            .create_template("Ours", "", ["a".to_owned()], "body a")
            .expect("tpl ours");

        let mut theirs_ai = base_ai.clone();
        theirs_ai
            .set_provider_models(provider_id, ["o3-mini".to_owned()])
            .expect("theirs models");
        theirs_ai
            .set_host_system_prompt(host_b, "Added B remotely")
            .expect("theirs host B");
        let slash_theirs = theirs_ai
            .create_slash_template("theirs", "Theirs", "Remote prompt")
            .expect("slash theirs");
        let mut theirs_notes = base_notes.clone();
        let tpl_theirs = theirs_notes
            .create_template("Theirs", "", ["b".to_owned()], "body b")
            .expect("tpl theirs");

        let (rebased, dropped) = rebase_state(
            &LocalState {
                ai_providers: base_ai,
                notes: base_notes,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: ours_ai,
                notes: ours_notes,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: theirs_ai,
                notes: theirs_notes,
                ..LocalState::default()
            },
            Touched {
                ai_providers: true,
                notes: true,
                ..Touched::default()
            },
        );
        assert!(dropped.is_empty(), "{dropped:?}");
        let p = rebased.ai_providers.get(provider_id).expect("provider");
        assert!(p.models().contains(&"gpt-4.1-mini".to_owned()));
        assert!(p.models().contains(&"o3-mini".to_owned()));
        assert_eq!(
            rebased.ai_providers.host_system_prompt(host_a),
            Some("Updated A locally")
        );
        assert_eq!(
            rebased.ai_providers.host_system_prompt(host_b),
            Some("Added B remotely")
        );
        assert!(
            rebased
                .ai_providers
                .get_slash_template(&slash_ours)
                .is_some()
        );
        assert!(
            rebased
                .ai_providers
                .get_slash_template(&slash_theirs)
                .is_some()
        );
        assert!(rebased.notes.get_template(&tpl_ours).is_some());
        assert!(rebased.notes.get_template(&tpl_theirs).is_some());
    }

    #[test]
    fn concurrent_same_command_slash_templates_rebase_prefers_local_without_dropping() {
        use shellune_core::AiProviderBook;

        let base_ai = AiProviderBook::new();

        let mut ours_ai = base_ai.clone();
        let ours_triage = ours_ai
            .create_slash_template("triage", "Local Triage", "Local triage instructions")
            .expect("ours triage");
        let ours_only = ours_ai
            .create_slash_template("net", "Net", "Check sockets")
            .expect("ours net");

        let mut theirs_ai = base_ai.clone();
        let theirs_triage = theirs_ai
            .create_slash_template("TRIAGE", "Remote Triage", "Remote triage instructions")
            .expect("theirs triage");
        let theirs_only = theirs_ai
            .create_slash_template("disk", "Disk", "Check disk usage")
            .expect("theirs disk");

        let (rebased, dropped) = rebase_state(
            &LocalState {
                ai_providers: base_ai,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: ours_ai,
                ..LocalState::default()
            },
            &LocalState {
                ai_providers: theirs_ai,
                ..LocalState::default()
            },
            Touched {
                ai_providers: true,
                ..Touched::default()
            },
        );
        assert!(
            dropped.is_empty(),
            "same-command slash templates must reconcile instead of dropping ai_providers: {dropped:?}"
        );
        assert_eq!(rebased.ai_providers.validate(), Ok(()));
        assert!(
            rebased
                .ai_providers
                .get_slash_template(&ours_only)
                .is_some()
        );
        assert!(
            rebased
                .ai_providers
                .get_slash_template(&theirs_only)
                .is_some()
        );
        let kept = rebased
            .ai_providers
            .get_slash_template(&ours_triage)
            .expect("ours (local newer intent) wins command collision");
        assert_eq!(kept.title, "Local Triage");
        assert!(
            rebased
                .ai_providers
                .get_slash_template(&theirs_triage)
                .is_none(),
            "colliding remote duplicate must be deduplicated"
        );

        // Direct repair_ai_providers test with whitespace + leading slash + uppercase variants.
        let mut raw = json!({
            "version": 1,
            "providers": [],
            "slash_templates": [
                {"id": "r1", "command": " /TRIAGE ", "title": "Remote", "prompt": "remote"},
                {"id": "l1", "command": "triage", "title": "Local", "prompt": "local"}
            ]
        });
        let local_source = json!({
            "slash_templates": [
                {"id": "l1", "command": "triage", "title": "Local", "prompt": "local"}
            ]
        });
        repair_ai_providers(&mut raw, &[&local_source]);
        let kept_list = raw["slash_templates"].as_array().expect("array");
        assert_eq!(kept_list.len(), 1);
        assert_eq!(kept_list[0]["id"], "l1");
    }
}
