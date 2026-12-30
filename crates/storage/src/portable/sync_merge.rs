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
    is_tagged_enum_mismatch, normalize_ai_providers, normalize_groups, normalize_note_tags,
    repair_ai_providers, repair_groups, repair_hosts, repair_known_hosts_version,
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
        if let Some(groups) = shared.get_mut("groups") {
            normalize_groups(groups);
        }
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
                let is_group_defaults = is_group_defaults_entry(path);
                for key in keys {
                    if is_group_defaults && matches!(key.as_str(), "proxy" | "proxy_command") {
                        continue;
                    }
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
                if is_group_defaults {
                    self.merge_group_transport(path, base, local_map, remote_map, &mut out);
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

    /// Merges the mutually exclusive `(proxy, proxy_command)` pair of one
    /// `GroupDefaults` object in a single round so concurrent switches or edits
    /// between `proxy` and `proxy_command` never spawn a second-round conflict
    /// or duplicate conflict keys.
    fn merge_group_transport(
        &mut self,
        path: &mut Vec<Segment>,
        base: Option<&Map<String, Value>>,
        local_map: &Map<String, Value>,
        remote_map: &Map<String, Value>,
        out: &mut Map<String, Value>,
    ) {
        let base_proxy = base.and_then(|map| map.get("proxy"));
        let base_cmd = base.and_then(|map| map.get("proxy_command"));
        let local_proxy = local_map.get("proxy");
        let local_cmd = local_map.get("proxy_command");
        let remote_proxy = remote_map.get("proxy");
        let remote_cmd = remote_map.get("proxy_command");

        // When both sides agree on the transport pair, or one side left it as
        // base had it, take the other side's transport atomically.
        if (local_proxy, local_cmd) == (remote_proxy, remote_cmd)
            || (local_proxy, local_cmd) == (base_proxy, base_cmd)
        {
            if let Some(proxy) = remote_proxy {
                out.insert("proxy".to_owned(), proxy.clone());
            } else if let Some(cmd) = remote_cmd {
                out.insert("proxy_command".to_owned(), cmd.clone());
            }
            return;
        }
        if (remote_proxy, remote_cmd) == (base_proxy, base_cmd) {
            if let Some(proxy) = local_proxy {
                out.insert("proxy".to_owned(), proxy.clone());
            } else if let Some(cmd) = local_cmd {
                out.insert("proxy_command".to_owned(), cmd.clone());
            }
            return;
        }

        // Both sides changed transport. If they disagree across proxy vs
        // proxy_command (including one switching kinds while the other edited or
        // cleared), emit one atomic mutually exclusive conflict under `proxy`.
        let kind_crossed = (local_proxy.is_some() && remote_cmd.is_some())
            || (local_cmd.is_some() && remote_proxy.is_some())
            || (base_proxy.is_some() && (local_cmd.is_some() || remote_cmd.is_some()))
            || (base_cmd.is_some() && (local_proxy.is_some() || remote_proxy.is_some()));
        if kind_crossed {
            let local_transport = local_proxy.or(local_cmd);
            let remote_transport = remote_proxy.or(remote_cmd);
            path.push(Segment::Key("proxy".to_owned()));
            let key = path_key(path);
            let answer = self.answers.get(&key).copied();
            let _ = self.conflict(path, local_transport, remote_transport);
            path.pop();
            match answer {
                Some(MergeSide::Local) => {
                    if let Some(proxy) = local_proxy {
                        out.insert("proxy".to_owned(), proxy.clone());
                    } else if let Some(cmd) = local_cmd {
                        out.insert("proxy_command".to_owned(), cmd.clone());
                    }
                }
                Some(MergeSide::Remote) | None => {
                    if let Some(proxy) = remote_proxy {
                        out.insert("proxy".to_owned(), proxy.clone());
                    } else if let Some(cmd) = remote_cmd {
                        out.insert("proxy_command".to_owned(), cmd.clone());
                    }
                }
            }
            return;
        }

        // Otherwise only one transport kind is present across base, local, and
        // remote; merge that field normally so disjoint edits inside `proxy`
        // still auto-merge field by field.
        if local_proxy.is_some() || remote_proxy.is_some() {
            path.push(Segment::Key("proxy".to_owned()));
            if let Some(value) = self.merge(path, base_proxy, local_proxy, remote_proxy) {
                out.insert("proxy".to_owned(), value);
            }
            path.pop();
        } else if local_cmd.is_some() || remote_cmd.is_some() {
            path.push(Segment::Key("proxy_command".to_owned()));
            if let Some(value) = self.merge(path, base_cmd, local_cmd, remote_cmd) {
                out.insert("proxy_command".to_owned(), value);
            }
            path.pop();
        }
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
/// (`hosts`, `groups`, `snippets`, `forwards`, or `known_hosts`).
fn is_dynamic_book_version(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(book),
            Segment::Key(version),
        ] if shared == "shared"
            && matches!(
                book.as_str(),
                "hosts" | "groups" | "snippets" | "forwards" | "known_hosts"
            )
            && version == "version"
    )
}

/// Whether `path` points at `/shared/groups/defaults`.
fn is_group_defaults_list(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(groups),
            Segment::Key(defaults),
        ] if shared == "shared" && groups == "groups" && defaults == "defaults"
    )
}

/// The `path` key of a group-defaults record inside `/shared/groups/defaults`.
fn group_defaults_record_id(value: &Value) -> Option<String> {
    let path = value.as_object()?.get("path")?;
    path.is_string().then(|| path.to_string())
}

/// Whether `path` points at one group's `GroupDefaults` object inside
/// `/shared/groups/defaults/[<path>]/defaults`.
fn is_group_defaults_entry(path: &[Segment]) -> bool {
    matches!(
        path,
        [
            Segment::Key(shared),
            Segment::Key(groups),
            Segment::Key(defaults_list),
            Segment::Record { .. },
            Segment::Key(defaults_obj),
        ] if shared == "shared"
            && groups == "groups"
            && defaults_list == "defaults"
            && defaults_obj == "defaults"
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
/// `path` for `/shared/groups/defaults`, and plain `id` fields elsewhere.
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
    if is_group_defaults_list(path) {
        let ids: Vec<String> = list
            .iter()
            .map(group_defaults_record_id)
            .collect::<Option<_>>()?;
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
    if object.contains_key("defaults")
        && let Some(path) = object.get("path").and_then(Value::as_str)
        && !path.trim().is_empty()
    {
        return Some(path.to_owned());
    }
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
    if let [
        Segment::Key(shared),
        Segment::Key(groups),
        Segment::Key(defaults_list),
        Segment::Record { label, .. },
        rest @ ..,
    ] = path
        && shared == "shared"
        && groups == "groups"
        && defaults_list == "defaults"
    {
        let field_segments = match rest {
            [Segment::Key(inner), tail @ ..] if inner == "defaults" => tail,
            other => other,
        };
        let field = field_segments
            .iter()
            .map(|segment| match segment {
                Segment::Key(key) => key.as_str(),
                Segment::Record { label, .. } => label.as_str(),
            })
            .collect::<Vec<_>>()
            .join(".");
        return (ConflictSection::Groups, Some(label.clone()), field);
    }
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

        // Group defaults three-way merge: disjoint edits merge cleanly, same-field
        // edits conflict cleanly under ConflictSection::Groups, and proxy vs
        // proxy_command emits a resolvable conflict (R5).
        let prod = shellune_core::GroupPath::parse("Prod").expect("path");
        let mut base_groups = shellune_core::GroupBook::from_paths([prod.clone()]).expect("base");
        let mut base_def = shellune_core::GroupDefaults::new();
        base_def.set_user(Some("ops")).expect("user");
        base_groups
            .set_defaults(&prod, Some(base_def))
            .expect("set");

        let mut local_groups = base_groups.clone();
        let mut local_def = local_groups.defaults_for(&prod).cloned().unwrap();
        local_def.set_accent_color(Some(shellune_core::TabAccent::Teal));
        local_groups
            .set_defaults(&prod, Some(local_def))
            .expect("local");

        let mut remote_groups = base_groups.clone();
        let mut remote_def = remote_groups.defaults_for(&prod).cloned().unwrap();
        remote_def.set_security_profile(Some(shellune_core::SshSecurityProfile::StrictPostQuantum));
        remote_groups
            .set_defaults(&prod, Some(remote_def))
            .expect("remote");

        let disjoint = merge_documents(
            &document_from_state(LocalState {
                groups: base_groups.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: local_groups,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: remote_groups,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("disjoint group defaults merge");
        assert!(disjoint.conflicts.is_empty(), "{:?}", disjoint.conflicts);
        let merged_prod = disjoint
            .document
            .expect("merged")
            .shared()
            .groups()
            .defaults_for(&prod)
            .cloned()
            .expect("prod defaults");
        assert_eq!(merged_prod.user(), Some("ops"));
        assert_eq!(
            merged_prod.accent_color(),
            Some(shellune_core::TabAccent::Teal)
        );
        assert_eq!(
            merged_prod.security_profile(),
            Some(shellune_core::SshSecurityProfile::StrictPostQuantum)
        );

        // Same-field conflict on group default user.
        let mut l_user = base_groups.clone();
        let mut ld = l_user.defaults_for(&prod).cloned().unwrap();
        ld.set_user(Some("alice")).expect("user");
        l_user.set_defaults(&prod, Some(ld)).expect("set");
        let mut r_user = base_groups.clone();
        let mut rd = r_user.defaults_for(&prod).cloned().unwrap();
        rd.set_user(Some("bob")).expect("user");
        r_user.set_defaults(&prod, Some(rd)).expect("set");
        let user_conflict = merge_documents(
            &document_from_state(LocalState {
                groups: base_groups.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: l_user.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: r_user.clone(),
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("user conflict");
        assert_eq!(user_conflict.conflicts.len(), 1);
        assert_eq!(user_conflict.conflicts[0].section, ConflictSection::Groups);
        assert_eq!(user_conflict.conflicts[0].record.as_deref(), Some("Prod"));
        assert_eq!(user_conflict.conflicts[0].field, "user");
        let resolved_user = merge_documents(
            &document_from_state(LocalState {
                groups: base_groups.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: l_user,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: r_user,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::from([(user_conflict.conflicts[0].key.clone(), MergeSide::Local)]),
        )
        .expect("resolved")
        .document
        .expect("doc");
        assert_eq!(
            resolved_user
                .shared()
                .groups()
                .defaults_for(&prod)
                .and_then(shellune_core::GroupDefaults::user),
            Some("alice")
        );

        // Proxy vs ProxyCommand conflict on the same group defaults resolves cleanly.
        let mut l_proxy = base_groups.clone();
        let mut lpd = l_proxy.defaults_for(&prod).cloned().unwrap();
        lpd.set_proxy(Some(
            shellune_core::ProxyConfig::new(shellune_core::ProxyKind::Socks5, "p.corp", 1080)
                .expect("proxy"),
        ))
        .expect("proxy");
        l_proxy.set_defaults(&prod, Some(lpd)).expect("set");

        let mut r_cmd = base_groups.clone();
        let mut rcd = r_cmd.defaults_for(&prod).cloned().unwrap();
        rcd.set_proxy_command(Some("nc %h %p")).expect("cmd");
        r_cmd.set_defaults(&prod, Some(rcd)).expect("set");

        let proxy_conflict = merge_documents(
            &document_from_state(LocalState {
                groups: base_groups.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: l_proxy.clone(),
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: r_cmd.clone(),
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("proxy conflict");
        assert_eq!(proxy_conflict.conflicts.len(), 1);
        let resolved_proxy = merge_documents(
            &document_from_state(LocalState {
                groups: base_groups,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: l_proxy,
                ..LocalState::default()
            }),
            &document_from_state(LocalState {
                groups: r_cmd,
                ..LocalState::default()
            }),
            Platform::Linux,
            &BTreeMap::from([(proxy_conflict.conflicts[0].key.clone(), MergeSide::Remote)]),
        )
        .expect("resolved proxy")
        .document
        .expect("doc");
        let prod_after = resolved_proxy
            .shared()
            .groups()
            .defaults_for(&prod)
            .expect("prod");
        assert!(prod_after.proxy().is_none());
        assert_eq!(prod_after.proxy_command(), Some("nc %h %p"));

        // Table-driven single-round proxy <-> proxy_command switch conflicts (no
        // second-round surprise conflicts and no duplicate conflict keys).
        let p1 = shellune_core::ProxyConfig::new(shellune_core::ProxyKind::Socks5, "p1.corp", 1080)
            .expect("p1");
        let p2 = shellune_core::ProxyConfig::new(shellune_core::ProxyKind::Socks5, "p2.corp", 1081)
            .expect("p2");
        let transport_book = |proxy: Option<&shellune_core::ProxyConfig>, cmd: Option<&str>| {
            let mut g = shellune_core::GroupBook::from_paths([prod.clone()]).expect("tree");
            let mut d = shellune_core::GroupDefaults::new();
            d.set_user(Some("ops")).expect("user");
            if let Some(p) = proxy {
                d.set_proxy(Some(p.clone())).expect("proxy");
            }
            if let Some(c) = cmd {
                d.set_proxy_command(Some(c)).expect("cmd");
            }
            g.set_defaults(&prod, Some(d)).expect("set");
            document_from_state(LocalState {
                groups: g,
                ..LocalState::default()
            })
        };
        type TransportSpec<'a> = (Option<&'a shellune_core::ProxyConfig>, Option<&'a str>);
        let switch_cases: [(
            &str,
            TransportSpec<'_>,
            TransportSpec<'_>,
            TransportSpec<'_>,
        ); 3] = [
            (
                "base cmd -> local edited cmd vs remote switched to proxy",
                (None, Some("nc 1")),
                (None, Some("nc 2")),
                (Some(&p1), None),
            ),
            (
                "base proxy -> local edited proxy vs remote switched to cmd",
                (Some(&p1), None),
                (Some(&p2), None),
                (None, Some("nc 1")),
            ),
            (
                "base proxy -> local cleared vs remote switched to cmd",
                (Some(&p1), None),
                (None, None),
                (None, Some("nc 1")),
            ),
        ];
        for (label, (bp, bc), (lp, lc), (rp, rc)) in switch_cases {
            let b_doc = transport_book(bp, bc);
            let l_doc = transport_book(lp, lc);
            let r_doc = transport_book(rp, rc);
            let first = merge_documents(&b_doc, &l_doc, &r_doc, Platform::Linux, &BTreeMap::new())
                .expect("round 1");
            assert!(first.document.is_none(), "{label}");
            assert_eq!(first.conflicts.len(), 1, "{label}: {:?}", first.conflicts);
            assert_eq!(first.unanswered, 1, "{label}");
            let conflict_key = first.conflicts[0].key.clone();

            for (side, expected_proxy, expected_cmd) in
                [(MergeSide::Local, lp, lc), (MergeSide::Remote, rp, rc)]
            {
                let second = merge_documents(
                    &b_doc,
                    &l_doc,
                    &r_doc,
                    Platform::Linux,
                    &BTreeMap::from([(conflict_key.clone(), side)]),
                )
                .expect("round 2");
                assert_eq!(
                    second.unanswered, 0,
                    "{label} ({side:?}) must resolve in one round"
                );
                assert_eq!(
                    second.conflicts.len(),
                    1,
                    "{label} ({side:?}) must have no duplicate conflict keys: {:?}",
                    second.conflicts
                );
                let resolved = second
                    .document
                    .expect("resolved doc")
                    .shared()
                    .groups()
                    .defaults_for(&prod)
                    .cloned()
                    .expect("prod defaults");
                assert_eq!(resolved.proxy(), expected_proxy, "{label} ({side:?})");
                assert_eq!(resolved.proxy_command(), expected_cmd, "{label} ({side:?})");
            }
        }

        // Subgroup `Prod/proxy` whole-record conflict and group `Prod`'s `proxy` field
        // conflict must have distinct conflict keys and resolve independently; groups
        // named `Secret` / `Password` must merge without tripping secret-key scanners.
        let prod_proxy = shellune_core::GroupPath::parse("Prod/proxy").expect("path");
        let secret_group = shellune_core::GroupPath::parse("Secret").expect("path");
        let password_group = shellune_core::GroupPath::parse("Password").expect("path");
        let mut coll_base = shellune_core::GroupBook::from_paths([
            prod.clone(),
            prod_proxy.clone(),
            secret_group.clone(),
            password_group.clone(),
        ])
        .expect("tree");
        let mut b_prod = shellune_core::GroupDefaults::new();
        b_prod.set_proxy(Some(p1.clone())).expect("proxy");
        coll_base.set_defaults(&prod, Some(b_prod)).expect("set");
        let mut b_sub = shellune_core::GroupDefaults::new();
        b_sub.set_user(Some("sub0")).expect("user");
        coll_base
            .set_defaults(&prod_proxy, Some(b_sub))
            .expect("set");

        let mut coll_local = coll_base.clone();
        let mut l_prod = shellune_core::GroupDefaults::new();
        l_prod.set_proxy(Some(p2.clone())).expect("proxy");
        coll_local.set_defaults(&prod, Some(l_prod)).expect("set");
        let mut l_sub = shellune_core::GroupDefaults::new();
        l_sub.set_user(Some("sub-local")).expect("user");
        coll_local
            .set_defaults(&prod_proxy, Some(l_sub))
            .expect("set");
        let mut l_secret = shellune_core::GroupDefaults::new();
        l_secret.set_user(Some("sec-ops")).expect("user");
        coll_local
            .set_defaults(&secret_group, Some(l_secret))
            .expect("set");

        let mut coll_remote = coll_base.clone();
        let mut r_prod = shellune_core::GroupDefaults::new();
        r_prod.set_proxy_command(Some("nc remote")).expect("cmd");
        coll_remote.set_defaults(&prod, Some(r_prod)).expect("set");
        coll_remote.set_defaults(&prod_proxy, None).expect("clear");
        let mut r_password = shellune_core::GroupDefaults::new();
        r_password.set_user(Some("pw-ops")).expect("user");
        coll_remote
            .set_defaults(&password_group, Some(r_password))
            .expect("set");

        let coll_base_doc = document_from_state(LocalState {
            groups: coll_base,
            ..LocalState::default()
        });
        let coll_local_doc = document_from_state(LocalState {
            groups: coll_local,
            ..LocalState::default()
        });
        let coll_remote_doc = document_from_state(LocalState {
            groups: coll_remote,
            ..LocalState::default()
        });
        let coll_first = merge_documents(
            &coll_base_doc,
            &coll_local_doc,
            &coll_remote_doc,
            Platform::Linux,
            &BTreeMap::new(),
        )
        .expect("collision check");
        assert_eq!(
            coll_first.conflicts.len(),
            2,
            "Prod.proxy and Prod/proxy must be two separate conflicts: {:?}",
            coll_first.conflicts
        );
        assert_ne!(
            coll_first.conflicts[0].key, coll_first.conflicts[1].key,
            "Prod.proxy and Prod/proxy must never share a path_key"
        );
        let prod_conflict = coll_first
            .conflicts
            .iter()
            .find(|c| c.record.as_deref() == Some("Prod") && c.field == "proxy")
            .expect("Prod.proxy conflict");
        let sub_conflict = coll_first
            .conflicts
            .iter()
            .find(|c| c.record.as_deref() == Some("Prod/proxy") && c.field.is_empty())
            .expect("Prod/proxy whole-record conflict");
        let coll_answers = BTreeMap::from([
            (prod_conflict.key.clone(), MergeSide::Remote),
            (sub_conflict.key.clone(), MergeSide::Local),
        ]);
        let coll_done = merge_documents(
            &coll_base_doc,
            &coll_local_doc,
            &coll_remote_doc,
            Platform::Linux,
            &coll_answers,
        )
        .expect("resolved")
        .document
        .expect("doc");
        let merged_groups = coll_done.shared().groups();
        assert_eq!(
            merged_groups
                .defaults_for(&prod)
                .and_then(shellune_core::GroupDefaults::proxy_command),
            Some("nc remote")
        );
        assert_eq!(
            merged_groups
                .defaults_for(&prod_proxy)
                .and_then(shellune_core::GroupDefaults::user),
            Some("sub-local")
        );
        assert_eq!(
            merged_groups
                .defaults_for(&secret_group)
                .and_then(shellune_core::GroupDefaults::user),
            Some("sec-ops")
        );
        assert_eq!(
            merged_groups
                .defaults_for(&password_group)
                .and_then(shellune_core::GroupDefaults::user),
            Some("pw-ops")
        );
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

    fn document_from_state(state: LocalState) -> ShelluneData {
        ShelluneData::export_from_vault(&state, &ExportOptions::new(Platform::Linux), None, None)
            .expect("the state exports")
            .document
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
}
