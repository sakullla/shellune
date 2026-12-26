//! A search reads one directory at a time over the session's existing SFTP
//! channel. It borrows request numbers, never the visible browser's cursor.

use super::{FileSource, FileViews, SessionFiles};
use shellune_core::{BrowseFailure, BrowseResponse, DirEntry, SessionId, join_path};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Phase {
    Confirm,
    Running,
    Complete,
    Stopped,
    Disconnected,
    Limited,
}

#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub relative: String,
    entry: DirEntry,
}

pub(crate) struct FileSearch {
    pub root: String,
    pub query: String,
    pub phase: Phase,
    pub matches: Vec<Hit>,
    pub skipped: usize,
    pub first_error: Option<(String, BrowseFailure)>,
    pub cursor: Option<usize>,
    needle: String,
    queue: VecDeque<String>,
    pending: Option<(u64, String)>,
}

pub(super) struct Reveal {
    request: u64,
    directory: String,
    entry: DirEntry,
    answered: bool,
}

impl FileSearch {
    fn new(root: String) -> Self {
        Self {
            root,
            query: String::new(),
            phase: Phase::Confirm,
            matches: Vec::new(),
            skipped: 0,
            first_error: None,
            cursor: None,
            needle: String::new(),
            queue: VecDeque::new(),
            pending: None,
        }
    }

    fn finish(&mut self, phase: Phase) {
        self.phase = phase;
        self.pending = None;
        self.queue.clear();
    }

    fn receive(&mut self, response: &BrowseResponse) -> bool {
        let Some((request, directory)) = self.pending.as_ref() else {
            return false;
        };
        if *request != response.request() {
            return false;
        }
        let directory = directory.clone();
        self.pending = None;
        match response {
            BrowseResponse::Listed { path, entries, .. } if *path == directory => {
                for entry in entries {
                    // Never follow symlinks, including links back to an ancestor.
                    // DirEntry only admits a single component other than "." or "..".
                    let full_path = join_path(&directory, entry.name());
                    if entry.is_directory() {
                        self.queue.push_back(full_path.clone());
                    }
                    if entry.name().to_lowercase().contains(&self.needle) {
                        let relative =
                            full_path[self.root.trim_end_matches('/').len() + 1..].to_owned();
                        self.matches.push(Hit {
                            relative,
                            entry: entry.clone(),
                        });
                    }
                    // A huge tree must not exhaust the UI process. Keep all
                    // results collected so far and mark the search incomplete.
                    if self.matches.len() + self.queue.len() >= 50_000 {
                        self.finish(Phase::Limited);
                        break;
                    }
                }
            }
            BrowseResponse::Failed { failure, .. } if failure.is_connection_lost() => {
                self.finish(Phase::Disconnected);
            }
            BrowseResponse::Failed { failure, .. } => {
                self.skipped += 1;
                self.first_error.get_or_insert((directory, failure.clone()));
            }
            _ => self.skipped += 1,
        }
        true
    }
}

impl SessionFiles {
    pub(super) fn search_response(&mut self, response: &BrowseResponse) -> bool {
        self.search
            .as_mut()
            .is_some_and(|search| search.receive(response))
    }

    pub(super) fn advance_search(&mut self) -> bool {
        let Some(search) = &mut self.search else {
            return false;
        };
        if search.phase != Phase::Running || search.pending.is_some() {
            return false;
        }
        let Some(path) = search.queue.pop_front() else {
            search.finish(Phase::Complete);
            return true;
        };
        let request = self.remote_browser.background_list(path.clone());
        let number = request.request();
        if self.remote.send(request) {
            search.pending = Some((number, path));
        } else {
            search.finish(Phase::Disconnected);
        }
        true
    }

    // Resolve the selection only against the listing explicitly requested by
    // the click. A later navigation or refresh supersedes an unfinished reveal.
    pub(super) fn resolve_reveal(&mut self, request: u64) {
        let Some(reveal) = &mut self.reveal else {
            return;
        };
        if reveal.request != request || self.remote_browser.state().failure().is_some() {
            self.reveal = None;
            return;
        }
        reveal.answered = true;
        let browser = &self.remote_browser;
        let name = reveal.entry.name();
        // A rotated log can have a replacement with exactly the same name and
        // kind. Compare all attributes reported by SFTP, including size and
        // modification time, without opening the file or following links.
        if browser.current_directory() == Some(reveal.directory.as_str())
            && browser.entry(name) == Some(&reveal.entry)
        {
            self.remote_filter.clear();
            if name.starts_with('.') {
                self.remote_show_hidden = true;
            }
            self.remote_selected = Some(name.to_owned());
        } else {
            self.remote_selected = None;
        }
    }
}

impl FileViews {
    pub(crate) fn search(&self, session: SessionId) -> Option<&FileSearch> {
        self.sessions.get(&session)?.search.as_ref()
    }

    pub(crate) fn prepare_search(&mut self, session: SessionId) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let Some(root) = files.remote_browser.current_directory() else {
            return false;
        };
        if files.remote_browser.is_changing() || !files.remote_pending.is_empty() {
            return false;
        }
        files.search = Some(FileSearch::new(root.to_owned()));
        true
    }

    pub(crate) fn start_search(&mut self, session: SessionId, name: &str) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let Some(search) = &mut files.search else {
            return false;
        };
        if search.phase != Phase::Confirm || name.trim().is_empty() {
            return false;
        }
        search.phase = Phase::Running;
        search.query = name.to_owned();
        search.needle = name.trim().to_lowercase();
        search.queue.push_back(search.root.clone());
        files.advance_search()
    }

    pub(crate) fn stop_search(&mut self, session: SessionId) {
        if let Some(files) = self.sessions.get_mut(&session)
            && let Some(search) = &mut files.search
            && search.phase == Phase::Running
        {
            search.finish(Phase::Stopped);
        }
    }

    pub(crate) fn close_search(&mut self, session: SessionId) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.search = None;
        }
    }

    pub(crate) fn move_search_cursor(&mut self, session: SessionId, down: bool) -> Option<usize> {
        let search = self.sessions.get_mut(&session)?.search.as_mut()?;
        let end = search.matches.len().checked_sub(1)?;
        let index = match (search.cursor, down) {
            (Some(index), true) => (index + 1).min(end),
            (Some(index), false) => index.saturating_sub(1),
            (None, true) => 0,
            (None, false) => end,
        };
        search.cursor = Some(index);
        Some(index)
    }

    pub(crate) fn locate_hit(&mut self, session: SessionId, index: usize) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        let Some(search) = &files.search else {
            return false;
        };
        let Some(hit) = search.matches.get(index) else {
            return false;
        };
        let directory = match hit.relative.rsplit_once('/') {
            Some((parent, _)) => join_path(&search.root, parent),
            None => search.root.clone(),
        };
        let request = files.remote_browser.begin_list(&directory);
        files.reveal = Some(Reveal {
            request: request.request(),
            directory,
            entry: hit.entry.clone(),
            answered: false,
        });
        files.remote_selected = None;
        files.remote_marked = Default::default();
        files.search = None;
        if !super::deliver(files, FileSource::Remote, request) {
            files.reveal = None;
        }
        self.stop_following(session, FileSource::Remote);
        true
    }

    /// A target that disappeared after the search must not silently select a
    /// similarly named entry. The view scrolls or reports this once per click.
    pub(crate) fn take_reveals(&mut self) -> Vec<(SessionId, String, bool)> {
        self.sessions
            .iter_mut()
            .filter_map(|(&id, files)| {
                if !files.reveal.as_ref()?.answered {
                    return None;
                }
                let reveal = files.reveal.take()?;
                let name = reveal.entry.name();
                let present = files.remote_selected.as_deref() == Some(name);
                Some((id, join_path(&reveal.directory, name), present))
            })
            .collect()
    }
}
