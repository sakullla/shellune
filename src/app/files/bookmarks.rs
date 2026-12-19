//! Keep the visible browser intact until the directory actually opens.
use super::*;
use shellune_storage::templates::bookmarks::{Bookmark, Location};

#[derive(Default)]
pub(super) struct ConnectionBookmarks {
    location: Option<Location>,
    temporary: Vec<Bookmark>,
    pending: HashMap<FileSource, u64>,
    errors: Vec<(FileSource, BrowseFailure)>,
}

impl ConnectionBookmarks {
    pub(super) fn cancel(&mut self, source: FileSource) {
        self.pending.remove(&source);
    }

    pub(super) fn cancel_all(&mut self) {
        self.pending.clear();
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
        let Some(browser) = side_mut(files, source) else {
            return false;
        };
        if browser.is_waiting() {
            return false;
        }
        let request = browser.background_list(path);
        let number = request.request();
        let channel = match source {
            FileSource::Local => &mut files.local,
            FileSource::Remote => &mut files.remote,
        };
        files.bookmarks.cancel(source);
        if !channel.send(request) {
            return false;
        }
        files.bookmarks.pending.insert(source, number);
        self.stop_following(session, source);
        true
    }

    pub(crate) fn take_bookmark_errors(&mut self) -> Vec<(FileSource, BrowseFailure)> {
        self.sessions
            .values_mut()
            .flat_map(|files| files.bookmarks.errors.drain(..))
            .collect()
    }
}

impl SessionFiles {
    pub(super) fn resolve_bookmark(
        &mut self,
        source: FileSource,
        response: BrowseResponse,
    ) -> Option<BrowseResponse> {
        if self.bookmarks.pending.get(&source) != Some(&response.request()) {
            return Some(response);
        }
        self.bookmarks.cancel(source);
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
                            self.local_marked.clear();
                            self.local_selected = None;
                        }
                        FileSource::Remote => {
                            self.remote_marked.clear();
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
