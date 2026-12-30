//! A public-metadata index shared by the list, filter counts and keyboard navigation.
//! Private keys and passwords never become row data or searchable text.
use std::collections::HashMap;

use super::*;

pub(super) struct Entry {
    pub(super) record: SecurityRecord,
    pub(super) name: String,
    pub(super) subtitle: String,
    pub(super) algorithm: Option<(String, Tone)>,
    pub(super) attention: bool,
    pub(super) created: SystemTime,
    search: String,
}

impl Entry {
    pub(super) fn is_key(&self) -> bool {
        matches!(self.record, SecurityRecord::Key(_))
    }

    /// Whether this is a password saved with a username.
    pub(super) fn has_user(&self) -> bool {
        !self.is_key() && !self.subtitle.trim().is_empty()
    }
}

pub(super) struct Visible {
    pub(super) index: usize,
    pub(super) record: SecurityRecord,
    pub(super) number: usize,
    pub(super) hosts: usize,
    pub(super) example: Option<String>,
}

#[derive(Default)]
pub(super) struct Matches {
    pub(super) rows: Vec<Visible>,
    pub(super) counts: [usize; SecurityFilter::ALL.len()],
}

impl SecurityPage {
    /// Auth, sync, unlock and local writes all replace the same content.
    /// Invalidate derived data on every replacement, including when locking.
    pub(super) fn replace_content(&mut self, content: Option<VaultContent>) {
        self.catalog.take();
        self.invalidate_trust_index();
        if content.is_none() {
            self.trust.clear_selection();
        }
        self.pending_unbind = None;
        self.public_expanded = false;
        self.revealed = false;
        self.content = content;
    }

    pub(super) fn catalog(&self) -> &[Entry] {
        if self.lock.locked {
            return &[];
        }
        let Some(content) = &self.content else {
            return &[];
        };
        self.catalog.get_or_init(|| {
            let mut keys: Vec<_> = content
                .keys()
                .map(|k| k.meta())
                .filter(|m| m.is_live())
                .collect();
            keys.sort_unstable_by(|a, b| {
                a.name()
                    .cmp(b.name())
                    .then_with(|| a.created_at().cmp(&b.created_at()))
                    .then_with(|| a.id().cmp(&b.id()))
            });
            let mut entries: Vec<_> = keys
                .into_iter()
                .map(|meta| {
                    let profile = keys_api::profile(meta.public_key());
                    let legacy = profile
                        .as_ref()
                        .is_some_and(keys_api::KeyProfile::is_legacy);
                    let tone = if legacy {
                        Tone::Warning
                    } else if profile
                        .as_ref()
                        .is_some_and(keys_api::KeyProfile::is_post_quantum)
                    {
                        Tone::Positive
                    } else {
                        Tone::Neutral
                    };
                    let label = profile
                        .map(|p| p.label)
                        .unwrap_or_else(|| meta.algorithm().to_owned());
                    let search = [
                        meta.name(),
                        &label,
                        meta.algorithm(),
                        meta.fingerprint(),
                        meta.comment().unwrap_or_default(),
                    ]
                    .join("\n")
                    .to_lowercase();
                    Entry {
                        record: SecurityRecord::Key(meta.id()),
                        name: meta.name().to_owned(),
                        subtitle: meta.fingerprint().to_owned(),
                        algorithm: Some((label, tone)),
                        attention: legacy,
                        created: meta.created_at(),
                        search,
                    }
                })
                .collect();

            let mut passwords: Vec<_> = content
                .credentials()
                .filter(|r| r.meta().is_live())
                .collect();
            passwords.sort_unstable_by(|a, b| {
                let (a, b) = (a.meta(), b.meta());
                a.name()
                    .cmp(b.name())
                    .then_with(|| a.created_at().cmp(&b.created_at()))
                    .then_with(|| a.id().cmp(&b.id()))
            });
            entries.extend(passwords.into_iter().map(|entry| {
                let meta = entry.meta();
                let user = meta.user().unwrap_or_default();
                Entry {
                    record: SecurityRecord::Credential(meta.id()),
                    name: meta.name().to_owned(),
                    subtitle: user.to_owned(),
                    algorithm: None,
                    attention: credential_is_weak(entry),
                    created: meta.created_at(),
                    search: format!("{}\n{user}", meta.name()).to_lowercase(),
                }
            }));
            entries
        })
    }
}

impl ShelluneView {
    /// Reference names are read from the current book on each pass, so moving,
    /// renaming and unbinding a host show up immediately without a vault write.
    pub(super) fn vault_matches(&self) -> Matches {
        let mut matched = Matches::default();
        let catalog = self.security.catalog();
        if catalog.is_empty() {
            return matched;
        }
        let query = &self.security.query;
        let terms: Vec<_> = query.split_whitespace().collect();
        let mut names: HashMap<SecurityRecord, Vec<&str>> = HashMap::new();
        for host in self.book.hosts() {
            if let Some(id) = host.managed_key_id() {
                names
                    .entry(SecurityRecord::Key(id))
                    .or_default()
                    .push(host.name());
            }
            for id in host.vault_credentials() {
                names
                    .entry(SecurityRecord::Credential(id))
                    .or_default()
                    .push(host.name());
            }
        }
        for host in self.book.connections() {
            for id in host.vault_credentials() {
                names
                    .entry(SecurityRecord::Credential(id))
                    .or_default()
                    .push(host.name());
            }
        }
        let mut numbers = [0; 2];
        for (index, entry) in catalog.iter().enumerate() {
            let mut refs: Vec<String> = names
                .get(&entry.record)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            let group_refs = match entry.record {
                SecurityRecord::Key(id) => self.referencing_groups(Some(id), None),
                SecurityRecord::Credential(id) => self.referencing_groups(None, Some(id)),
            };
            refs.extend(
                group_refs
                    .iter()
                    .map(shellune_core::GroupPath::to_canonical),
            );
            let mut example = refs.first().cloned();
            let matches = terms.iter().all(|term| {
                if entry.search.contains(term) {
                    return true;
                }
                let Some(reference) = refs.iter().find(|name| name.to_lowercase().contains(term))
                else {
                    return false;
                };
                example = Some(reference.clone());
                true
            });
            if !matches {
                continue;
            }
            let accepts = |filter| match filter {
                SecurityFilter::All => true,
                SecurityFilter::Keys => entry.is_key(),
                SecurityFilter::Credentials => !entry.is_key(),
                SecurityFilter::Unused => refs.is_empty(),
                SecurityFilter::Attention => entry.attention,
            };
            for (i, filter) in SecurityFilter::ALL.into_iter().enumerate() {
                if accepts(filter) {
                    matched.counts[i] += 1;
                }
            }
            if !accepts(self.security.filter) {
                continue;
            }
            let number = &mut numbers[usize::from(!entry.is_key())];
            matched.rows.push(Visible {
                index,
                record: entry.record,
                number: *number,
                hosts: refs.len(),
                example,
            });
            *number += 1;
        }
        matched
    }

    pub(crate) fn security_visible_records(&self, _cx: &App) -> Vec<SecurityRecord> {
        self.vault_matches()
            .rows
            .into_iter()
            .map(|row| row.record)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn security_unused_count_for_test(&self) -> usize {
        let unused_idx = SecurityFilter::ALL
            .iter()
            .position(|filter| *filter == SecurityFilter::Unused)
            .unwrap_or(0);
        self.vault_matches().counts[unused_idx]
    }

    #[cfg(test)]
    pub(crate) fn security_row_ref_count_for_test(&self, record: SecurityRecord) -> Option<usize> {
        self.vault_matches()
            .rows
            .into_iter()
            .find(|row| row.record == record)
            .map(|row| row.hosts)
    }
}

/// A credential can serve several roles on the same connection. Only direct
/// sign-in has an unbind action here. Proxy and script edits belong to the host.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Usage {
    pub(super) sign_in: bool,
    proxy: bool,
    script: bool,
}

impl Usage {
    pub(super) fn indirect(self) -> bool {
        self.proxy || self.script
    }

    pub(super) fn label(self, strings: &SecurityStrings) -> String {
        [
            (self.sign_in, strings.usage_sign_in),
            (self.proxy, strings.usage_proxy),
            (self.script, strings.usage_script),
        ]
        .into_iter()
        .filter_map(|(in_use, label)| in_use.then_some(label))
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

impl SecurityRecord {
    pub(super) fn usage(self, entry: &ConnectionRecord) -> Usage {
        match self {
            Self::Key(id) => Usage {
                sign_in: matches!(entry, ConnectionRecord::Ssh(host) if host.managed_key_id() == Some(id)),
                proxy: false,
                script: false,
            },
            Self::Credential(id) => Usage {
                sign_in: entry.credential_id() == Some(id),
                proxy: entry.proxy().is_some_and(|p| p.credential_id() == Some(id)),
                script: entry
                    .login_script()
                    .iter()
                    .any(|step| step.send().credential_id() == Some(id)),
            },
        }
    }
}
