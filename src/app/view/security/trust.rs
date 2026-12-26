//! One entry per host, port and algorithm. A vault record takes precedence
//! for connections. Review also includes the local copy if they disagree.

mod actions;
mod dialogs;
mod exchange;
mod table;

pub(super) use exchange::Import;

use super::*;
use crate::app::view::connection::trust_endpoint as endpoint;
use shellune_storage::HostTrust;
use std::cell::OnceCell;
use std::rc::Rc;

type Address = (String, u16, String);
type Rows = Rc<[Arc<Row>]>;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    address: Address,
    entry: TrustEntry,
    from_vault: bool,
    local_copy: Option<TrustEntry>,
    server: String,
    search: String,
}

impl Row {
    fn new(
        address: Address,
        entry: &TrustEntry,
        from_vault: bool,
        local: Option<&TrustEntry>,
    ) -> Self {
        let server = endpoint(entry.host(), entry.port());
        let mut search = format!("{server} {} {}", entry.algorithm(), entry.fingerprint());
        if let Some(copy) = local
            && copy.fingerprint() != entry.fingerprint()
        {
            search.push(' ');
            search.push_str(copy.fingerprint());
        }
        Self {
            address,
            entry: entry.clone(),
            from_vault,
            local_copy: local.cloned(),
            server,
            search: search.to_lowercase(),
        }
    }

    fn local(&self) -> Option<&TrustEntry> {
        if self.from_vault {
            self.local_copy.as_ref()
        } else {
            Some(&self.entry)
        }
    }

    fn different_local(&self) -> Option<&TrustEntry> {
        self.local_copy
            .as_ref()
            .filter(|entry| entry.fingerprint() != self.entry.fingerprint())
    }

    fn source(&self, strings: &'static SecurityStrings) -> &'static str {
        if self.different_local().is_some() {
            strings.trust_conflict
        } else if self.local_copy.is_some() {
            strings.trust_both
        } else if self.from_vault {
            strings.trust_from_vault
        } else {
            strings.trust_from_this_mac
        }
    }

    #[cfg(test)]
    pub(super) fn test_values(&self) -> (String, u16, String, String, bool) {
        let (host, port, algorithm) = self.address.clone();
        (
            host,
            port,
            algorithm,
            self.entry.fingerprint().to_owned(),
            self.from_vault,
        )
    }
}

fn index(local: &HostTrust, vault: Option<&HostTrust>) -> Rows {
    let key = |entry: &TrustEntry| {
        (
            entry.host().to_owned(),
            entry.port(),
            entry.algorithm().to_owned(),
        )
    };
    let mut grouped = BTreeMap::new();
    for entry in local.entries() {
        grouped.insert(key(entry), (entry, false, None));
    }
    if let Some(vault) = vault {
        for entry in vault.entries() {
            grouped
                .entry(key(entry))
                .and_modify(|row| *row = (entry, true, Some(row.0)))
                .or_insert((entry, true, None));
        }
    }
    grouped
        .into_iter()
        .map(|(address, (entry, from_vault, copy))| {
            Arc::new(Row::new(address, entry, from_vault, copy))
        })
        .collect()
}

pub(super) struct State {
    all: OnceCell<Rows>,
    matches: OnceCell<Rows>,
    selected: BTreeMap<Address, Arc<Row>>,
    query: String,
    cursor: Option<usize>,
    focus: gpui::FocusHandle,
    scroll: gpui::UniformListScrollHandle,
    reading: Option<u64>,
}

impl State {
    pub(super) fn new(cx: &mut Context<ShelluneView>) -> Self {
        Self {
            all: OnceCell::new(),
            matches: OnceCell::new(),
            selected: BTreeMap::new(),
            query: String::new(),
            cursor: None,
            focus: cx.focus_handle().tab_stop(true),
            scroll: gpui::UniformListScrollHandle::default(),
            reading: None,
        }
    }

    fn set_query(&mut self, text: &str) -> bool {
        let query = text.trim().to_lowercase();
        if self.query == query {
            return false;
        }
        self.query = query;
        self.matches.take();
        self.cursor = None;
        self.scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        true
    }

    pub(super) fn clear_selection(&mut self) {
        self.reading = None;
        self.selected.clear();
        self.cursor = None;
    }

    fn is_selected(&self, row: &Row) -> bool {
        self.selected
            .get(&row.address)
            .is_some_and(|entry| **entry == *row)
    }

    fn toggle(&mut self, row: &Arc<Row>) {
        if self.is_selected(row) {
            self.selected.remove(&row.address);
        } else {
            self.selected.insert(row.address.clone(), row.clone());
        }
    }
}

impl SecurityPage {
    pub(crate) fn invalidate_trust_index(&mut self) {
        self.trust.all.take();
        self.trust.matches.take();
        self.trust.cursor = None;
    }
}

impl ShelluneView {
    fn trust_index(&self) -> &Rows {
        self.security.trust.all.get_or_init(|| {
            index(
                &self.trust_book,
                self.security.content().map(VaultContent::trust),
            )
        })
    }

    pub(super) fn visible_trust_rows(&self) -> Rows {
        let state = &self.security.trust;
        state
            .matches
            .get_or_init(|| {
                let all = self.trust_index();
                if state.query.is_empty() {
                    return all.clone();
                }
                let terms = state.query.split_whitespace().collect::<Vec<_>>();
                all.iter()
                    .filter(|row| terms.iter().all(|term| row.search.contains(term)))
                    .cloned()
                    .collect()
            })
            .clone()
    }
}

pub(super) fn observe_search(search: &Entity<TextField>, cx: &mut Context<ShelluneView>) {
    cx.observe(search, |view, field, cx| {
        let input = field.read(cx);
        if input.is_composing() {
            return;
        }
        if view.security.trust.set_query(input.text()) {
            cx.notify();
        }
    })
    .detach();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Review(Arc<[Arc<Row>]>);

#[cfg(test)]
impl ShelluneView {
    pub(crate) fn trust_search_for_test(&self) -> Entity<TextField> {
        self.security.trust_search.clone()
    }

    pub(crate) fn trust_selection_for_test(&self) -> usize {
        self.security.trust.selected.len()
    }

    pub(crate) fn trust_review_size_for_test(&self) -> Option<usize> {
        match &self.security.dialog {
            Some(SecurityDialog::DeleteTrust { review, .. }) => Some(review.0.len()),
            _ => None,
        }
    }
}
