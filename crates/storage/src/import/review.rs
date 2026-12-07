//! Laying a preview over the saved hosts: duplicates, the rows chosen, and the
//! records they become.

use std::collections::HashSet;

use shellune_core::{ConnectionRecord, GroupBook, GroupPath, ProtocolKind};

use super::{ImportCandidate, SkippedSession, SourcePreview};
use crate::book::HostBook;
use crate::error::BookError;

/// Why a row repeats something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Duplicate {
    /// A saved connection already has this name (compared without case).
    Name {
        /// The saved connection's name.
        existing: String,
    },
    /// A saved connection already reaches the same address, port and user.
    Endpoint {
        /// The saved connection's name.
        existing: String,
    },
    /// An earlier row of the same import has this name, or this address, port and
    /// user.
    EarlierRow {
        /// The index of that row.
        row: usize,
    },
}

/// One candidate with what the review decided about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRow {
    candidate: ImportCandidate,
    duplicate: Option<Duplicate>,
    selected: bool,
}

impl ReviewRow {
    /// The session as the source described it.
    #[must_use]
    pub fn candidate(&self) -> &ImportCandidate {
        &self.candidate
    }

    /// What it repeats, when it repeats something.
    #[must_use]
    pub fn duplicate(&self) -> Option<&Duplicate> {
        self.duplicate.as_ref()
    }

    /// Whether the row will be imported.
    #[must_use]
    pub fn is_selected(&self) -> bool {
        self.selected
    }

    /// Whether the row can be chosen at all.
    #[must_use]
    pub fn is_selectable(&self) -> bool {
        self.candidate.is_importable()
    }
}

/// A preview laid over the saved hosts, one choice per row.
///
/// Every importable row starts chosen, except the duplicates: a row that repeats
/// a saved name, a saved address+port+user, or an earlier row starts unchosen, so
/// importing the same file twice adds nothing unless the user asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReview {
    preview: SourcePreview,
    rows: Vec<ReviewRow>,
}

/// What a connection is reached at, for duplicate detection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct EndpointKey {
    serial: bool,
    address: String,
    port: Option<u16>,
    user: Option<String>,
}

fn record_endpoint(record: &ConnectionRecord) -> EndpointKey {
    let (serial, address, port, user) = match record {
        ConnectionRecord::Ssh(host) => (
            false,
            host.address(),
            Some(host.port().get()),
            Some(host.user()),
        ),
        ConnectionRecord::Rdp(config) => (
            false,
            config.address(),
            Some(config.port().get()),
            config.user(),
        ),
        ConnectionRecord::Vnc(config) => (
            false,
            config.address(),
            Some(config.port().get()),
            config.user(),
        ),
        ConnectionRecord::Telnet(config) => (
            false,
            config.address(),
            Some(config.port().get()),
            config.user(),
        ),
        ConnectionRecord::Serial(config) => (true, config.device(), None, None),
    };
    EndpointKey {
        serial,
        address: address.to_lowercase(),
        port,
        user: user.map(str::to_owned),
    }
}

fn candidate_endpoint(candidate: &ImportCandidate) -> Option<EndpointKey> {
    let address = candidate.address()?;
    let serial = candidate.protocol() == ProtocolKind::Serial;
    Some(EndpointKey {
        serial,
        address: address.to_lowercase(),
        port: candidate.port(),
        user: if serial {
            None
        } else {
            candidate.user().map(str::to_owned)
        },
    })
}

impl ImportReview {
    /// Compares every candidate with the saved connections and the rows before it.
    #[must_use]
    pub fn new(preview: SourcePreview, book: &HostBook) -> Self {
        let saved = book.records();
        let mut rows: Vec<ReviewRow> = Vec::with_capacity(preview.candidates().len());
        for candidate in preview.candidates() {
            let name = candidate.name().to_lowercase();
            let endpoint = candidate_endpoint(candidate);
            let duplicate = if let Some(record) = saved
                .iter()
                .find(|record| record.name().to_lowercase() == name)
            {
                Some(Duplicate::Name {
                    existing: record.name().to_owned(),
                })
            } else if let Some(record) = saved.iter().find(|record| {
                endpoint
                    .as_ref()
                    .is_some_and(|endpoint| record_endpoint(record) == *endpoint)
            }) {
                Some(Duplicate::Endpoint {
                    existing: record.name().to_owned(),
                })
            } else {
                rows.iter()
                    .position(|row| {
                        row.candidate.name().to_lowercase() == name
                            || (endpoint.is_some()
                                && candidate_endpoint(&row.candidate) == endpoint)
                    })
                    .map(|row| Duplicate::EarlierRow { row })
            };
            let selected = candidate.is_importable() && duplicate.is_none();
            rows.push(ReviewRow {
                candidate: candidate.clone(),
                duplicate,
                selected,
            });
        }
        Self { preview, rows }
    }

    /// The preview the rows came from: source, skipped sessions, ignored fields.
    #[must_use]
    pub fn preview(&self) -> &SourcePreview {
        &self.preview
    }

    /// Every row, in source order.
    #[must_use]
    pub fn rows(&self) -> &[ReviewRow] {
        &self.rows
    }

    /// Chooses or leaves out one row; a row that cannot be imported stays out.
    ///
    /// Returns whether the row is now chosen.
    pub fn set_selected(&mut self, row: usize, selected: bool) -> bool {
        let Some(row) = self.rows.get_mut(row) else {
            return false;
        };
        row.selected = selected && row.candidate.is_importable();
        row.selected
    }

    /// Chooses every importable row, duplicates included.
    pub fn select_all(&mut self) {
        for row in &mut self.rows {
            row.selected = row.candidate.is_importable();
        }
    }

    /// Leaves every row out.
    pub fn select_none(&mut self) {
        for row in &mut self.rows {
            row.selected = false;
        }
    }

    /// How many rows are chosen: the number the import button shows.
    #[must_use]
    pub fn selected_count(&self) -> usize {
        self.rows.iter().filter(|row| row.selected).count()
    }

    /// How many rows repeat something.
    #[must_use]
    pub fn duplicate_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.duplicate.is_some())
            .count()
    }

    /// The records the chosen rows become, and the groups they need.
    ///
    /// A chosen row whose name is taken (by a saved connection or an earlier
    /// chosen row) is saved as "name (2)", "name (3)"... so the list never has two
    /// entries it cannot tell apart. A row whose record cannot be built is listed
    /// as skipped.
    #[must_use]
    pub fn plan(&self, book: &HostBook, groups: &GroupBook) -> ClientImportPlan {
        let mut taken: HashSet<String> = book
            .records()
            .iter()
            .map(|record| record.name().to_lowercase())
            .collect();
        let mut records = Vec::new();
        let mut renamed = Vec::new();
        let mut skipped = Vec::new();
        let mut new_groups: Vec<GroupPath> = Vec::new();
        for row in self.rows.iter().filter(|row| row.selected) {
            let candidate = &row.candidate;
            let mut record = match candidate.record() {
                Ok(record) => record,
                Err(reason) => {
                    skipped.push(SkippedSession::new(
                        candidate.name(),
                        candidate.origin(),
                        reason,
                    ));
                    continue;
                }
            };
            let name = free_name(candidate.name(), &taken);
            if name != candidate.name() {
                // The new name differs only by a suffix, so it is still valid.
                if record.set_name(name.clone()).is_err() {
                    skipped.push(SkippedSession::new(
                        candidate.name(),
                        candidate.origin(),
                        "the name could not be made unique",
                    ));
                    continue;
                }
                renamed.push((candidate.name().to_owned(), name.clone()));
            }
            taken.insert(name.to_lowercase());
            if let Some(path) = candidate.group()
                && !groups.contains(path)
                && !new_groups.contains(path)
            {
                new_groups.push(path.clone());
            }
            records.push(record);
        }
        ClientImportPlan {
            records,
            groups: new_groups,
            renamed,
            skipped,
        }
    }
}

fn free_name(name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_owned();
    }
    (2..)
        .map(|index| format!("{name} ({index})"))
        .find(|candidate| !taken.contains(&candidate.to_lowercase()))
        .expect("an unused suffix exists")
}

/// The records an import will create, before anything is written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientImportPlan {
    records: Vec<ConnectionRecord>,
    groups: Vec<GroupPath>,
    renamed: Vec<(String, String)>,
    skipped: Vec<SkippedSession>,
}

impl ClientImportPlan {
    /// The records to create.
    #[must_use]
    pub fn records(&self) -> &[ConnectionRecord] {
        &self.records
    }

    /// Groups the records are filed under that are not saved yet.
    #[must_use]
    pub fn groups(&self) -> &[GroupPath] {
        &self.groups
    }

    /// Rows saved under another name because theirs was taken: (source, saved).
    #[must_use]
    pub fn renamed(&self) -> &[(String, String)] {
        &self.renamed
    }

    /// Chosen rows that could not become a record, with the reason.
    #[must_use]
    pub fn skipped(&self) -> &[SkippedSession] {
        &self.skipped
    }

    /// How many records the plan creates.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the plan creates nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Adds the plan to copies of the books.
    ///
    /// # Errors
    ///
    /// Returns the book error when a record's identifier is already saved, which
    /// only happens when the plan is applied twice.
    pub(crate) fn apply(
        &self,
        hosts: &mut HostBook,
        groups: &mut GroupBook,
    ) -> Result<usize, BookError> {
        for path in &self.groups {
            if !groups.contains(path) {
                groups
                    .insert(path)
                    .map_err(|error| BookError::Inconsistent {
                        reason: error.to_string(),
                    })?;
            }
        }
        for record in &self.records {
            hosts.insert_connection(record.clone())?;
        }
        Ok(self.records.len())
    }
}

#[cfg(test)]
mod tests {
    use shellune_core::HostConfig;

    use super::*;
    use crate::import::{ImportClient, csv};

    fn book() -> HostBook {
        let mut book = HostBook::new();
        book.insert(HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("valid"))
            .expect("inserted");
        book
    }

    fn preview(text: &str) -> SourcePreview {
        csv::from_bytes("t.csv", text.as_bytes()).expect("parses")
    }

    #[test]
    fn duplicates_by_name_endpoint_and_earlier_row_start_unchosen() {
        let preview = preview(
            "name,host,user,port\n\
             WEB,10.9.9.9,x,\n\
             other,10.0.0.5,deploy,22\n\
             fresh,10.0.0.7,ops,\n\
             fresh-again,10.0.0.7,ops,\n\
             nouser,10.0.0.8,,\n",
        );
        assert_eq!(preview.client(), ImportClient::Csv);
        let review = ImportReview::new(preview, &book());
        let rows = review.rows();
        assert_eq!(
            rows[0].duplicate(),
            Some(&Duplicate::Name {
                existing: "web".to_owned()
            })
        );
        assert_eq!(
            rows[1].duplicate(),
            Some(&Duplicate::Endpoint {
                existing: "web".to_owned()
            })
        );
        assert_eq!(rows[2].duplicate(), None);
        assert_eq!(rows[3].duplicate(), Some(&Duplicate::EarlierRow { row: 2 }));
        let chosen: Vec<bool> = rows.iter().map(ReviewRow::is_selected).collect();
        assert_eq!(chosen, [false, false, true, false, false]);
        assert_eq!(review.selected_count(), 1);
        assert_eq!(review.duplicate_count(), 3);
    }

    #[test]
    fn choosing_rows_changes_the_count_and_the_plan() {
        let preview =
            preview("name,host,user,group\nweb,10.9.9.9,x,Prod/Web\nb,10.0.0.2,y,\nc,10.0.0.3,,\n");
        let mut review = ImportReview::new(preview, &book());
        assert_eq!(review.selected_count(), 1);
        assert!(review.set_selected(0, true));
        assert!(
            !review.set_selected(2, true),
            "a row without a user cannot be chosen"
        );
        assert_eq!(review.selected_count(), 2);

        let plan = review.plan(&book(), &GroupBook::new());
        assert_eq!(plan.len(), 2);
        assert_eq!(plan.renamed(), [("web".to_owned(), "web (2)".to_owned())]);
        assert_eq!(plan.groups().len(), 1);

        review.select_none();
        assert_eq!(review.selected_count(), 0);
        assert!(review.plan(&book(), &GroupBook::new()).is_empty());
        review.select_all();
        assert_eq!(review.selected_count(), 2);
    }
}
