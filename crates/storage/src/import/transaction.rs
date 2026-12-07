//! Writing an import into the hosts, the groups and the forwarding rules as one
//! change.
//!
//! An import can touch three files: `hosts.json`, `groups.json` and
//! `forwards.json`. Writing them one after another with separate saves leaves a
//! host without its group or its rules when the second write fails. The
//! transaction collects the new documents in memory, and its commit:
//!
//! 1. takes the storage lock;
//! 2. when the documents were loaded by [`ImportTransaction::begin`], checks that
//!    none of the three files changed since, and writes nothing if one did;
//! 3. keeps the bytes of every file it is about to write (or that it did not
//!    exist);
//! 4. writes each changed file atomically, in the order hosts, groups, rules;
//! 5. when a write fails, puts every file already written back to its kept bytes
//!    (or removes it), and reports which step failed and whether the restore
//!    succeeded.
//!
//! Dropping a transaction without committing writes nothing.

use std::path::{Path, PathBuf};

use shellune_core::{ForwardBook, GroupBook};

use super::review::ClientImportPlan;
use crate::book::HostBook;
use crate::forwarding::{FILE_NAME as FORWARDS_FILE, ForwardStore};
use crate::group::{FILE_NAME as GROUPS_FILE, GroupStore};
use crate::ssh_config::ImportPlan;
use crate::store::{FILE_NAME as HOSTS_FILE, HostStore, StorageLock, write_atomic_file};

/// The three files, in the order a commit writes them.
const FILES: [&str; 3] = [HOSTS_FILE, GROUPS_FILE, FORWARDS_FILE];

/// Why an import transaction did not change the data.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransactionError {
    /// A data file could not be read when the transaction began.
    #[error("{file} could not be read: {reason}")]
    Load {
        /// The file that failed.
        file: &'static str,
        /// The reader's reason.
        reason: String,
    },
    /// The plan does not fit the documents (it was applied twice, or made for
    /// other data). Nothing was written.
    #[error("the import does not fit the saved data: {reason}")]
    Plan {
        /// What did not fit.
        reason: String,
    },
    /// A file changed on disk after the transaction began. Nothing was written.
    #[error("{file} changed while the import was prepared; nothing was written, try again")]
    Changed {
        /// The file that changed.
        file: &'static str,
    },
    /// The lock, a file's previous contents, or the encoding of a document
    /// could not be obtained. Nothing was written.
    #[error("the import could not start writing {file}: {reason}")]
    Prepare {
        /// The file concerned.
        file: &'static str,
        /// The reason.
        reason: String,
    },
    /// A write failed part-way. The files written before it were put back.
    #[error("writing {file} failed: {reason}; the files written before it were {}", if *.restored { "restored" } else { "NOT all restored" })]
    Write {
        /// The file whose write failed.
        file: &'static str,
        /// The reason.
        reason: String,
        /// Whether every file already written got its previous contents back.
        restored: bool,
    },
}

/// What a committed transaction saved.
#[derive(Clone, Debug)]
pub struct TransactionOutcome {
    /// The hosts as now saved.
    pub hosts: HostBook,
    /// The groups as now saved.
    pub groups: GroupBook,
    /// The forwarding rules as now saved.
    pub forwards: ForwardBook,
    /// The files that were written, in order.
    pub files_written: Vec<&'static str>,
}

/// What an SSH configuration plan added through a transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SshImportApplied {
    /// Host records created.
    pub hosts: usize,
    /// Forwarding rules created (rules already saved are not repeated).
    pub forwards: usize,
}

/// The documents an import will write, held until [`Self::commit`].
#[derive(Clone, Debug)]
pub struct ImportTransaction {
    root: PathBuf,
    /// The bytes each file had when the documents were loaded, when they were.
    base: Option<[Option<Vec<u8>>; 3]>,
    hosts: HostBook,
    groups: GroupBook,
    forwards: ForwardBook,
    touched: [bool; 3],
}

type Writer<'a> = dyn FnMut(&Path, &str, &[u8]) -> Result<(), String> + 'a;

impl ImportTransaction {
    /// Loads the three documents from `root` and remembers their bytes, so a
    /// commit can tell whether anything else wrote them in the meantime.
    ///
    /// # Errors
    ///
    /// Returns the first file that could not be read or is not valid.
    pub fn begin(root: impl Into<PathBuf>) -> Result<Self, TransactionError> {
        let root = root.into();
        let mut base: [Option<Vec<u8>>; 3] = [None, None, None];
        for (slot, file) in base.iter_mut().zip(FILES) {
            *slot = read_previous(&root, file)
                .map_err(|reason| TransactionError::Load { file, reason })?;
        }
        let hosts = HostStore::at(&root)
            .load()
            .map_err(|error| TransactionError::Load {
                file: HOSTS_FILE,
                reason: error.to_string(),
            })?;
        let groups = GroupStore::at(&root)
            .load()
            .map_err(|error| TransactionError::Load {
                file: GROUPS_FILE,
                reason: error.to_string(),
            })?;
        let forwards = ForwardStore::at(&root)
            .load()
            .map_err(|error| TransactionError::Load {
                file: FORWARDS_FILE,
                reason: error.to_string(),
            })?;
        Ok(Self {
            root,
            base: Some(base),
            hosts,
            groups,
            forwards,
            touched: [false; 3],
        })
    }

    /// Starts from documents the caller already holds (for example a window
    /// whose writes are held back); the commit does not compare them with disk.
    #[must_use]
    pub fn over(
        root: impl Into<PathBuf>,
        hosts: HostBook,
        groups: GroupBook,
        forwards: ForwardBook,
    ) -> Self {
        Self {
            root: root.into(),
            base: None,
            hosts,
            groups,
            forwards,
            touched: [false; 3],
        }
    }

    /// The hosts as they will be saved.
    #[must_use]
    pub fn hosts(&self) -> &HostBook {
        &self.hosts
    }

    /// The groups as they will be saved.
    #[must_use]
    pub fn groups(&self) -> &GroupBook {
        &self.groups
    }

    /// The forwarding rules as they will be saved.
    #[must_use]
    pub fn forwards(&self) -> &ForwardBook {
        &self.forwards
    }

    /// Adds the records and groups of a client import.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionError::Plan`] when the plan does not fit; the held
    /// documents are then unchanged.
    pub fn apply_client_plan(
        &mut self,
        plan: &ClientImportPlan,
    ) -> Result<usize, TransactionError> {
        if plan.is_empty() {
            return Ok(0);
        }
        let mut hosts = self.hosts.clone();
        let mut groups = self.groups.clone();
        let count =
            plan.apply(&mut hosts, &mut groups)
                .map_err(|error| TransactionError::Plan {
                    reason: error.to_string(),
                })?;
        self.touched[1] |= groups != self.groups;
        self.hosts = hosts;
        self.groups = groups;
        self.touched[0] = true;
        Ok(count)
    }

    /// Adds the hosts and forwarding rules of an SSH configuration import.
    ///
    /// A rule is bound to the host of the same name (just created, or already
    /// saved) and is not added again when an identical rule is already saved.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionError::Plan`] when an edit or a rule does not fit;
    /// the held documents are then unchanged.
    pub fn apply_ssh_plan(
        &mut self,
        plan: &ImportPlan,
    ) -> Result<SshImportApplied, TransactionError> {
        let fail = |reason: String| TransactionError::Plan { reason };
        let mut hosts = self.hosts.clone();
        let created = plan
            .apply(&mut hosts)
            .map_err(|error| fail(error.to_string()))?;
        let mut forwards = self.forwards.clone();
        let mut added = 0;
        for planned in plan.forwards() {
            let host = hosts
                .hosts()
                .iter()
                .find(|host| host.name().eq_ignore_ascii_case(planned.alias()))
                .ok_or_else(|| {
                    fail(format!(
                        "forwarding for {} has no saved host",
                        planned.alias()
                    ))
                })?;
            let rule = planned
                .forward()
                .rule(host.id())
                .map_err(|error| fail(error.to_string()))?;
            let already = forwards.rules().iter().any(|saved| {
                saved.host() == host.id()
                    && saved.kind() == rule.kind()
                    && saved.listen() == rule.listen()
                    && saved.target() == rule.target()
            });
            if already {
                continue;
            }
            forwards
                .insert(rule)
                .map_err(|error| fail(error.to_string()))?;
            added += 1;
        }
        if created > 0 {
            self.touched[0] = true;
        }
        if added > 0 {
            self.touched[2] = true;
        }
        self.hosts = hosts;
        self.forwards = forwards;
        Ok(SshImportApplied {
            hosts: created,
            forwards: added,
        })
    }

    /// Writes every changed document, or none.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionError::Changed`] or [`TransactionError::Prepare`]
    /// when nothing was written, and [`TransactionError::Write`] when a write
    /// failed and the files before it were put back.
    pub fn commit(self) -> Result<TransactionOutcome, TransactionError> {
        self.commit_with(&mut |root, name, bytes| {
            write_atomic_file(root, name, bytes).map_err(|error| error.to_string())
        })
    }

    fn commit_with(self, write: &mut Writer<'_>) -> Result<TransactionOutcome, TransactionError> {
        let mut written: Vec<&'static str> = Vec::new();
        if self.touched.iter().any(|touched| *touched) {
            let encoded = [
                encode(HOSTS_FILE, &self.hosts)?,
                encode(GROUPS_FILE, &self.groups)?,
                encode(FORWARDS_FILE, &self.forwards)?,
            ];
            let _lock =
                StorageLock::acquire(&self.root).map_err(|error| TransactionError::Prepare {
                    file: HOSTS_FILE,
                    reason: error.to_string(),
                })?;
            let mut previous: [Option<Vec<u8>>; 3] = [None, None, None];
            for (index, file) in FILES.into_iter().enumerate() {
                let current = read_previous(&self.root, file)
                    .map_err(|reason| TransactionError::Prepare { file, reason })?;
                if let Some(base) = &self.base
                    && base[index] != current
                {
                    return Err(TransactionError::Changed { file });
                }
                previous[index] = current;
            }
            for (index, file) in FILES.into_iter().enumerate() {
                if !self.touched[index] {
                    continue;
                }
                if let Err(reason) = write(&self.root, file, &encoded[index]) {
                    let restored = restore(&self.root, &written, &previous);
                    return Err(TransactionError::Write {
                        file,
                        reason,
                        restored,
                    });
                }
                written.push(file);
            }
        }
        Ok(TransactionOutcome {
            hosts: self.hosts,
            groups: self.groups,
            forwards: self.forwards,
            files_written: written,
        })
    }
}

fn encode<T: serde::Serialize>(file: &'static str, value: &T) -> Result<Vec<u8>, TransactionError> {
    serde_json::to_vec_pretty(value).map_err(|error| TransactionError::Prepare {
        file,
        reason: error.to_string(),
    })
}

/// A file's bytes, or `None` when it does not exist.
fn read_previous(root: &Path, file: &str) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(root.join(file)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Puts back the files written so far; true when every one was restored.
fn restore(root: &Path, written: &[&'static str], previous: &[Option<Vec<u8>>; 3]) -> bool {
    let mut restored = true;
    for file in written.iter().rev() {
        let index = FILES.iter().position(|name| name == file).unwrap_or(0);
        let outcome = match &previous[index] {
            Some(bytes) => write_atomic_file(root, file, bytes).is_ok(),
            None => match std::fs::remove_file(root.join(file)) {
                Ok(()) => true,
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            },
        };
        restored &= outcome;
    }
    restored
}

#[cfg(test)]
mod tests {
    use shellune_core::{GroupPath, HostConfig};

    use super::*;
    use crate::import::{ImportReview, csv};

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "shellune-import-tx-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        root
    }

    fn seed(root: &Path) {
        let mut hosts = HostBook::new();
        hosts
            .insert(HostConfig::new("existing", "10.0.0.1", 22, "root").expect("valid"))
            .expect("inserted");
        HostStore::at(root).save(&hosts).expect("hosts saved");
        let groups =
            GroupBook::from_paths([GroupPath::parse("Old").expect("path")]).expect("groups");
        GroupStore::at(root).save(&groups).expect("groups saved");
        ForwardStore::at(root)
            .save(&ForwardBook::default())
            .expect("forwards saved");
    }

    fn snapshot(root: &Path) -> Vec<Option<Vec<u8>>> {
        FILES
            .iter()
            .map(|file| std::fs::read(root.join(file)).ok())
            .collect()
    }

    fn client_plan(hosts: &HostBook, groups: &GroupBook) -> ClientImportPlan {
        let preview = csv::from_bytes(
            "t.csv",
            b"name,host,user,group\nnew-1,10.0.0.2,ops,New/Sub\nnew-2,10.0.0.3,ops,\n",
        )
        .expect("parses");
        ImportReview::new(preview, hosts).plan(hosts, groups)
    }

    fn ssh_plan(hosts: &HostBook) -> ImportPlan {
        crate::ImportPreview::from_text(
            "config",
            "Host jumpbox\n  HostName 10.0.0.9\n  User me\n  LocalForward 8080 localhost:80\n",
        )
        .expect("parses")
        .plan(hosts)
    }

    #[test]
    fn a_commit_writes_hosts_groups_and_rules_together() {
        let root = temp_root("ok");
        seed(&root);
        let mut transaction = ImportTransaction::begin(&root).expect("begins");
        let plan = client_plan(transaction.hosts(), transaction.groups());
        assert_eq!(transaction.apply_client_plan(&plan).expect("applies"), 2);
        let ssh = ssh_plan(transaction.hosts());
        let applied = transaction.apply_ssh_plan(&ssh).expect("applies");
        assert_eq!(
            applied,
            SshImportApplied {
                hosts: 1,
                forwards: 1
            }
        );
        let outcome = transaction.commit().expect("commits");
        assert_eq!(outcome.files_written, FILES.to_vec());

        let hosts = HostStore::at(&root).load().expect("loads");
        assert_eq!(hosts.records().len(), 4);
        let groups = GroupStore::at(&root).load().expect("loads");
        assert!(groups.contains(&GroupPath::parse("New/Sub").expect("path")));
        assert_eq!(
            ForwardStore::at(&root).load().expect("loads").rules().len(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_write_part_way_puts_every_file_back() {
        for fail_at in [GROUPS_FILE, FORWARDS_FILE] {
            let root = temp_root("fail");
            seed(&root);
            let before = snapshot(&root);
            let mut transaction = ImportTransaction::begin(&root).expect("begins");
            let plan = client_plan(transaction.hosts(), transaction.groups());
            transaction.apply_client_plan(&plan).expect("applies");
            let ssh = ssh_plan(transaction.hosts());
            transaction.apply_ssh_plan(&ssh).expect("applies");

            let mut writes = Vec::new();
            let error = transaction
                .commit_with(&mut |root, name, bytes| {
                    if name == fail_at {
                        return Err("disk full".to_owned());
                    }
                    writes.push(name.to_owned());
                    write_atomic_file(root, name, bytes).map_err(|error| error.to_string())
                })
                .expect_err("the write fails");
            assert!(
                matches!(&error, TransactionError::Write { file, restored: true, .. } if *file == fail_at),
                "{error:?}"
            );
            assert!(
                writes.contains(&HOSTS_FILE.to_owned()),
                "hosts were written first"
            );
            assert_eq!(snapshot(&root), before, "every file is as it was");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_file_created_by_the_import_is_removed_when_a_later_write_fails() {
        let root = temp_root("fresh");
        let mut transaction = ImportTransaction::begin(&root).expect("begins");
        let plan = client_plan(transaction.hosts(), transaction.groups());
        transaction.apply_client_plan(&plan).expect("applies");
        let error = transaction
            .commit_with(&mut |root, name, bytes| {
                if name == GROUPS_FILE {
                    return Err("denied".to_owned());
                }
                write_atomic_file(root, name, bytes).map_err(|error| error.to_string())
            })
            .expect_err("the write fails");
        assert!(matches!(
            error,
            TransactionError::Write { restored: true, .. }
        ));
        assert!(!root.join(HOSTS_FILE).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_changed_after_begin_stops_the_commit_before_any_write() {
        let root = temp_root("changed");
        seed(&root);
        let mut transaction = ImportTransaction::begin(&root).expect("begins");
        let plan = client_plan(transaction.hosts(), transaction.groups());
        transaction.apply_client_plan(&plan).expect("applies");
        ForwardStore::at(&root)
            .save(&ForwardBook::default())
            .expect("saved");
        let mut changed = HostStore::at(&root).load().expect("loads");
        changed
            .insert(HostConfig::new("other", "10.0.0.50", 22, "x").expect("valid"))
            .expect("inserted");
        HostStore::at(&root).save(&changed).expect("saved");
        let before = snapshot(&root);
        let error = transaction.commit().expect_err("refused");
        assert_eq!(error, TransactionError::Changed { file: HOSTS_FILE });
        assert_eq!(snapshot(&root), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dropping_a_transaction_writes_nothing() {
        let root = temp_root("drop");
        seed(&root);
        let before = snapshot(&root);
        let mut transaction = ImportTransaction::begin(&root).expect("begins");
        let plan = client_plan(transaction.hosts(), transaction.groups());
        transaction.apply_client_plan(&plan).expect("applies");
        drop(transaction);
        assert_eq!(snapshot(&root), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn applying_the_same_plan_twice_is_refused_and_leaves_the_documents() {
        let root = temp_root("twice");
        let mut transaction = ImportTransaction::begin(&root).expect("begins");
        let plan = client_plan(transaction.hosts(), transaction.groups());
        transaction.apply_client_plan(&plan).expect("applies");
        let hosts = serde_json::to_vec(transaction.hosts()).expect("encodes");
        assert!(matches!(
            transaction.apply_client_plan(&plan),
            Err(TransactionError::Plan { .. })
        ));
        assert_eq!(
            serde_json::to_vec(transaction.hosts()).expect("encodes"),
            hosts
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
