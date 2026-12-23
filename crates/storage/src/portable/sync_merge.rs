//! The record-by-record merge of two synced documents against the last one both
//! sides agreed on.
//!
//! When this machine and the cloud both changed their data since the last sync,
//! comparing only the two of them cannot tell an edit from the value it replaced,
//! or a record one side deleted from one the other side added. The document both
//! held after the last successful sync - the *base* - can. Every record (matched by
//! its `id`) and every field is merged three ways:
//!
//! * a side that left a value as the base had it takes the other side's value;
//! * two sides that made the same change agree;
//! * two different changes to one field, or an edit on one side against a
//!   deletion on the other, are a [`DocumentConflict`] - never decided silently.
//!
//! A conflict names where it is: the kind of record, the record's name, the field
//! and both values, so the person deciding sees exactly what differs. Each one is
//! answered on its own ([`MergeSide`]); until every one is answered no merged
//! document is produced and nothing may be written.
//!
//! The recent-connection log is not merged here: it keeps the later entry per
//! host ([`super::merge_recent_connections`]). The sections of other platforms,
//! the vault block and the stamps are the cloud's: this machine only writes its
//! own platform's section and the shared records.
//!
//! Nothing here is secret: the document holds no password (they travel in the
//! encrypted vault), so the values a conflict shows may be drawn and logged.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value};

use super::rebase::{
    is_tagged_enum_mismatch, normalize_ai_providers, normalize_note_tags, repair_ai_providers,
    repair_groups, repair_hosts, repair_known_hosts_version,
};
use super::{Platform, PortableError, ShelluneData, merge_recent_connections};

/// The part of the data a conflict is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConflictSection {
    /// An SSH host.
    Host,
    /// A connection of another protocol (RDP, VNC, serial, ...).
    Connection,
    /// The favourites list.
    Favorites,
    /// The group tree.
    Groups,
    /// A forwarding rule.
    Forward,
    /// A saved command.
    Snippet,
    /// An accepted server identity.
    KnownHost,
    /// A shared preference.
    Preferences,
    /// A Runbook note.
    Note,
    /// An AI model provider configuration.
    AiProvider,
    /// A setting of this platform only (key bindings, text size, a host's
    /// machine-specific file).
    ThisPlatform,
    /// Anything this build does not name.
    Other,
}

/// Which side of a conflict is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MergeSide {
    /// This machine's value.
    Local,
    /// The cloud's value.
    Remote,
}

/// One place both sides changed differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentConflict {
    /// A stable identifier of the place: record ids and field names, the same
    /// on every attempt as long as the data is the same. An answer names it.
    pub key: String,
    /// The part of the data it is in.
    pub section: ConflictSection,
    /// The record's name (or its id when it has none); `None` for a setting
    /// that is not a record.
    pub record: Option<String>,
    /// The field inside the record, dotted for nested fields; empty when the
    /// whole record differs (one side deleted it).
    pub field: String,
    /// This machine's value; `None` when this machine deleted it or never had it.
    pub local: Option<String>,
    /// The cloud's value; `None` when the cloud deleted it or never had it.
    pub remote: Option<String>,
}

/// The result of one merge.
#[derive(Clone, Debug)]
pub struct DocumentMerge {
    /// The merged document, when every conflict was answered (or there was
    /// none). It is the cloud's document with the merged shared records, this
    /// platform's merged section and the merged recent connections.
    pub document: Option<ShelluneData>,
    /// Every conflict found, answered or not, in a stable order.
    pub conflicts: Vec<DocumentConflict>,
    /// How many conflicts are still without an answer.
    pub unanswered: usize,
}

/// Merges `local` and `remote` against `base` (see the module documentation).
///
/// `answers` keeps one side per [`DocumentConflict::key`]; an answer naming a
/// place that is no longer a conflict is ignored.
///
/// # Errors
///
/// Returns [`PortableError::Encode`] when a document cannot be turned into
/// JSON, and [`PortableError::Corrupt`] (or another reading error) when the
/// merged records do not form a valid document - two answers that cannot hold
/// together, such as a host kept in a group the other side removed and nothing
/// can repair. Nothing is written either way.
pub fn merge_documents(
    base: &ShelluneData,
    local: &ShelluneData,
    remote: &ShelluneData,
    platform: Platform,
    answers: &BTreeMap<String, MergeSide>,
) -> Result<DocumentMerge, PortableError> {
    let base_value = normalize_for_merge(without_recents(to_value(base)?));
    let local_value = normalize_for_merge(without_recents(to_value(local)?));
    let remote_value = normalize_for_merge(without_recents(to_value(remote)?));

    let mut merger = Merger {
        answers,
        conflicts: Vec::new(),
        unanswered: 0,
    };
    let mut merged = remote_value.clone();
    let mut path = Vec::new();

    // The shared records.
    path.push(Segment::Key("shared".to_owned()));
    let shared = merger.merge(
        &mut path,
        base_value.get("shared"),
        local_value.get("shared"),
        remote_value.get("shared"),
    );
    path.pop();
    set(&mut merged, "shared", shared);

    // This platform's own section; the other platforms' are the cloud's.
    let name = platform.as_str();
    let section = |value: &Value| {
        value
            .get("platforms")
            .and_then(|all| all.get(name))
            .cloned()
    };
    path.push(Segment::Key("platforms".to_owned()));
    path.push(Segment::Key(name.to_owned()));
    let own = merger.merge(
        &mut path,
        section(&base_value).as_ref(),
        section(&local_value).as_ref(),
        section(&remote_value).as_ref(),
    );
    path.clear();
    if let Some(object) = merged.as_object_mut() {
        let platforms = object
            .entry("platforms")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(platforms) = platforms.as_object_mut() {
            match own {
                Some(own) => {
                    platforms.insert(name.to_owned(), own);
                }
                None => {
                    platforms.remove(name);
                }
            }
        }
    }

    merger
        .conflicts
        .sort_by(|a, b| (a.section, &a.record, &a.field).cmp(&(b.section, &b.record, &b.field)));
    if merger.unanswered > 0 {
        return Ok(DocumentMerge {
            document: None,
            conflicts: merger.conflicts,
            unanswered: merger.unanswered,
        });
    }

    // The merge of two valid books can leave a favourite of a deleted record or
    // a group whose parent the other side removed; both are repaired the way the
    // window's own rebase repairs them.
    if let Some(hosts) = merged.pointer_mut("/shared/hosts") {
        repair_hosts(hosts);
        repair_dynamic_version::<crate::book::HostBook>(
            hosts,
            crate::book::HostBook::effective_version,
        );
    }
    if let Some(groups) = merged.pointer_mut("/shared/groups") {
        repair_groups(groups);
    }
    if let Some(forwards) = merged.pointer_mut("/shared/forwards") {
        repair_dynamic_version::<shellune_core::ForwardBook>(
            forwards,
            shellune_core::ForwardBook::effective_version,
        );
    }
    if let Some(snippets) = merged.pointer_mut("/shared/snippets") {
        repair_dynamic_version::<shellune_core::SnippetBook>(
            snippets,
            shellune_core::SnippetBook::effective_version,
        );
    }
    if let Some(ai_providers) = merged.pointer_mut("/shared/ai_providers") {
        let sources: Vec<&Value> = [
            local_value.pointer("/shared/ai_providers"),
            remote_value.pointer("/shared/ai_providers"),
        ]
        .into_iter()
        .flatten()
        .collect();
        repair_ai_providers(ai_providers, &sources);
    }
    if let Some(known_hosts) = merged.pointer_mut("/shared/known_hosts") {
        repair_known_hosts_version(known_hosts);
    }
    let bytes = serde_json::to_vec(&merged).map_err(|error| PortableError::Encode {
        reason: error.to_string(),
    })?;
    let document = ShelluneData::from_json(&bytes)?;
    let recents = merge_recent_connections(
        local.shared().hosts().recents(),
        remote.shared().hosts().recents(),
    );
    let document = document.with_recents(&recents)?;
    Ok(DocumentMerge {
        document: Some(document),
        conflicts: merger.conflicts,
        unanswered: 0,
    })
}

fn to_value(document: &ShelluneData) -> Result<Value, PortableError> {
    serde_json::to_value(document).map_err(|error| PortableError::Encode {
        reason: error.to_string(),
    })
}

/// The document without its recent-connection log, which merges on its own.
fn without_recents(mut value: Value) -> Value {
    if let Some(Value::Array(recents)) = value.pointer_mut("/shared/hosts/recents") {
        recents.clear();
    }
    value
}

/// Ensures optional skipped-when-empty shared books (`notes`, `ai_providers`)
/// are materialized as empty books prior to three-way merging so deleting the
/// last record on one side while adding a record on the other merges cleanly
/// record-by-record instead of colliding on object presence.
fn normalize_for_merge(mut value: Value) -> Value {
    if let Some(shared) = value.get_mut("shared").and_then(Value::as_object_mut) {
        let notes = shared.entry("notes".to_owned()).or_insert_with(|| {
            serde_json::json!({
                "version": shellune_core::NOTES_FORMAT_VERSION,
                "notes": [],
                "templates": [],
            })
        });
        normalize_note_tags(notes);
        let ai_providers = shared.entry("ai_providers".to_owned()).or_insert_with(|| {
            serde_json::json!({
                "version": shellune_core::AI_PROVIDERS_FORMAT_VERSION,
                "providers": [],
                "host_system_prompts": [],
                "slash_templates": [],
            })
        });
        normalize_ai_providers(ai_providers);
    }
    value
}

fn set(target: &mut Value, key: &str, value: Option<Value>) {
    if let Some(object) = target.as_object_mut() {
        match value {
            Some(value) => {
                object.insert(key.to_owned(), value);
            }
            None => {
                object.remove(key);
            }
        }
    }
}

/// One step of the path to a value.
#[derive(Clone, Debug)]
enum Segment {
    /// An object key.
    Key(String),
    /// A record of a list, by its id, with the name it goes by.
    Record { id: String, label: String },
}

struct Merger<'a> {
    answers: &'a BTreeMap<String, MergeSide>,
    conflicts: Vec<DocumentConflict>,
    unanswered: usize,
}

impl Merger<'_> {
    /// The three-way merge of one value; `None` is "absent".
    fn merge(
        &mut self,
        path: &mut Vec<Segment>,
        base: Option<&Value>,
        local: Option<&Value>,
        remote: Option<&Value>,
    ) -> Option<Value> {
        if local == remote || local == base {
            return remote.cloned();
        }
        if remote == base {
            return local.cloned();
        }
        // Note modification timestamps advance monotonically; concurrent edits
        // to disjoint fields of one note keep max(local, remote) instead of
        // raising a spurious conflict on updated_unix.
        if is_note_updated_unix(path)
            && let (Some(Value::Number(l)), Some(Value::Number(r))) = (local, remote)
            && let (Some(l), Some(r)) = (l.as_u64(), r.as_u64())
        {
            return Some(Value::from(l.max(r)));
        }
        // Shared books with dynamic format versions (`hosts`, `snippets`,
        // `forwards`, `known_hosts`) derive their version from their entries;
        // take max here so disjoint edits with different format versions never
        // emit a spurious version conflict, then let post-merge repair settle
        // each book to its exact effective version.
        if is_dynamic_book_version(path)
            && let (Some(Value::Number(l)), Some(Value::Number(r))) = (local, remote)
            && let (Some(l), Some(r)) = (l.as_u64(), r.as_u64())
        {
            return Some(Value::from(l.max(r)));
        }
        match (local, remote) {
            (Some(Value::Object(local_map)), Some(Value::Object(remote_map))) => {
                // Treat each TrustEntry atomically so identical keys accepted at
                // different timestamps merge cleanly without conflict, and differing
                // keys emit a single whole-record KnownHost conflict rather than
                // splitting fingerprint/public_key into separately-choosable fields.
                if is_known_hosts_entry(path) {
                    if same_trust_entry_identity(local_map, remote_map) {
                        let mut out = remote_map.clone();
                        if let (Some(l), Some(r)) = (
                            local_map.get("accepted_unix").and_then(Value::as_u64),
                            remote_map.get("accepted_unix").and_then(Value::as_u64),
                        ) {
                            out.insert("accepted_unix".to_owned(), Value::from(l.min(r)));
                        }
                        return Some(Value::Object(out));
                    }
                    return self.conflict(path, local, remote);
                }
                if is_tagged_enum_mismatch(local_map, remote_map) {
                    return self.conflict(path, local, remote);
                }
                let base = match base {
                    Some(Value::Object(base)) => Some(base),
                    _ => None,
                };
                let mut out = Map::new();
                let keys: Vec<String> = remote_map
                    .keys()
                    .chain(
                        local_map
                            .keys()
                            .filter(|key| !remote_map.contains_key(*key)),
                    )
                    .cloned()
                    .collect();
                for key in keys {
                    path.push(Segment::Key(key.clone()));
                    let merged = self.merge(
                        path,
                        base.and_then(|base| base.get(&key)),
                        local_map.get(&key),
                        remote_map.get(&key),
                    );
                    path.pop();
                    if let Some(value) = merged {
                        out.insert(key, value);
                    }
                }
                Some(Value::Object(out))
            }
            (Some(Value::Array(local_items)), Some(Value::Array(remote_items))) => {
                let base_items = match base {
                    Some(Value::Array(base)) => base.as_slice(),
                    _ => &[],
                };
                if let (Some(base_ids), Some(local_ids), Some(remote_ids)) = (
                    record_ids_for_path(path, base_items),
                    record_ids_for_path(path, local_items),
                    record_ids_for_path(path, remote_items),
                ) {
                    let mut merged = self.merge_records(
                        path,
                        base_ids.into_iter().zip(base_items).collect(),
                        local_ids.into_iter().zip(local_items).collect(),
                        remote_ids.into_iter().zip(remote_items).collect(),
                    );
                    if is_ai_slash_templates(path) {
                        merged = self.reconcile_slash_template_commands(
                            path,
                            local_items,
                            remote_items,
                            merged,
                        );
                    }
                    return Some(Value::Array(merged));
                }
                if local_items.iter().all(is_plain) && remote_items.iter().all(is_plain) {
                    return Some(Value::Array(merge_set(
                        base_items,
                        local_items,
                        remote_items,
                    )));
                }
                self.conflict(path, local, remote)
            }
            _ => self.conflict(path, local, remote),
        }
    }

    /// Merges two lists of records by id, keeping the cloud's order and adding
    /// this machine's new records after it.
    fn merge_records(
        &mut self,
        path: &mut Vec<Segment>,
        base: HashMap<String, &Value>,
        local: Vec<(String, &Value)>,
        remote: Vec<(String, &Value)>,
    ) -> Vec<Value> {
        let local_by_id: HashMap<&str, &Value> = local
            .iter()
            .map(|(id, value)| (id.as_str(), *value))
            .collect();
        let remote_ids: HashSet<&str> = remote.iter().map(|(id, _)| id.as_str()).collect();
        let mut out = Vec::with_capacity(remote.len().max(local.len()));
        let order = remote
            .iter()
            .map(|(id, value)| (id, Some(*value), local_by_id.get(id.as_str()).copied()))
            .chain(
                local
                    .iter()
                    .filter(|(id, _)| !remote_ids.contains(id.as_str()))
                    .map(|(id, value)| (id, None, Some(*value))),
            );
        for (id, remote_value, local_value) in order {
            let base_value = base.get(id).copied();
            let label = [local_value, remote_value, base_value]
                .into_iter()
                .flatten()
                .find_map(record_label)
                .unwrap_or_else(|| id.trim_matches('"').to_owned());
            path.push(Segment::Record {
                id: id.clone(),
                label,
            });
            if let Some(value) = self.merge(path, base_value, local_value, remote_value) {
                out.push(value);
            }
            path.pop();
        }
        // A record both sides deleted is gone; one deleted on one side only and
        // untouched on the other went through `merge` above as absent.
        out
    }

    /// Reconciles duplicate normalized `command` values produced when two
    /// distinct slash template records independently claim the same command on
    /// local and remote.
    ///
    /// Identical `(command, title, prompt)` auto-merges cleanly; differing
    /// content emits a user-resolvable [`DocumentConflict`] under
    /// [`ConflictSection::AiProvider`] instead of failing with
    /// [`PortableError::Corrupt`].
    fn reconcile_slash_template_commands(
        &mut self,
        path: &mut Vec<Segment>,
        local_items: &[Value],
        remote_items: &[Value],
        merged: Vec<Value>,
    ) -> Vec<Value> {
        let mut by_cmd: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (idx, item) in merged.iter().enumerate() {
            if let Some(cmd) = slash_template_normalized_command(item) {
                by_cmd.entry(cmd).or_default().push(idx);
            }
        }
        if by_cmd.values().all(|indices| indices.len() <= 1) {
            return merged;
        }

        let local_cmd_by_id: HashMap<String, String> = local_items
            .iter()
            .filter_map(|item| Some((record_id(item)?, slash_template_normalized_command(item)?)))
            .collect();
        let remote_cmd_by_id: HashMap<String, String> = remote_items
            .iter()
            .filter_map(|item| Some((record_id(item)?, slash_template_normalized_command(item)?)))
            .collect();

        let mut drop_indices: HashSet<usize> = HashSet::new();
        let mut replacements: HashMap<usize, Value> = HashMap::new();

        for (cmd, indices) in by_cmd {
            if indices.len() <= 1 {
                continue;
            }
            let local_idx = indices.iter().copied().find(|&idx| {
                record_id(&merged[idx])
                    .and_then(|id| local_cmd_by_id.get(&id))
                    .is_some_and(|c| c == &cmd)
            });
            let remote_idx = indices.iter().copied().find(|&idx| {
                record_id(&merged[idx])
                    .and_then(|id| remote_cmd_by_id.get(&id))
                    .is_some_and(|c| c == &cmd)
            });
            if let (Some(l_idx), Some(r_idx)) = (local_idx, remote_idx)
                && l_idx != r_idx
            {
                let local_item = &merged[l_idx];
                let remote_item = &merged[r_idx];
                let chosen = if same_slash_template_content(local_item, remote_item) {
                    Some(remote_item.clone())
                } else {
                    path.push(Segment::Record {
                        id: format!("command:{cmd}"),
                        label: format!("/{cmd}"),
                    });
                    let resolved = self.conflict(path, Some(local_item), Some(remote_item));
                    path.pop();
                    resolved
                };
                let first_slot = indices[0];
                for &idx in &indices {
                    if idx != first_slot {
                        drop_indices.insert(idx);
                    }
                }
                match chosen {
                    Some(value) => {
                        replacements.insert(first_slot, value);
                    }
                    None => {
                        drop_indices.insert(first_slot);
                    }
                }
            }
        }

        merged
            .into_iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if drop_indices.contains(&idx) {
                    None
                } else if let Some(replaced) = replacements.remove(&idx) {
                    Some(replaced)
                } else {
                    Some(item)
                }
            })
            .collect()
    }

    /// Records one conflict and returns the answered side's value, or the
    /// cloud's as a placeholder until it is answered.
    fn conflict(
        &mut self,
        path: &[Segment],
        local: Option<&Value>,
        remote: Option<&Value>,
    ) -> Option<Value> {
        let key = path_key(path);
        let answer = self.answers.get(&key).copied();
        let (section, record, field) = describe(path);
        self.conflicts.push(DocumentConflict {
            key,
            section,
            record,
            field,
            local: local.map(show),
            remote: remote.map(show),
        });
        match answer {
            Some(MergeSide::Local) => local.cloned(),
            Some(MergeSide::Remote) => remote.cloned(),
            None => {
                self.unanswered += 1;
                remote.cloned()
            }
        }
    }
}

/// Whether `path` points at `Note::updated_unix` inside `/shared/notes/notes`.
fn is_note_updated_unix(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(notes_book),
            Segment::Key(notes_list),
            Segment::Record { .. },
            Segment::Key(field),
        ] if shared == "shared"
            && notes_book == "notes"
            && notes_list == "notes"
            && field == "updated_unix"
    )
}

/// Recomputes a dynamically versioned book's stored `version` field from its
/// merged content so upgrades and downgrades both settle to `effective_version`.
fn repair_dynamic_version<T: serde::de::DeserializeOwned>(
    value: &mut Value,
    effective_version: impl FnOnce(&T) -> u32,
) {
    if let Ok(book) = serde_json::from_value::<T>(value.clone())
        && let Some(map) = value.as_object_mut()
    {
        map.insert("version".to_owned(), Value::from(effective_version(&book)));
    }
}

/// Whether `path` points at the dynamic format `version` field of a shared book
/// (`hosts`, `snippets`, `forwards`, or `known_hosts`).
fn is_dynamic_book_version(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(book),
            Segment::Key(version),
        ] if shared == "shared"
            && matches!(book.as_str(), "hosts" | "snippets" | "forwards" | "known_hosts")
            && version == "version"
    )
}

/// Whether `path` points at `/shared/known_hosts/entries`.
fn is_known_hosts_entries(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(known_hosts),
            Segment::Key(entries),
        ] if shared == "shared" && known_hosts == "known_hosts" && entries == "entries"
    )
}

/// Whether `path` points at one `TrustEntry` record inside `/shared/known_hosts/entries`.
fn is_known_hosts_entry(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(known_hosts),
            Segment::Key(entries),
            Segment::Record { .. },
        ] if shared == "shared" && known_hosts == "known_hosts" && entries == "entries"
    )
}

/// Whether two serialized `TrustEntry` objects name the exact same host key identity.
fn same_trust_entry_identity(local: &Map<String, Value>, remote: &Map<String, Value>) -> bool {
    ["host", "port", "algorithm", "fingerprint", "public_key"]
        .into_iter()
        .all(|field| local.get(field) == remote.get(field))
}

/// The composite key of a `known_hosts` entry: `host:port|algorithm`.
fn trust_entry_id(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    let host = obj.get("host")?.as_str()?;
    let port = obj.get("port")?.as_u64()?;
    let alg = obj.get("algorithm")?.as_str()?;
    Some(format!("{host}:{port}|{alg}"))
}

/// Whether `path` points at `/shared/ai_providers/slash_templates`.
fn is_ai_slash_templates(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(ai_providers),
            Segment::Key(slash_templates),
        ] if shared == "shared"
            && ai_providers == "ai_providers"
            && slash_templates == "slash_templates"
    )
}

/// Returns the normalized slash command for a serialized `AiSlashTemplate` entry.
fn slash_template_normalized_command(value: &Value) -> Option<String> {
    let raw = value.as_object()?.get("command")?.as_str()?;
    shellune_core::normalize_ai_slash_command(raw).ok()
}

/// Whether two serialized `AiSlashTemplate` objects represent the same command,
/// title, and prompt (differing only in UUID).
fn same_slash_template_content(local: &Value, remote: &Value) -> bool {
    let (Some(l_obj), Some(r_obj)) = (local.as_object(), remote.as_object()) else {
        return false;
    };
    let same_cmd =
        slash_template_normalized_command(local) == slash_template_normalized_command(remote);
    let same_title = l_obj.get("title").and_then(Value::as_str).map(str::trim)
        == r_obj.get("title").and_then(Value::as_str).map(str::trim);
    let same_prompt =
        l_obj.get("prompt").and_then(Value::as_str) == r_obj.get("prompt").and_then(Value::as_str);
    same_cmd && same_title && same_prompt
}

/// Whether `path` points at `/shared/ai_providers/host_system_prompts`.
fn is_ai_host_rules(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(ai_providers),
            Segment::Key(host_rules),
        ] if shared == "shared"
            && ai_providers == "ai_providers"
            && host_rules == "host_system_prompts"
    )
}

/// The `host_id` key of an `AiHostRule` record inside `/shared/ai_providers/host_system_prompts`.
fn ai_host_rule_id(value: &Value) -> Option<String> {
    let host_id = value.as_object()?.get("host_id")?;
    host_id.is_string().then(|| host_id.to_string())
}

/// The ids of a list of records, handling composite `(host, port, algorithm)` keys
/// for `/shared/known_hosts/entries`, `host_id` for `/shared/ai_providers/host_system_prompts`,
/// and plain `id` fields elsewhere.
fn record_ids_for_path(path: &[Segment], list: &[Value]) -> Option<Vec<String>> {
    if is_known_hosts_entries(path) {
        let ids: Vec<String> = list.iter().map(trust_entry_id).collect::<Option<_>>()?;
        let unique: HashSet<&String> = ids.iter().collect();
        return (unique.len() == ids.len()).then_some(ids);
    }
    if is_ai_host_rules(path) {
        let ids: Vec<String> = list.iter().map(ai_host_rule_id).collect::<Option<_>>()?;
        let unique: HashSet<&String> = ids.iter().collect();
        return (unique.len() == ids.len()).then_some(ids);
    }
    record_ids(list)
}

/// Whether a list item merges as a set member: a value without an `id`.
fn is_plain(value: &Value) -> bool {
    !value.is_object() || value.get("id").is_none()
}

/// A set merge: the cloud's items, minus what this machine removed, plus what
/// this machine added.
fn merge_set(base: &[Value], local: &[Value], remote: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = remote
        .iter()
        .filter(|item| !(base.contains(item) && !local.contains(item)))
        .cloned()
        .collect();
    for item in local {
        if !base.contains(item) && !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

/// The `id` of a record, when it has a plain one.
fn record_id(value: &Value) -> Option<String> {
    let id = value.as_object()?.get("id")?;
    (id.is_string() || id.is_number()).then(|| id.to_string())
}

/// The ids of a list of records, when every item has one and no two share it.
/// An empty list qualifies, so a list one side emptied still merges by record.
fn record_ids(list: &[Value]) -> Option<Vec<String>> {
    let ids: Vec<String> = list.iter().map(record_id).collect::<Option<_>>()?;
    let unique: HashSet<&String> = ids.iter().collect();
    (unique.len() == ids.len()).then_some(ids)
}

/// The name a record goes by, for a person.
fn record_label(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    for field in ["name", "title", "label"] {
        if let Some(text) = object.get(field).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.to_owned());
        }
    }
    // A forwarding rule or an identity: where it points.
    let host = object.get("host").and_then(Value::as_str)?;
    Some(
        match (
            object.get("port").and_then(Value::as_u64),
            object.get("algorithm").and_then(Value::as_str),
        ) {
            (Some(port), Some(alg)) => format!("{host}:{port} ({alg})"),
            (Some(port), None) => format!("{host}:{port}"),
            (None, _) => host.to_owned(),
        },
    )
}

/// The stable key of a place: object keys and record ids, joined.
fn path_key(path: &[Segment]) -> String {
    path.iter()
        .map(|segment| match segment {
            Segment::Key(key) => key.clone(),
            Segment::Record { id, .. } => format!("[{}]", id.trim_matches('"')),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The section, the record and the field a path names.
fn describe(path: &[Segment]) -> (ConflictSection, Option<String>, String) {
    let keys: Vec<&str> = path
        .iter()
        .filter_map(|segment| match segment {
            Segment::Key(key) => Some(key.as_str()),
            Segment::Record { .. } => None,
        })
        .collect();
    let section = match keys.as_slice() {
        ["shared", "hosts", "hosts", ..] => ConflictSection::Host,
        ["shared", "hosts", "connections", ..] => ConflictSection::Connection,
        ["shared", "hosts", "favorites", ..] => ConflictSection::Favorites,
        ["shared", "groups", ..] => ConflictSection::Groups,
        ["shared", "forwards", ..] => ConflictSection::Forward,
        ["shared", "snippets", ..] => ConflictSection::Snippet,
        ["shared", "known_hosts", ..] => ConflictSection::KnownHost,
        ["shared", "preferences", ..] => ConflictSection::Preferences,
        ["shared", "notes", ..] => ConflictSection::Note,
        ["shared", "ai_providers", ..] => ConflictSection::AiProvider,
        ["platforms", ..] => ConflictSection::ThisPlatform,
        _ => ConflictSection::Other,
    };
    let last_record = path
        .iter()
        .rposition(|segment| matches!(segment, Segment::Record { .. }));
    let record = last_record.and_then(|index| match &path[index] {
        Segment::Record { label, .. } => Some(label.clone()),
        Segment::Key(_) => None,
    });
    // The field: the keys after the record, or after the section's own keys
    // for a setting that is not a record.
    let skip = match last_record {
        Some(index) => index + 1,
        None => match section {
            ConflictSection::Preferences | ConflictSection::Groups => 2,
            ConflictSection::ThisPlatform => 2,
            _ => path.len().saturating_sub(1),
        },
    };
    let field = path
        .iter()
        .skip(skip)
        .map(|segment| match segment {
            Segment::Key(key) => key.as_str(),
            Segment::Record { label, .. } => label.as_str(),
        })
        .collect::<Vec<_>>()
        .join(".");
    // A per-host overlay of this platform names the host by id; the caller
    // finds its name in the records.
    let record = record.or_else(|| match (section, keys.as_slice()) {
        (ConflictSection::ThisPlatform, [_, _, "hosts", id, ..]) => Some((*id).to_owned()),
        _ => None,
    });
    (section, record, field)
}

/// A value as a person reads it: text as it is, everything else as compact
/// JSON, cut to a line.
fn show(value: &Value) -> String {
    const LONGEST: usize = 120;
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Null => "—".to_owned(),
        other => other.to_string(),
    };
    if text.chars().count() > LONGEST {
        let mut cut: String = text.chars().take(LONGEST - 1).collect();
        cut.push('…');
        cut
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use shellune_core::HostConfig;

    use super::*;
    use crate::book::HostBook;
    use crate::portable::{ExportOptions, LocalState};

    fn document(hosts: &[HostConfig]) -> ShelluneData {
        let mut book = HostBook::new();
        for host in hosts {
            book.insert(host.clone()).expect("a valid host");
        }
        let state = LocalState {
            hosts: book,
            ..LocalState::default()
        };
        ShelluneData::export_from_vault(&state, &ExportOptions::new(Platform::Linux), None, None)
            .expect("the state exports")
            .document
    }

    fn host(name: &str, port: u16) -> HostConfig {
        HostConfig::new(name, "10.0.0.1", port, "root").expect("a valid host")
    }

    fn renamed(host: &HostConfig, name: &str) -> HostConfig {
        let mut host = host.clone();
        host.set_name(name).expect("a valid name");
        host
    }

    fn with_port(host: &HostConfig, port: u16) -> HostConfig {
        let mut host = host.clone();
        host.set_port(u32::from(port)).expect("a valid port");
        host
    }

    fn names(document: &ShelluneData) -> Vec<String> {
        let mut names: Vec<String> = document
            .shared()
            .hosts()
            .hosts()
            .iter()
            .map(|host| host.name().to_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn changes_to_different_records_merge_without_a_conflict() {
        let web = host("web", 22);
        let db = host("db", 22);
        let base = document(&[web.clone(), db.clone()]);
        let local = document(&[renamed(&web, "web-1"), db.clone()]);
        let new = host("cache", 22);
        let remote = document(&[web.clone(), with_port(&db, 2222), new]);
        let merge = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("the documents merge");
        assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
        let merged = merge.document.expect("nothing to answer");
        assert_eq!(names(&merged), vec!["cache", "db", "web-1"]);
        let db_port = merged
            .shared()
            .hosts()
            .hosts()
            .iter()
            .find(|host| host.name() == "db")
            .map(|host| host.port().get());
        assert_eq!(db_port, Some(2222));
    }

    #[test]
    fn different_changes_to_one_field_name_the_record_the_field_and_both_values() {
        let web = host("web", 22);
        let base = document(std::slice::from_ref(&web));
        let local = document(&[with_port(&web, 2200)]);
        let remote = document(&[with_port(&web, 2300)]);
        let merge = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("the documents merge");
        assert!(merge.document.is_none(), "an open conflict writes nothing");
        assert_eq!(merge.unanswered, 1);
        let conflict = &merge.conflicts[0];
        assert_eq!(conflict.section, ConflictSection::Host);
        assert_eq!(conflict.record.as_deref(), Some("web"));
        assert_eq!(conflict.field, "port");
        assert_eq!(conflict.local.as_deref(), Some("2200"));
        assert_eq!(conflict.remote.as_deref(), Some("2300"));

        let answers = BTreeMap::from([(conflict.key.clone(), MergeSide::Local)]);
        let answered = merge_documents(&base, &local, &remote, Platform::Linux, &answers)
            .expect("the documents merge");
        let merged = answered.document.expect("every conflict is answered");
        assert_eq!(merged.shared().hosts().hosts()[0].port().get(), 2200);
    }

    #[test]
    fn an_edit_against_a_deletion_is_a_conflict_about_the_whole_record() {
        let web = host("web", 22);
        let base = document(std::slice::from_ref(&web));
        let local = document(&[]);
        let remote = document(&[with_port(&web, 2222)]);
        let merge = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("the documents merge");
        assert_eq!(merge.conflicts.len(), 1);
        let conflict = &merge.conflicts[0];
        assert_eq!(conflict.record.as_deref(), Some("web"));
        assert_eq!(conflict.field, "");
        assert_eq!(conflict.local, None, "this machine deleted it");
        assert!(conflict.remote.is_some());

        let answers = BTreeMap::from([(conflict.key.clone(), MergeSide::Local)]);
        let merged = merge_documents(&base, &local, &remote, Platform::Linux, &answers)
            .expect("the documents merge")
            .document
            .expect("answered");
        assert!(names(&merged).is_empty(), "keeping the deletion deletes it");
    }

    #[test]
    fn the_same_change_on_both_sides_is_no_conflict() {
        let web = host("web", 22);
        let base = document(std::slice::from_ref(&web));
        let both = document(&[with_port(&web, 2222)]);
        let merge = merge_documents(&base, &both, &both, Platform::Linux, &BTreeMap::new())
            .expect("the documents merge");
        assert!(merge.conflicts.is_empty());
        assert!(merge.document.is_some());
    }

    #[test]
    fn a_conflict_key_is_stable_between_attempts() {
        let web = host("web", 22);
        let base = document(std::slice::from_ref(&web));
        let local = document(&[with_port(&web, 1)]);
        let remote = document(&[with_port(&web, 2)]);
        let first = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        let second = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert_eq!(first.conflicts, second.conflicts);
        assert!(first.conflicts[0].key.contains(&web.id().to_string()));
    }

    fn document_from_state(state: LocalState) -> ShelluneData {
        ShelluneData::export_from_vault(&state, &ExportOptions::new(Platform::Linux), None, None)
            .expect("the state exports")
            .document
    }

    #[test]
    fn note_scope_rebind_across_variants_conflicts_atomically_and_resolves_for_both_sides() {
        use shellune_core::{GroupPath, HostId, NoteBook, NoteScope};

        let host_a = HostId::new();
        let host_b = HostId::new();
        let group_prod = GroupPath::parse("Prod/Web").expect("path");

        // Case 1: Global -> Host(A) on local vs Global -> Group(Prod/Web) on remote.
        let mut base_notes = NoteBook::new();
        let note_id = base_notes
            .create("Runbook", [], NoteScope::Global, "echo ok", 100)
            .expect("created");
        let mut local_notes = base_notes.clone();
        local_notes
            .rebind_scope(note_id, NoteScope::Host { host_id: host_a }, 200)
            .expect("rebound");
        let mut remote_notes = base_notes.clone();
        remote_notes
            .rebind_scope(
                note_id,
                NoteScope::Group {
                    group_path: group_prod.clone(),
                },
                201,
            )
            .expect("rebound");

        let base = document_from_state(LocalState {
            notes: base_notes,
            ..LocalState::default()
        });
        let local = document_from_state(LocalState {
            notes: local_notes,
            ..LocalState::default()
        });
        let remote = document_from_state(LocalState {
            notes: remote_notes,
            ..LocalState::default()
        });

        let open = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert!(open.document.is_none());
        assert_eq!(open.conflicts.len(), 1, "{:?}", open.conflicts);
        assert_eq!(open.conflicts[0].section, ConflictSection::Note);
        assert_eq!(open.conflicts[0].field, "scope");

        for (side, expected) in [
            (MergeSide::Local, NoteScope::Host { host_id: host_a }),
            (
                MergeSide::Remote,
                NoteScope::Group {
                    group_path: group_prod,
                },
            ),
        ] {
            let answers = BTreeMap::from([(open.conflicts[0].key.clone(), side)]);
            let resolved = merge_documents(&base, &local, &remote, Platform::Linux, &answers)
                .expect("resolves cleanly")
                .document
                .expect("answered");
            let note = resolved.shared().notes().get(note_id).expect("note exists");
            assert_eq!(note.scope(), &expected);
            assert_eq!(note.updated_unix(), 201);
        }

        // Case 2: Host(A) -> Global on local vs Host(A) -> Host(B) on remote.
        let mut base_notes2 = NoteBook::new();
        let note_id2 = base_notes2
            .create(
                "Host Runbook",
                [],
                NoteScope::Host { host_id: host_a },
                "echo ok",
                100,
            )
            .expect("created");
        let mut local_notes2 = base_notes2.clone();
        local_notes2
            .rebind_scope(note_id2, NoteScope::Global, 210)
            .expect("rebound");
        let mut remote_notes2 = base_notes2.clone();
        remote_notes2
            .rebind_scope(note_id2, NoteScope::Host { host_id: host_b }, 211)
            .expect("rebound");

        let base2 = document_from_state(LocalState {
            notes: base_notes2,
            ..LocalState::default()
        });
        let local2 = document_from_state(LocalState {
            notes: local_notes2,
            ..LocalState::default()
        });
        let remote2 = document_from_state(LocalState {
            notes: remote_notes2,
            ..LocalState::default()
        });

        let open2 = merge_documents(&base2, &local2, &remote2, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert_eq!(open2.conflicts.len(), 1, "{:?}", open2.conflicts);
        assert_eq!(open2.conflicts[0].field, "scope");
        for (side, expected) in [
            (MergeSide::Local, NoteScope::Global),
            (MergeSide::Remote, NoteScope::Host { host_id: host_b }),
        ] {
            let answers = BTreeMap::from([(open2.conflicts[0].key.clone(), side)]);
            let resolved = merge_documents(&base2, &local2, &remote2, Platform::Linux, &answers)
                .expect("resolves cleanly")
                .document
                .expect("answered");
            assert_eq!(
                resolved
                    .shared()
                    .notes()
                    .get(note_id2)
                    .expect("note")
                    .scope(),
                &expected
            );
        }
    }

    #[test]
    fn ai_provider_http_to_https_vs_http_update_resolves_cleanly_for_both_sides() {
        use shellune_core::{AiProtocol, AiProviderBook};

        let mut base_providers = AiProviderBook::new();
        let id = base_providers
            .create(
                "LAN Gateway",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.1:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("created");
        let mut local_providers = base_providers.clone();
        local_providers
            .update(
                id,
                "LAN Gateway",
                AiProtocol::OpenAiCompatible,
                "https://api.example.com/v1",
                "llama3",
                false,
                false,
            )
            .expect("switched to https");
        let mut remote_providers = base_providers.clone();
        remote_providers
            .update(
                id,
                "LAN Gateway",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.2:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("updated http url");

        let base = document_from_state(LocalState {
            ai_providers: base_providers,
            ..LocalState::default()
        });
        let local = document_from_state(LocalState {
            ai_providers: local_providers,
            ..LocalState::default()
        });
        let remote = document_from_state(LocalState {
            ai_providers: remote_providers,
            ..LocalState::default()
        });

        let open = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert!(open.document.is_none());
        assert_eq!(open.conflicts.len(), 1, "{:?}", open.conflicts);
        assert_eq!(open.conflicts[0].section, ConflictSection::AiProvider);
        assert_eq!(open.conflicts[0].field, "base_url");

        // Choosing the confirmed non-loopback http:// side preserves allow_insecure_http: true.
        let pick_remote = BTreeMap::from([(open.conflicts[0].key.clone(), MergeSide::Remote)]);
        let merged_remote = merge_documents(&base, &local, &remote, Platform::Linux, &pick_remote)
            .expect("remote http choice validates")
            .document
            .expect("answered");
        let provider = merged_remote
            .shared()
            .ai_providers()
            .get(id)
            .expect("provider");
        assert_eq!(provider.base_url(), "http://10.0.0.2:8080/v1");
        assert!(provider.allow_insecure_http());

        // Choosing the https:// side clears allow_insecure_http.
        let pick_local = BTreeMap::from([(open.conflicts[0].key.clone(), MergeSide::Local)]);
        let merged_local = merge_documents(&base, &local, &remote, Platform::Linux, &pick_local)
            .expect("local https choice validates")
            .document
            .expect("answered");
        let provider = merged_local
            .shared()
            .ai_providers()
            .get(id)
            .expect("provider");
        assert_eq!(provider.base_url(), "https://api.example.com/v1");
        assert!(!provider.allow_insecure_http());
    }

    #[test]
    fn disjoint_note_edits_with_different_timestamps_and_tag_removal_auto_merge() {
        use shellune_core::{NoteBook, NoteScope};

        let mut base_notes = NoteBook::new();
        let id = base_notes
            .create(
                "Old Title",
                ["ops".to_owned()],
                NoteScope::Global,
                "old body",
                100,
            )
            .expect("created");

        let mut local_notes = base_notes.clone();
        local_notes
            .update(id, "New Title", [], NoteScope::Global, "old body", 200)
            .expect("local edit removes last tag and renames title");

        let mut remote_notes = base_notes.clone();
        remote_notes
            .update(
                id,
                "Old Title",
                ["ops".to_owned(), "linux".to_owned()],
                NoteScope::Global,
                "new body",
                205,
            )
            .expect("remote edit changes body and adds linux tag");

        let base = document_from_state(LocalState {
            notes: base_notes,
            ..LocalState::default()
        });
        let local = document_from_state(LocalState {
            notes: local_notes,
            ..LocalState::default()
        });
        let remote = document_from_state(LocalState {
            notes: remote_notes,
            ..LocalState::default()
        });

        let merge = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
        let merged = merge.document.expect("auto-merged");
        let note = merged.shared().notes().get(id).expect("note");
        assert_eq!(note.title(), "New Title");
        assert_eq!(note.body(), "new body");
        assert_eq!(note.tags(), &["linux"]);
        assert_eq!(note.updated_unix(), 205);
    }

    #[test]
    fn concurrent_note_pin_and_body_edit_auto_merge_in_three_way_merge() {
        use shellune_core::{NoteBook, NoteScope};

        let mut base_notes = NoteBook::new();
        let id = base_notes
            .create(
                "Checklist",
                ["ops".to_owned()],
                NoteScope::Global,
                "- [ ] step 1",
                100,
            )
            .expect("created");

        let mut local_notes = base_notes.clone();
        local_notes.set_pinned(id, true, 150).expect("local pins");

        let mut remote_notes = base_notes.clone();
        remote_notes
            .toggle_task_line(id, 0, 160)
            .expect("remote toggles task");

        let base = document_from_state(LocalState {
            notes: base_notes,
            ..LocalState::default()
        });
        let local = document_from_state(LocalState {
            notes: local_notes,
            ..LocalState::default()
        });
        let remote = document_from_state(LocalState {
            notes: remote_notes,
            ..LocalState::default()
        });

        let merge = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges");
        assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
        let merged = merge.document.expect("auto-merged");
        let note = merged.shared().notes().get(id).expect("note");
        assert!(note.pinned());
        assert_eq!(note.body(), "- [x] step 1");
        assert_eq!(note.updated_unix(), 160);

        // Unpinning on local while renaming title on remote also merges cleanly.
        let mut pinned_base = merged.shared().notes().clone();
        let mut local_unpin = pinned_base.clone();
        local_unpin.set_pinned(id, false, 200).expect("unpinned");
        let mut remote_rename = pinned_base.clone();
        remote_rename
            .update(
                id,
                "Checklist v2",
                ["ops".to_owned()],
                NoteScope::Global,
                "- [x] step 1",
                210,
            )
            .expect("renamed");
        let _ = &mut pinned_base;

        let merge2 = merge_documents(
            &document_from_state(LocalState {
                notes: pinned_base,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                notes: local_unpin,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                notes: remote_rename,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("merges unpin");
        assert!(merge2.conflicts.is_empty(), "{:?}", merge2.conflicts);
        let note2 = merge2
            .document
            .expect("merged2")
            .shared()
            .notes()
            .get(id)
            .expect("note")
            .clone();
        assert!(!note2.pinned());
        assert_eq!(note2.title(), "Checklist v2");
        assert_eq!(note2.updated_unix(), 210);
    }

    #[test]
    fn known_hosts_three_way_merges_distinct_algorithms_and_conflicts_on_same_algorithm() {
        use crate::trust::{HostKey, HostTrust, TRUST_FORMAT_VERSION};

        let make_key = |alg: &str, seed: u8| {
            let fp = shellune_core::sha256_fingerprint(&[seed; 32]).expect("fp");
            HostKey::new(alg, fp, format!("{alg} AAAA-{seed}")).expect("key")
        };
        let rsa = make_key("ssh-rsa", 1);
        let ed = make_key("ssh-ed25519", 2);
        let ed_other = make_key("ssh-ed25519", 3);

        // Both sides start empty (v1); local adds ssh-rsa (v1), remote adds ssh-ed25519 (v1).
        // Merged known_hosts must cleanly hold both algorithms and bump version dynamically to v2!
        let base = document_from_state(LocalState::default());
        let mut local_trust = HostTrust::new();
        local_trust
            .accept("web.example", 22, &rsa, 10)
            .expect("rsa");
        let mut remote_trust = HostTrust::new();
        remote_trust.accept("web.example", 22, &ed, 20).expect("ed");

        let merge = merge_documents(
            &base,
            &document_from_state(LocalState {
                known_hosts: local_trust,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                known_hosts: remote_trust.clone(),
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("merges distinct algorithms");
        assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
        let merged = merge.document.expect("merged");
        assert_eq!(
            merged.shared().known_hosts().version(),
            TRUST_FORMAT_VERSION
        );
        assert_eq!(
            merged
                .shared()
                .known_hosts()
                .entries_for("web.example", 22)
                .len(),
            2
        );

        // Same key identity accepted independently at different accepted_unix timestamps
        // merges cleanly without conflict, deterministically keeping the earlier timestamp.
        let mut local_same_key = HostTrust::new();
        local_same_key
            .accept("web.example", 22, &ed, 12)
            .expect("ed at 12");
        let same_key_merge = merge_documents(
            &base,
            &document_from_state(LocalState {
                known_hosts: local_same_key,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                known_hosts: remote_trust.clone(),
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("identical key merges without conflict");
        assert!(
            same_key_merge.conflicts.is_empty(),
            "identical keys with different accepted_unix must not conflict: {:?}",
            same_key_merge.conflicts
        );
        let merged_same = same_key_merge.document.expect("merged");
        let kept = merged_same
            .shared()
            .known_hosts()
            .entry_for("web.example", 22, "ssh-ed25519")
            .expect("entry");
        assert_eq!(kept.fingerprint(), ed.fingerprint);
        assert_eq!(kept.public_key(), ed.public_key);
        assert_eq!(kept.accepted_unix(), 12);

        // Same algorithm with differing fingerprints on local vs remote raises ONE atomic
        // record-level KnownHost conflict (never split across fingerprint/public_key/accepted_unix).
        let mut local_conflict = HostTrust::new();
        local_conflict
            .accept("web.example", 22, &ed_other, 30)
            .expect("ed_other");
        let conflict_merge = merge_documents(
            &base,
            &document_from_state(LocalState {
                known_hosts: local_conflict.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                known_hosts: remote_trust.clone(),
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("conflict detection");
        assert!(conflict_merge.document.is_none());
        assert_eq!(
            conflict_merge.conflicts.len(),
            1,
            "differing host keys must produce a single atomic conflict: {:?}",
            conflict_merge.conflicts
        );
        let conflict = &conflict_merge.conflicts[0];
        assert_eq!(conflict.section, ConflictSection::KnownHost);
        assert_eq!(
            conflict.record.as_deref(),
            Some("web.example:22 (ssh-ed25519)")
        );
        assert_eq!(conflict.field, "");

        // Answering the single conflict resolves fingerprint, public_key, and accepted_unix together.
        let chosen_local = merge_documents(
            &base,
            &document_from_state(LocalState {
                known_hosts: local_conflict,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                known_hosts: remote_trust,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::from([(conflict.key.clone(), MergeSide::Local)]),
        )
        .expect("resolved");
        let resolved_doc = chosen_local.document.expect("resolved doc");
        let resolved_entry = resolved_doc
            .shared()
            .known_hosts()
            .entry_for("web.example", 22, "ssh-ed25519")
            .expect("entry");
        assert_eq!(resolved_entry.fingerprint(), ed_other.fingerprint);
        assert_eq!(resolved_entry.public_key(), ed_other.public_key);
        assert_eq!(resolved_entry.accepted_unix(), 30);
    }

    #[test]
    fn three_way_merge_handles_provider_models_rules_slash_templates_and_note_templates() {
        use shellune_core::{AiProtocol, AiProviderBook, AiReasoningEffort, HostId, NoteBook};

        let host_a = HostId::new();
        let host_b = HostId::new();

        // Base v0.6.2-like state: 1 provider with no models/rules/slash templates, empty NoteBook.
        let mut base_providers = AiProviderBook::new();
        let provider_id = base_providers
            .create(
                "OpenAI",
                AiProtocol::OpenAiCompatible,
                "https://api.openai.com/v1",
                "gpt-4.1",
                false,
                true,
            )
            .expect("provider");
        let base_notes = NoteBook::new();
        let base = document_from_state(LocalState {
            ai_providers: base_providers.clone(),
            notes: base_notes.clone(),
            ..LocalState::default()
        });

        // Local adds model A, host_a rule, slash template A, temperature, and note template A.
        let mut local_providers = base_providers.clone();
        local_providers
            .set_provider_models(provider_id, ["gpt-4.1-mini".to_owned()])
            .expect("local models");
        local_providers
            .set_provider_options(provider_id, Some(0.2), None, Some(AiReasoningEffort::Low))
            .expect("local options");
        local_providers
            .set_host_system_prompt(host_a, "Rule for host A")
            .expect("host_a rule");
        let slash_a = local_providers
            .create_slash_template("logs", "Check Logs", "Inspect journald logs.")
            .expect("slash A");
        let mut local_notes = base_notes.clone();
        let tpl_a = local_notes
            .create_template("Incident", "Inc: {{svc}}", ["ops".to_owned()], "## Steps\n")
            .expect("tpl A");

        // Remote adds model B, host_b rule, slash template B, max_output_limit, global rule, and note template B.
        let mut remote_providers = base_providers;
        remote_providers
            .set_provider_models(provider_id, ["o3-mini".to_owned()])
            .expect("remote models");
        remote_providers
            .set_provider_options(provider_id, None, Some(8192), None)
            .expect("remote options");
        remote_providers
            .set_global_system_prompt(Some("Always verify before restarting.".to_owned()))
            .expect("global rule");
        remote_providers
            .set_host_system_prompt(host_b, "Rule for host B")
            .expect("host_b rule");
        let slash_b = remote_providers
            .create_slash_template("disk", "Disk Space", "Run df -h.")
            .expect("slash B");
        let mut remote_notes = base_notes;
        let tpl_b = remote_notes
            .create_template(
                "Deploy",
                "Deploy {{app}}",
                ["release".to_owned()],
                "## Rollout\n",
            )
            .expect("tpl B");

        let merged = merge_documents(
            &base,
            &document_from_state(LocalState {
                ai_providers: local_providers,
                notes: local_notes,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                ai_providers: remote_providers,
                notes: remote_notes,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("clean three-way merge");
        assert!(
            merged.conflicts.is_empty(),
            "disjoint edits should auto-merge cleanly: {:?}",
            merged.conflicts
        );
        let doc = merged.document.expect("merged doc");
        let p = doc
            .shared()
            .ai_providers()
            .get(provider_id)
            .expect("provider");
        assert!(p.models().contains(&"gpt-4.1-mini".to_owned()));
        assert!(p.models().contains(&"o3-mini".to_owned()));
        assert_eq!(p.temperature(), Some(0.2));
        assert_eq!(p.max_output_limit(), Some(8192));
        assert_eq!(p.reasoning_effort(), Some(AiReasoningEffort::Low));
        assert_eq!(
            doc.shared().ai_providers().global_system_prompt(),
            Some("Always verify before restarting.")
        );
        assert_eq!(
            doc.shared().ai_providers().host_system_prompt(host_a),
            Some("Rule for host A")
        );
        assert_eq!(
            doc.shared().ai_providers().host_system_prompt(host_b),
            Some("Rule for host B")
        );
        assert!(
            doc.shared()
                .ai_providers()
                .get_slash_template(&slash_a)
                .is_some()
        );
        assert!(
            doc.shared()
                .ai_providers()
                .get_slash_template(&slash_b)
                .is_some()
        );
        assert!(doc.shared().notes().get_template(&tpl_a).is_some());
        assert!(doc.shared().notes().get_template(&tpl_b).is_some());

        // Concurrent conflicting edit to the SAME host_id rule produces a conflict (no duplicate host_id).
        let mut base2 = doc.shared().ai_providers().clone();
        base2
            .set_host_system_prompt(host_a, "Original host A rule")
            .expect("base host A");
        let mut local2 = base2.clone();
        local2
            .set_host_system_prompt(host_a, "Local host A rule")
            .expect("local host A");
        let mut remote2 = base2.clone();
        remote2
            .set_host_system_prompt(host_a, "Remote host A rule")
            .expect("remote host A");
        let conflict = merge_documents(
            &document_from_state(LocalState {
                ai_providers: base2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                ai_providers: local2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                ai_providers: remote2,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("detects conflict");
        assert!(conflict.document.is_none());
        assert_eq!(conflict.conflicts.len(), 1);
        assert_eq!(conflict.conflicts[0].section, ConflictSection::AiProvider);
    }

    #[test]
    fn concurrent_same_command_slash_templates_emit_resolvable_conflict_and_identical_auto_merges()
    {
        use shellune_core::AiProviderBook;

        let base_providers = AiProviderBook::new();
        let base = document_from_state(LocalState {
            ai_providers: base_providers.clone(),
            ..LocalState::default()
        });

        // Both devices independently create /triage with different content, plus identical /diag.
        let mut local_providers = base_providers.clone();
        let local_triage = local_providers
            .create_slash_template("triage", "Local Triage", "Inspect local logs")
            .expect("local triage");
        local_providers
            .create_slash_template("diag", "Diagnostics", "Run uname -a")
            .expect("local diag");

        let mut remote_providers = base_providers;
        let remote_triage = remote_providers
            .create_slash_template("/TRIAGE", "Remote Triage", "Inspect remote metrics")
            .expect("remote triage");
        let remote_diag = remote_providers
            .create_slash_template("diag", "Diagnostics", "Run uname -a")
            .expect("remote diag");

        let local_doc = document_from_state(LocalState {
            ai_providers: local_providers,
            ..LocalState::default()
        });
        let remote_doc = document_from_state(LocalState {
            ai_providers: remote_providers,
            ..LocalState::default()
        });

        // Unanswered merge reports 1 user-resolvable conflict for /triage (identical /diag auto-merges).
        let pending = merge_documents(
            &base,
            &local_doc,
            &remote_doc,
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("must return conflict rather than PortableError::Corrupt");
        assert!(pending.document.is_none());
        assert_eq!(pending.unanswered, 1);
        assert_eq!(pending.conflicts.len(), 1, "{:?}", pending.conflicts);
        let conflict = &pending.conflicts[0];
        assert_eq!(conflict.section, ConflictSection::AiProvider);
        assert_eq!(conflict.record.as_deref(), Some("/triage"));
        assert_eq!(conflict.field, "");

        // Answering Local keeps local's /triage and one /diag without validation errors.
        let chose_local = merge_documents(
            &base,
            &local_doc,
            &remote_doc,
            Platform::Linux,
            &BTreeMap::from([(conflict.key.clone(), MergeSide::Local)]),
        )
        .expect("local resolution merges cleanly");
        let local_merged = chose_local.document.expect("merged doc");
        let local_book = local_merged.shared().ai_providers();
        assert_eq!(local_book.slash_templates().len(), 2);
        assert!(local_book.get_slash_template(&local_triage).is_some());
        assert!(local_book.get_slash_template(&remote_triage).is_none());
        assert!(local_book.get_slash_template(&remote_diag).is_some());

        // Answering Remote keeps remote's /triage and one /diag without validation errors.
        let chose_remote = merge_documents(
            &base,
            &local_doc,
            &remote_doc,
            Platform::Linux,
            &BTreeMap::from([(conflict.key.clone(), MergeSide::Remote)]),
        )
        .expect("remote resolution merges cleanly");
        let remote_merged = chose_remote.document.expect("merged doc");
        let remote_book = remote_merged.shared().ai_providers();
        assert_eq!(remote_book.slash_templates().len(), 2);
        assert!(remote_book.get_slash_template(&remote_triage).is_some());
        assert!(remote_book.get_slash_template(&local_triage).is_none());
        assert!(remote_book.get_slash_template(&remote_diag).is_some());
    }

    #[test]
    fn dynamic_book_versions_auto_resolve_across_disjoint_three_way_edits() {
        use shellune_core::{
            ConnectionRecord, Endpoint, ForwardBook, ForwardRule, ProxyConfig, ProxyKind,
            RdpConfig, SnippetBook, SnippetSendMode,
        };

        // 1. Hosts: v1 -> v2 (proxy on host A) vs v1 -> v3 (tags on host B + audio on RDP).
        let host_a = host("alpha", 22);
        let host_b = host("beta", 22);
        let rdp = RdpConfig::new("win", "10.0.0.20", None::<String>).expect("rdp");
        let rdp_id = rdp.id();
        let mut base_hosts = HostBook::new();
        base_hosts.insert(host_a.clone()).expect("a");
        base_hosts.insert(host_b.clone()).expect("b");
        base_hosts
            .insert_connection(ConnectionRecord::Rdp(rdp.clone()))
            .expect("rdp");
        assert_eq!(base_hosts.effective_version(), 1);

        let mut local_hosts_v2 = base_hosts.clone();
        let mut host_a_proxy = host_a.clone();
        host_a_proxy
            .set_proxy(Some(
                ProxyConfig::new(ProxyKind::Socks5, "127.0.0.1", 1080).expect("proxy"),
            ))
            .expect("set proxy");
        local_hosts_v2
            .update(host_a_proxy.clone(), host_a.id())
            .expect("update a");
        assert_eq!(local_hosts_v2.effective_version(), 2);

        let mut remote_hosts_v3 = base_hosts.clone();
        let mut host_b_tagged = host_b.clone();
        host_b_tagged.set_tags(["prod", "web"]).expect("tags");
        remote_hosts_v3
            .update(host_b_tagged.clone(), host_b.id())
            .expect("update b");
        let mut rdp_audio = rdp.clone();
        rdp_audio.set_audio(true);
        remote_hosts_v3
            .update_connection(ConnectionRecord::Rdp(rdp_audio), rdp_id)
            .expect("update rdp");
        assert_eq!(remote_hosts_v3.effective_version(), 3);

        let hosts_v1_merge = merge_documents(
            &document_from_state(LocalState {
                hosts: base_hosts.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                hosts: local_hosts_v2.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                hosts: remote_hosts_v3,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("v1->v2 vs v1->v3 hosts merge succeeds");
        assert!(
            hosts_v1_merge.conflicts.is_empty(),
            "unexpected conflicts: {:?}",
            hosts_v1_merge.conflicts
        );
        let merged_hosts_doc = hosts_v1_merge.document.expect("merged hosts doc");
        assert_eq!(merged_hosts_doc.shared().hosts().effective_version(), 3);
        assert!(
            merged_hosts_doc
                .shared()
                .hosts()
                .host(host_a.id())
                .expect("a")
                .proxy()
                .is_some()
        );
        assert_eq!(
            merged_hosts_doc
                .shared()
                .hosts()
                .host(host_b.id())
                .expect("b")
                .tags(),
            &["prod", "web"]
        );
        assert!(
            merged_hosts_doc
                .shared()
                .hosts()
                .connection(rdp_id)
                .expect("rdp")
                .audio()
        );

        // 2. Hosts: v2 -> v1 (local clears only proxy) vs v2 -> v3 (remote tags host B).
        let base_hosts_v2 = local_hosts_v2;
        let local_hosts_v1 = base_hosts;
        let mut remote_hosts_v2_to_v3 = base_hosts_v2.clone();
        remote_hosts_v2_to_v3
            .update(host_b_tagged, host_b.id())
            .expect("update b");
        assert_eq!(base_hosts_v2.effective_version(), 2);
        assert_eq!(local_hosts_v1.effective_version(), 1);
        assert_eq!(remote_hosts_v2_to_v3.effective_version(), 3);

        let hosts_v2_merge = merge_documents(
            &document_from_state(LocalState {
                hosts: base_hosts_v2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                hosts: local_hosts_v1,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                hosts: remote_hosts_v2_to_v3,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("v2->v1 vs v2->v3 hosts merge succeeds");
        assert!(
            hosts_v2_merge.conflicts.is_empty(),
            "unexpected conflicts: {:?}",
            hosts_v2_merge.conflicts
        );
        let merged_hosts_v2_doc = hosts_v2_merge.document.expect("merged doc");
        assert_eq!(merged_hosts_v2_doc.shared().hosts().effective_version(), 3);
        assert!(
            merged_hosts_v2_doc
                .shared()
                .hosts()
                .host(host_a.id())
                .expect("a")
                .proxy()
                .is_none()
        );
        assert_eq!(
            merged_hosts_v2_doc
                .shared()
                .hosts()
                .host(host_b.id())
                .expect("b")
                .tags(),
            &["prod", "web"]
        );

        // 3. Snippets: v1 -> v2 (tags on snippet A) vs v1 -> v3 (line-by-line on snippet B).
        let mut base_snippets = SnippetBook::new();
        let snip_a = base_snippets.create("check", "uptime").expect("a");
        let snip_b = base_snippets.create("deploy", "step1\nstep2").expect("b");
        assert_eq!(base_snippets.effective_version(), 1);

        let mut local_snippets_v2 = base_snippets.clone();
        local_snippets_v2
            .set_labels(snip_a, ["ops"], None)
            .expect("tag a");
        assert_eq!(local_snippets_v2.effective_version(), 2);

        let mut remote_snippets_v3 = base_snippets.clone();
        remote_snippets_v3
            .set_send_options(snip_b, SnippetSendMode::LineByLine, Some(250))
            .expect("send options b");
        assert_eq!(remote_snippets_v3.effective_version(), 3);

        let snippets_v1_merge = merge_documents(
            &document_from_state(LocalState {
                snippets: base_snippets.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                snippets: local_snippets_v2.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                snippets: remote_snippets_v3,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("v1->v2 vs v1->v3 snippets merge succeeds");
        assert!(
            snippets_v1_merge.conflicts.is_empty(),
            "unexpected conflicts: {:?}",
            snippets_v1_merge.conflicts
        );
        let merged_snippets = snippets_v1_merge.document.expect("merged snippets");
        assert_eq!(merged_snippets.shared().snippets().version(), 3);
        assert_eq!(merged_snippets.shared().snippets().effective_version(), 3);
        assert_eq!(
            merged_snippets
                .shared()
                .snippets()
                .get(snip_a)
                .expect("a")
                .tags(),
            &["ops"]
        );
        assert_eq!(
            merged_snippets
                .shared()
                .snippets()
                .get(snip_b)
                .expect("b")
                .send_mode(),
            SnippetSendMode::LineByLine
        );
        assert_eq!(
            merged_snippets
                .shared()
                .snippets()
                .get(snip_b)
                .expect("b")
                .line_delay_ms(),
            250
        );

        // 4. Snippets: v2 -> v1 (local removes tags) vs v2 -> v3 (remote adds line-by-line).
        let base_snippets_v2 = local_snippets_v2;
        let local_snippets_v1 = base_snippets;
        let mut remote_snippets_v2_to_v3 = base_snippets_v2.clone();
        remote_snippets_v2_to_v3
            .set_send_options(snip_b, SnippetSendMode::LineByLine, Some(300))
            .expect("send options b");

        let snippets_v2_merge = merge_documents(
            &document_from_state(LocalState {
                snippets: base_snippets_v2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                snippets: local_snippets_v1,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                snippets: remote_snippets_v2_to_v3,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("v2->v1 vs v2->v3 snippets merge succeeds");
        assert!(
            snippets_v2_merge.conflicts.is_empty(),
            "unexpected conflicts: {:?}",
            snippets_v2_merge.conflicts
        );
        let merged_snippets_v2 = snippets_v2_merge.document.expect("merged");
        assert_eq!(merged_snippets_v2.shared().snippets().version(), 3);
        assert!(
            merged_snippets_v2
                .shared()
                .snippets()
                .get(snip_a)
                .expect("a")
                .tags()
                .is_empty()
        );
        assert_eq!(
            merged_snippets_v2
                .shared()
                .snippets()
                .get(snip_b)
                .expect("b")
                .line_delay_ms(),
            300
        );

        // 5. Forwards: v1 -> v2 (local enables auto_start on rule A) vs v1 -> v1/v2
        // (remote edits rule B), plus v2 downgrade back to v1 when both sides clear auto_start.
        let rule_a = ForwardRule::local(
            host_a.id(),
            Endpoint::loopback(8080).expect("listen"),
            Endpoint::new("db.internal", 5432).expect("target"),
        );
        let rule_b = ForwardRule::dynamic(host_b.id(), Endpoint::loopback(1080).expect("listen"));
        let mut base_forwards = ForwardBook::new();
        base_forwards.insert(rule_a.clone()).expect("a");
        base_forwards.insert(rule_b.clone()).expect("b");
        assert_eq!(base_forwards.effective_version(), 1);

        let mut local_forwards_v2 = base_forwards.clone();
        local_forwards_v2
            .update(rule_a.clone().with_auto_start(true))
            .expect("auto_start a");
        let mut remote_forwards_v2 = base_forwards.clone();
        remote_forwards_v2
            .update(
                rule_b
                    .clone()
                    .with_auto_start(true)
                    .with_label(Some("socks")),
            )
            .expect("auto_start b");

        let forwards_merge = merge_documents(
            &document_from_state(LocalState {
                forwards: base_forwards.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                forwards: local_forwards_v2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                forwards: remote_forwards_v2,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("forwards v1->v2 merge succeeds");
        assert!(
            forwards_merge.conflicts.is_empty(),
            "unexpected conflicts: {:?}",
            forwards_merge.conflicts
        );
        let merged_forwards = forwards_merge.document.expect("merged forwards");
        assert_eq!(merged_forwards.shared().forwards().version(), 2);
        assert_eq!(merged_forwards.shared().forwards().effective_version(), 2);
        assert!(
            merged_forwards
                .shared()
                .forwards()
                .rule(rule_a.id())
                .expect("a")
                .auto_start()
        );
        assert!(
            merged_forwards
                .shared()
                .forwards()
                .rule(rule_b.id())
                .expect("b")
                .auto_start()
        );

        // Both sides independently clear the last remaining auto_start flags:
        // merged forwards book settles cleanly back to version 1.
        let mut base_both_v2 = ForwardBook::new();
        base_both_v2
            .insert(rule_a.clone().with_auto_start(true))
            .expect("a");
        base_both_v2
            .insert(rule_b.clone().with_auto_start(true))
            .expect("b");
        let mut local_clear_a = base_both_v2.clone();
        local_clear_a
            .update(rule_a.clone().with_auto_start(false))
            .expect("clear a");
        let mut remote_clear_b = base_both_v2.clone();
        remote_clear_b
            .update(rule_b.clone().with_auto_start(false))
            .expect("clear b");

        let downgrade_merge = merge_documents(
            &document_from_state(LocalState {
                forwards: base_both_v2,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                forwards: local_clear_a,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                forwards: remote_clear_b,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("forwards downgrade merge succeeds");
        assert!(downgrade_merge.conflicts.is_empty());
        let downgraded = downgrade_merge.document.expect("merged");
        assert_eq!(downgraded.shared().forwards().version(), 1);
        assert_eq!(downgraded.shared().forwards().effective_version(), 1);
    }

    #[test]
    fn platform_ui_density_and_terminal_padding_merge_disjointly_and_conflict_explicitly() {
        let mut base_state = LocalState::default();
        base_state.preferences.ui_density = Some("auto".to_owned());
        base_state.preferences.terminal_padding = Some("regular".to_owned());

        let mut local_state = base_state.clone();
        local_state.preferences.ui_density = Some("compact".to_owned());

        let mut remote_state = base_state.clone();
        remote_state.preferences.terminal_padding = Some("relaxed".to_owned());

        let base = document_from_state(base_state.clone());
        let local = document_from_state(local_state);
        let remote = document_from_state(remote_state);

        // Disjoint edits to ui_density (local) and terminal_padding (remote) merge cleanly.
        let merged = merge_documents(&base, &local, &remote, Platform::Linux, &BTreeMap::new())
            .expect("merges cleanly");
        assert!(merged.conflicts.is_empty(), "{:?}", merged.conflicts);
        let section = merged
            .document
            .expect("document")
            .platform(Platform::Linux)
            .expect("linux section");
        assert_eq!(section.ui_density.as_deref(), Some("compact"));
        assert_eq!(section.terminal_padding.as_deref(), Some("relaxed"));

        // Conflicting edits to ui_density emit a ThisPlatform conflict.
        let mut remote_conflict_state = base_state;
        remote_conflict_state.preferences.ui_density = Some("comfortable".to_owned());
        let remote_conflict = document_from_state(remote_conflict_state);
        let open = merge_documents(
            &base,
            &local,
            &remote_conflict,
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("detects conflict");
        assert!(open.document.is_none());
        assert_eq!(open.conflicts.len(), 1);
        assert_eq!(open.conflicts[0].section, ConflictSection::ThisPlatform);
        assert_eq!(open.conflicts[0].field, "ui_density");
    }
}
