//! Listing the session files below a directory, safely.
//!
//! Xshell and SecureCRT keep one file per session and file them in folders, so a
//! session directory is read recursively. A folder that is a symbolic link or a
//! junction is not entered: it can point back at one of its own parents, and
//! following it would never end. The nesting is bounded too, so even a directory
//! tree built to be deep cannot exhaust the stack. A file that is a link is read
//! when it points at a file, since it cannot lead anywhere else.

use std::path::{Path, PathBuf};

use super::{ImportClient, SourceError};

/// How many folders deep below the chosen directory a session may be filed.
///
/// No client's own folder tree comes close; a deeper tree is refused rather than
/// read part of the way.
pub(crate) const MAX_FOLDER_DEPTH: usize = 32;

/// One session file and the folders between the chosen directory and it,
/// outermost first.
pub(crate) type FoundFile = (PathBuf, Vec<String>);

/// Every file below `root` that `accept` takes, in a stable (sorted) order.
///
/// `accept` is given the file's path and whether it sits directly in `root`.
/// Directory links are left out; a tree deeper than [`MAX_FOLDER_DEPTH`] is an
/// error naming the folder that went too deep.
pub(crate) fn session_files(
    client: ImportClient,
    root: &Path,
    accept: &dyn Fn(&Path, bool) -> bool,
) -> Result<Vec<FoundFile>, SourceError> {
    let mut out = Vec::new();
    walk(client, root, &mut Vec::new(), accept, &mut out)?;
    Ok(out)
}

/// Lists `dir`, whose folders below the root are `folders`; entries are visited
/// in name order, a folder's files where the folder sorts. The recursion is at
/// most [`MAX_FOLDER_DEPTH`] deep.
fn walk(
    client: ImportClient,
    dir: &Path,
    folders: &mut Vec<String>,
    accept: &dyn Fn(&Path, bool) -> bool,
    out: &mut Vec<FoundFile>,
) -> Result<(), SourceError> {
    let error = |reason: String| SourceError::new(client, dir.display().to_string(), None, reason);
    let mut entries: Vec<(PathBuf, std::fs::FileType)> = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| error(e.to_string()))? {
        let entry = entry.map_err(|e| error(e.to_string()))?;
        // The entry's own type: a link is reported as a link, not as what it
        // points at (on Windows a junction counts as a link too).
        let kind = entry.file_type().map_err(|e| error(e.to_string()))?;
        entries.push((entry.path(), kind));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, kind) in entries {
        if kind.is_dir() {
            if folders.len() >= MAX_FOLDER_DEPTH {
                return Err(error(format!(
                    "the folders nest more than {MAX_FOLDER_DEPTH} levels deep"
                )));
            }
            folders.push(
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
            let walked = walk(client, &path, folders, accept, out);
            folders.pop();
            walked?;
            continue;
        }
        let is_file = if kind.is_symlink() {
            // A link is read only when what it points at is a file.
            std::fs::metadata(&path).is_ok_and(|target| target.is_file())
        } else {
            kind.is_file()
        };
        if is_file && accept(&path, folders.is_empty()) {
            out.push((path, folders.clone()));
        }
    }
    Ok(())
}
