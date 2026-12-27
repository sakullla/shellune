//! The files a batch task and its runs live in (R19).
//!
//! Three things are written, and each says something different:
//!
//! * `batch/tasks.json` holds the saved definitions. Opening it starts nothing: a
//!   task is a definition and its targets are already snapshots, so reading the file
//!   cannot dial, cannot open a session and cannot run a command.
//! * `batch/runs/<run>.json` holds the summary of one run: the frozen task, the state
//!   of every host and of every step, plus the exit result. The result list reads this.
//! * `batch/runs/<run>.jsonl` is the append-only log: one JSON object per line, one
//!   line per thing that happened. It is appended rather than rewritten, so a run's
//!   output is never held in memory as one value, and a crash cannot lose the lines
//!   that were already written.
//!
//! A summary is the fold of its log (the fold lives in `shellune_core::BatchRun::apply`),
//! which is why the two can be rebuilt from each other and cannot disagree about what
//! happened. A restart marks every run that was still going as interrupted; nothing is
//! replayed.
//!
//! A log line that was cut off by a crash is tolerated when the log is read back: the
//! last incomplete line is reported as a torn tail and skipped, while damage anywhere
//! else is corruption and is reported instead of being guessed at.

use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shellune_core::{
    BATCH_FORMAT_VERSION, BatchBook, BatchEvent, BatchEventKind, BatchRun, BatchRunId, RunState,
};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Directory, inside the data directory, that holds the tasks and the runs.
pub const DIRECTORY: &str = "batch";

/// Name of the task document inside that directory.
pub const TASKS_FILE_NAME: &str = "tasks.json";

/// Directory, inside the batch directory, that holds one summary and one log per run.
pub const RUNS_DIRECTORY: &str = "runs";

/// How much of a log's end is read at a time while the store looks for its last line.
///
/// Only the sequence number of the last line is needed to append the next one, so the
/// store reads the end of the file instead of the whole log: a run with thousands of
/// hosts must not become slower with every line it writes.
///
/// The window is a read size, never a limit on a line. A line longer than the window
/// is read one window at a time until its start is found, because a long line is still
/// a line that was written in full.
const TAIL_WINDOW: u64 = 8 * 1024;

const TASKS_LABEL: &str = "batch tasks";
const RUN_LABEL: &str = "batch run";
const LOG_LABEL: &str = "batch run log";

/// The batch tasks and the runs of this data directory.
#[derive(Clone, Debug)]
pub struct BatchStore {
    root: PathBuf,
}

impl BatchStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store beside the hosts, the workspace and the preferences.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the batch files live in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory that holds the task document and the run directory.
    #[must_use]
    pub fn directory(&self) -> PathBuf {
        self.root.join(DIRECTORY)
    }

    /// The task document.
    #[must_use]
    pub fn tasks_path(&self) -> PathBuf {
        self.directory().join(TASKS_FILE_NAME)
    }

    /// The directory that holds one summary and one log per run.
    #[must_use]
    pub fn runs_dir(&self) -> PathBuf {
        self.directory().join(RUNS_DIRECTORY)
    }

    /// The summary of one run.
    #[must_use]
    pub fn run_path(&self, run: BatchRunId) -> PathBuf {
        self.runs_dir().join(format!("{run}.json"))
    }

    /// The append-only log of one run.
    #[must_use]
    pub fn log_path(&self, run: BatchRunId) -> PathBuf {
        self.runs_dir().join(format!("{run}.jsonl"))
    }

    /// Reads the saved tasks.
    ///
    /// A missing file is a first run and yields an empty book. Reading starts nothing.
    ///
    /// # Errors
    ///
    /// Returns the read failure, a damaged or newer document, or a stored task this
    /// build would not have written.
    pub fn load_tasks(&self) -> Result<BatchBook, PersistError> {
        load_versioned(
            &self.directory(),
            TASKS_FILE_NAME,
            BATCH_FORMAT_VERSION,
            TASKS_LABEL,
            |book: &BatchBook| book.validate(),
        )
    }

    /// Reads the saved tasks, upgrading a document the previous build wrote.
    ///
    /// Version 0.4.4 saved a task by loading a default `BatchBook` first, and a default
    /// book declares format version 0 - a document this build refuses to read. A machine
    /// that saved one task with that build therefore holds
    /// `{"version": 0, "tasks": [...]}`, and would never be able to save again unless
    /// the user deleted the file by hand.
    ///
    /// Such a document is migrated in place: it is read as a book, checked by the same
    /// shape and definition rules the current format uses, and rewritten at the current
    /// version through the atomic writer. Anything doubtful - damaged JSON, a newer
    /// version, a secret field, a task this build would not have written - is refused
    /// and the file is left exactly as it was, so the evidence of what went wrong is
    /// never deleted by a migration.
    ///
    /// # Errors
    ///
    /// Returns the read failure, a damaged or newer document, or a stored task this
    /// build would not have written.
    pub fn load_tasks_upgrading(&self) -> Result<BatchBook, PersistError> {
        let path = self.tasks_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // A first save starts an empty book at the current format instead of the
            // version a default book declares.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BatchBook::new()),
            Err(error) => {
                return Err(PersistError::Read {
                    label: TASKS_LABEL,
                    path,
                    reason: error.to_string(),
                });
            }
        };
        let corrupt = |path: PathBuf, reason: String| PersistError::Corrupt {
            label: TASKS_LABEL,
            path,
            reason,
        };
        // Only a document that says version 0 is migrated. Everything else is read by
        // the strict reader, which already reports a newer version, a missing version
        // and damage without touching the file.
        let version = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("version").and_then(|number| number.as_u64()));
        if version != Some(0) {
            return self.load_tasks();
        }
        let legacy: BatchBook = serde_json::from_str(&text)
            .map_err(|error| corrupt(path.clone(), error.to_string()))?;
        legacy
            .validate()
            .map_err(|reason| corrupt(path.clone(), reason))?;
        let mut upgraded = BatchBook::new();
        for task in legacy.tasks() {
            upgraded.insert(task.clone());
        }
        // The write is atomic: a failure leaves the version 0 file in place.
        self.save_tasks(&upgraded)?;
        Ok(upgraded)
    }

    /// Writes the saved tasks atomically.
    ///
    /// # Errors
    ///
    /// Returns a directory, encode, write or replace failure; the previous file stays
    /// as it was.
    pub fn save_tasks(&self, book: &BatchBook) -> Result<(), PersistError> {
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: TASKS_LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.directory(), TASKS_FILE_NAME, TASKS_LABEL, &bytes)
    }

    /// Writes the summary of one run atomically.
    ///
    /// It is written on every state change the result list shows, and it is the file a
    /// restart reads to decide what was interrupted.
    ///
    /// # Errors
    ///
    /// Returns a directory, encode, write or replace failure.
    pub fn save_run(&self, run: &BatchRun) -> Result<(), PersistError> {
        let document = RunDocument {
            version: BATCH_FORMAT_VERSION,
            run: run.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| PersistError::Encode {
            label: RUN_LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(
            &self.runs_dir(),
            &format!("{}.json", run.id()),
            RUN_LABEL,
            &bytes,
        )
    }

    /// Reads the summary of one run.
    ///
    /// # Errors
    ///
    /// Returns the read failure, a damaged or newer document, or a summary whose
    /// hosts and steps do not match its task.
    pub fn load_run(&self, run: BatchRunId) -> Result<BatchRun, PersistError> {
        let path = self.run_path(run);
        let text = std::fs::read_to_string(&path).map_err(|error| PersistError::Read {
            label: RUN_LABEL,
            path: path.clone(),
            reason: error.to_string(),
        })?;
        let document: RunDocument =
            serde_json::from_str(&text).map_err(|error| PersistError::Corrupt {
                label: RUN_LABEL,
                path: path.clone(),
                reason: error.to_string(),
            })?;
        if document.version > BATCH_FORMAT_VERSION {
            return Err(PersistError::UnsupportedVersion {
                label: RUN_LABEL,
                path,
                found: document.version,
                supported: BATCH_FORMAT_VERSION,
            });
        }
        document
            .run
            .validate()
            .map_err(|problem| PersistError::Corrupt {
                label: RUN_LABEL,
                path: self.run_path(run),
                reason: problem.to_string(),
            })?;
        Ok(document.run)
    }

    /// Every run this store has a summary for, newest first.
    ///
    /// # Errors
    ///
    /// Returns the directory read failure. A missing directory is a store that never
    /// ran a task and yields no runs.
    pub fn list_runs(&self) -> Result<Vec<BatchRunId>, PersistError> {
        let directory = self.runs_dir();
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(PersistError::Read {
                    label: RUN_LABEL,
                    path: directory,
                    reason: error.to_string(),
                });
            }
        };
        let mut runs: Vec<(u64, BatchRunId)> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| PersistError::Read {
                label: RUN_LABEL,
                path: directory.clone(),
                reason: error.to_string(),
            })?;
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Some(run_id) = BatchRunId::parse(stem) else {
                continue;
            };
            let modified = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_secs());
            runs.push((modified, run_id));
        }
        runs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        Ok(runs.into_iter().map(|(_, run)| run).collect())
    }

    /// Appends one line to a run's log and returns the event it wrote.
    ///
    /// The sequence number continues from the last complete line, so a caller that
    /// emits an event twice still produces a monotonic log. The line is flushed to the
    /// operating system before the call returns, which is what makes the log the part
    /// of a run that survives a crash.
    ///
    /// # Errors
    ///
    /// Returns a directory, encode, prior-log or write failure. A refused append
    /// leaves the log as it was.
    pub fn append(
        &self,
        run: BatchRunId,
        kind: BatchEventKind,
        at_unix: u64,
    ) -> Result<BatchEvent, PersistError> {
        let directory = self.runs_dir();
        let dir_error = |path: PathBuf, error: std::io::Error| PersistError::CreateDirectory {
            label: LOG_LABEL,
            path,
            reason: error.to_string(),
        };
        crate::store::ensure_private_dir(&self.root)
            .map_err(|error| dir_error(self.root.clone(), error))?;
        let batch_dir = self.directory();
        crate::store::ensure_private_dir(&batch_dir)
            .map_err(|error| dir_error(batch_dir, error))?;
        crate::store::ensure_private_dir(&directory)
            .map_err(|error| dir_error(directory.clone(), error))?;
        let _lock = crate::store::StorageLock::acquire(&directory).map_err(|error| {
            PersistError::Write {
                label: LOG_LABEL,
                path: self.log_path(run),
                reason: error.to_string(),
            }
        })?;
        let path = self.log_path(run);
        let (mut file, next) = open_for_append(&path)?;
        let event = BatchEvent::new(next, at_unix, kind);
        let mut line = serde_json::to_string(&event).map_err(|error| PersistError::Encode {
            label: LOG_LABEL,
            reason: error.to_string(),
        })?;
        line.push('\n');
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|error| PersistError::Write {
                label: LOG_LABEL,
                path,
                reason: error.to_string(),
            })?;
        Ok(event)
    }

    /// Reads a run's log back, tolerating a last line that a crash cut off.
    ///
    /// # Errors
    ///
    /// Returns the read failure, or corruption for damage that is not the last line.
    pub fn read_events(&self, run: BatchRunId) -> Result<RunLog, PersistError> {
        let path = self.log_path(run);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(RunLog::default()),
            Err(error) => {
                return Err(PersistError::Read {
                    label: LOG_LABEL,
                    path,
                    reason: error.to_string(),
                });
            }
        };
        // A crash can cut a line in the middle of a character, so the bytes are
        // decoded leniently: a fragment that is not even UTF-8 is still only the tail
        // this reader skips, while damage before it still has to parse as an event.
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text
            .split('\n')
            .enumerate()
            .filter_map(|(index, line)| {
                let line = line.trim();
                if line.is_empty() {
                    return None;
                }
                Some((index, line))
            })
            .map(|(_, line)| line)
            .collect();
        let last = lines.len().saturating_sub(1);
        let mut events = Vec::with_capacity(lines.len());
        let mut tail_ignored = false;
        for (index, line) in lines.drain(..).enumerate() {
            match serde_json::from_str::<BatchEvent>(line) {
                Ok(event) => events.push(event),
                Err(error) if index == last => {
                    tail_ignored = true;
                    let _ = error;
                }
                Err(error) => {
                    return Err(PersistError::Corrupt {
                        label: LOG_LABEL,
                        path,
                        reason: format!("line {} is not an event: {error}", index + 1),
                    });
                }
            }
        }
        Ok(RunLog {
            events,
            tail_ignored,
            head_skipped: false,
        })
    }

    /// The end of a run's log, as the events that fit in `max_bytes`.
    ///
    /// This is the bounded read the task centre uses when it rebuilds one host's
    /// output on demand: a run with thousands of hosts must not be loaded whole to
    /// show the last screenful of one of them. The file is read from its end, so a
    /// log of any length costs one seek and one read.
    ///
    /// The first line of such a read can begin in the middle of a line, and is
    /// dropped as the fragment it is; `head_skipped` says whether that happened. The
    /// last line is tolerated the same way [Self::read_events] tolerates a torn tail,
    /// and a complete line that is not an event is still corruption.
    ///
    /// # Errors
    ///
    /// Returns the read failure, or corruption for a complete line that is not an
    /// event.
    pub fn read_events_tail(
        &self,
        run: BatchRunId,
        max_bytes: usize,
    ) -> Result<RunLog, PersistError> {
        let path = self.log_path(run);
        let read = |reason: String| PersistError::Read {
            label: LOG_LABEL,
            path: path.clone(),
            reason,
        };
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(RunLog::default()),
            Err(error) => return Err(read(error.to_string())),
        };
        let length = file
            .metadata()
            .map_err(|error| read(error.to_string()))?
            .len();
        let window = u64::try_from(max_bytes).unwrap_or(u64::MAX);
        let start = length.saturating_sub(window);
        // A read that starts past the beginning starts somewhere in the middle of the
        // file. One byte before the window says whether that is a line boundary.
        let starts_on_a_line = if start == 0 {
            true
        } else {
            file.seek(SeekFrom::Start(start - 1))
                .map_err(|error| read(error.to_string()))?;
            let mut previous = [0u8; 1];
            file.read_exact(&mut previous)
                .map_err(|error| read(error.to_string()))?;
            previous[0] == b'\n'
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| read(error.to_string()))?;
        let text = String::from_utf8_lossy(&bytes);
        let mut parts: Vec<&str> = text.split('\n').collect();
        if !starts_on_a_line && !parts.is_empty() {
            parts.remove(0);
        }
        let lines: Vec<&str> = parts
            .into_iter()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let last = lines.len().saturating_sub(1);
        let mut events = Vec::with_capacity(lines.len());
        let mut tail_ignored = false;
        for (index, line) in lines.into_iter().enumerate() {
            match serde_json::from_str::<BatchEvent>(line) {
                Ok(event) => events.push(event),
                Err(_) if index == last => tail_ignored = true,
                Err(error) => {
                    return Err(PersistError::Corrupt {
                        label: LOG_LABEL,
                        path,
                        reason: format!("a complete line is not an event: {error}"),
                    });
                }
            }
        }
        Ok(RunLog {
            events,
            tail_ignored,
            head_skipped: start > 0,
        })
    }

    /// Marks every unfinished run as interrupted, the way a restart does.
    ///
    /// The marking is recorded as an event *and* written into the summary, so both
    /// say the same thing after the restart. Nothing is replayed.
    ///
    /// # Errors
    ///
    /// Returns the first read, append or write failure. Runs already finished are left
    /// exactly as they were.
    pub fn recover_interrupted(&self, at_unix: u64) -> Result<Vec<BatchRunId>, PersistError> {
        let mut recovered = Vec::new();
        for run in self.list_runs()? {
            let mut summary = self.load_run(run)?;
            if summary.state().is_finished() {
                continue;
            }
            summary.mark_interrupted();
            self.append(
                run,
                BatchEventKind::RunState {
                    state: RunState::Interrupted,
                },
                at_unix,
            )?;
            self.save_run(&summary)?;
            recovered.push(run);
        }
        Ok(recovered)
    }
}

/// The offset of the last `\n` before `limit`, or `None` when there is none.
///
/// The file is read backwards one [`TAIL_WINDOW`] at a time, so a line longer than the
/// window costs one more read instead of being mistaken for a fragment.
fn newline_before(file: &mut std::fs::File, limit: u64) -> std::io::Result<Option<u64>> {
    let mut end = limit;
    let mut buffer = vec![0u8; usize::try_from(TAIL_WINDOW).unwrap_or(0)];
    while end > 0 {
        let window = end.min(TAIL_WINDOW);
        let start = end - window;
        let width = usize::try_from(window).unwrap_or(0);
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buffer[..width])?;
        if let Some(index) = buffer[..width].iter().rposition(|byte| *byte == b'\n') {
            return Ok(Some(start + index as u64));
        }
        end = start;
    }
    Ok(None)
}

/// The bytes of the last complete line that ends at `end`, where `end` is just past a
/// `\n`.
///
/// The line is read in full however long it is, because a long line was still written
/// completely. Empty lines are stepped over: the store never writes one on purpose, and
/// a reader only cares about the last event.
fn last_line_before(file: &mut std::fs::File, end: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut end = end;
    while end > 1 {
        let text_end = end - 1;
        let start = newline_before(file, text_end)?.map_or(0, |index| index + 1);
        if start < text_end {
            let mut line = vec![0u8; usize::try_from(text_end - start).unwrap_or(0)];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut line)?;
            return Ok(Some(line));
        }
        end = start;
    }
    Ok(None)
}

/// Opens a run's log for appending, repairing a line a crash cut off.
///
/// A fragment at the end of the file is not an event: it was never a complete line, so
/// it is cut off before the next line is written. Damage anywhere before the last
/// complete line is corruption and is refused, because writing after it would bury the
/// evidence of what went wrong.
///
/// The last complete line is read in full, however long it is. The window is only how
/// much is read at a time while scanning backwards, so a line longer than the window is
/// still a line, and is never refused for its length.
///
/// The answer is the open file and the sequence number the next line gets.
fn open_for_append(path: &Path) -> Result<(std::fs::File, u64), PersistError> {
    let read = |reason: String| PersistError::Read {
        label: LOG_LABEL,
        path: path.to_owned(),
        reason,
    };
    let write = |reason: String| PersistError::Write {
        label: LOG_LABEL,
        path: path.to_owned(),
        reason,
    };
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| write(error.to_string()))?;
    crate::store::tighten_file_permissions(&file).map_err(|error| write(error.to_string()))?;
    let length = file
        .metadata()
        .map_err(|error| read(error.to_string()))?
        .len();
    if length == 0 {
        return Ok((file, 0));
    }
    // Where the last complete line ends. Everything before that newline was written
    // in full; only the bytes after it were cut off by a crash, so only they are lost.
    let complete =
        match newline_before(&mut file, length).map_err(|error| read(error.to_string()))? {
            Some(index) => index + 1,
            // Not one complete line: the crash left a fragment and nothing else.
            None => 0,
        };
    let mut last_seq = None;
    if let Some(bytes) =
        last_line_before(&mut file, complete).map_err(|error| read(error.to_string()))?
    {
        let text = String::from_utf8_lossy(&bytes);
        let line = text.trim();
        if !line.is_empty() {
            let event: BatchEvent =
                serde_json::from_str(line).map_err(|error| PersistError::Corrupt {
                    label: LOG_LABEL,
                    path: path.to_owned(),
                    reason: error.to_string(),
                })?;
            last_seq = Some(event.seq());
        }
    }
    if complete < length {
        file.set_len(complete)
            .map_err(|error| write(error.to_string()))?;
    }
    file.seek(SeekFrom::Start(complete))
        .map_err(|error| write(error.to_string()))?;
    Ok((file, last_seq.map_or(0, |seq| seq.saturating_add(1))))
}

/// The summary document on disk: the format it uses and the run itself.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunDocument {
    version: u32,
    run: BatchRun,
}

/// A run's log as it was read back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunLog {
    events: Vec<BatchEvent>,
    tail_ignored: bool,
    head_skipped: bool,
}

impl RunLog {
    /// Every complete event, in the order it was appended.
    #[must_use]
    pub fn events(&self) -> &[BatchEvent] {
        &self.events
    }

    /// Whether the log ended with a line that was cut off and skipped.
    #[must_use]
    pub fn tail_ignored(&self) -> bool {
        self.tail_ignored
    }

    /// Whether the read started past the beginning of the log.
    ///
    /// A bounded read that began at the end of the file says so, so a caller can show
    /// "the log continues above" instead of presenting a tail as the whole run.
    #[must_use]
    pub fn head_skipped(&self) -> bool {
        self.head_skipped
    }

    /// Rebuilds a run by folding this log over its summary.
    ///
    /// The result is what the log says the run was, which a caller can compare with
    /// the stored summary instead of trusting either one alone.
    ///
    /// # Errors
    ///
    /// Returns the fold problem for an event that does not fit the run it names.
    pub fn replay(&self, mut run: BatchRun) -> Result<BatchRun, shellune_core::BatchProblem> {
        for event in &self.events {
            run.apply(event)?;
        }
        Ok(run)
    }
}
