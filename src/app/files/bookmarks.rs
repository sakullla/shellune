//! Keep the visible browser intact until the directory actually opens.
use super::*;
use shellune_storage::templates::bookmarks::{Bookmark, Location};
use std::collections::HashSet;

struct Probe {
    number: u64,
    refreshing: bool,
}

#[derive(Default)]
pub(super) struct ConnectionBookmarks {
    location: Option<Location>,
    temporary: Vec<Bookmark>,
    pending: HashMap<FileSource, Probe>,
    // A completed write still needs a refresh if navigation is cancelled.
    deferred: HashSet<FileSource>,
    errors: Vec<(FileSource, BrowseFailure)>,
}

impl ConnectionBookmarks {
    pub(super) fn cancel(&mut self, source: FileSource) {
        if self
            .pending
            .remove(&source)
            .is_some_and(|probe| probe.refreshing)
        {
            self.deferred.insert(source);
        }
    }

    pub(super) fn cancel_all(&mut self) {
        self.pending.clear();
        self.deferred.clear();
        self.errors.clear();
    }
}

impl FileViews {
    /// Only a saved SSH configuration at the time of login may supply a
    /// persistent remote key. Saving a quick connection later does not qualify.
    pub(crate) fn bind_bookmark_host(
        &mut self,
        session: SessionId,
        host: &shellune_core::HostConfig,
    ) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.bookmarks.location = Some(Location::ssh(host));
        }
    }

    pub(crate) fn bookmark_host(&self, session: SessionId) -> Option<&Location> {
        self.sessions.get(&session)?.bookmarks.location.as_ref()
    }

    pub(crate) fn temporary_bookmarks(&mut self, session: SessionId) -> Option<&mut Vec<Bookmark>> {
        Some(&mut self.sessions.get_mut(&session)?.bookmarks.temporary)
    }

    pub(crate) fn open_bookmark(
        &mut self,
        session: SessionId,
        source: FileSource,
        path: String,
    ) -> bool {
        let Some(files) = self.sessions.get_mut(&session) else {
            return false;
        };
        if !files.probe_directory(source, path, false) {
            return false;
        }
        self.stop_following(session, source);
        true
    }

    /// The visible directory and its entries must stay bound to a newly
    /// opened action, even when the user has already requested a bookmark.
    pub(crate) fn cancel_bookmark(&mut self, session: SessionId, source: FileSource) {
        if let Some(files) = self.sessions.get_mut(&session) {
            files.bookmarks.cancel(source);
        }
    }

    /// A completed transfer is not a user navigation. Coalesce refreshes
    /// until we know which directory the panel will actually display.
    pub(crate) fn refresh_after_write(&mut self, session: SessionId, source: FileSource) {
        if let Some(files) = self.sessions.get_mut(&session)
            && (files.bookmarks.pending.contains_key(&source)
                || files.bookmarks.deferred.contains(&source))
        {
            files.bookmarks.deferred.insert(source);
        } else {
            self.refresh_in(session, source);
        }
    }

    pub(crate) fn take_bookmark_errors(&mut self) -> Vec<(FileSource, BrowseFailure)> {
        self.sessions
            .values_mut()
            .flat_map(|files| files.bookmarks.errors.drain(..))
            .collect()
    }
}

impl SessionFiles {
    pub(super) fn flush_bookmark_refresh(&mut self, source: FileSource) {
        if !self.bookmarks.deferred.contains(&source)
            || self.bookmarks.pending.contains_key(&source)
        {
            return;
        }
        let Some(browser) = side_mut(self, source) else {
            return;
        };
        if browser.is_waiting() {
            return;
        }
        let path = browser.current_directory().map(str::to_owned);
        self.bookmarks.deferred.remove(&source);
        if let Some(path) = path {
            self.probe_directory(source, path, true);
        }
    }

    fn probe_directory(&mut self, source: FileSource, path: String, refreshing: bool) -> bool {
        let Some(browser) = side_mut(self, source) else {
            return false;
        };
        if browser.is_waiting() {
            return false;
        }
        let request = browser.background_list(path);
        let number = request.request();
        let channel = match source {
            FileSource::Local => &mut self.local,
            FileSource::Remote => &mut self.remote,
        };
        self.bookmarks.cancel(source);
        if !channel.send(request) {
            return false;
        }
        self.bookmarks
            .pending
            .insert(source, Probe { number, refreshing });
        true
    }

    pub(super) fn resolve_bookmark(
        &mut self,
        source: FileSource,
        response: BrowseResponse,
    ) -> Option<BrowseResponse> {
        if self
            .bookmarks
            .pending
            .get(&source)
            .is_none_or(|probe| probe.number != response.request())
        {
            return Some(response);
        }
        self.bookmarks.pending.remove(&source);
        match response {
            BrowseResponse::Listed { path, entries, .. } => {
                // A successful probe replaces the listing via the browser's
                // normal foreground path, without a second SFTP round trip.
                let browser = side_mut(self, source)?;
                let changed = browser.path() != Some(&path);
                let request = browser.begin_list(&path).request();
                if changed {
                    match source {
                        FileSource::Local => {
                            self.local_marked = Default::default();
                            self.local_selected = None;
                        }
                        FileSource::Remote => {
                            self.remote_marked = Default::default();
                            self.remote_selected = None;
                        }
                    }
                }
                Some(BrowseResponse::Listed {
                    request,
                    path,
                    entries,
                })
            }
            BrowseResponse::Failed { failure, .. } => {
                self.bookmarks.errors.push((source, failure));
                None
            }
            BrowseResponse::Changed { .. } => None,
        }
    }
}
