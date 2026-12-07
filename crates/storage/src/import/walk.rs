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

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "shellune-import-walk-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn write(&self, relative: &str, bytes: &[u8]) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, bytes).expect("written");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // A link is removed as a link; its target (a parent) is removed by the
            // walk itself.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Makes `link` a directory link to `target`: a symbolic link, or on Windows
    /// without the right to create one, a junction. Returns whether it worked.
    pub(crate) fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(target, link).is_ok() {
                return true;
            }
            std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|output| output.status.success())
                && link.exists()
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, link);
            false
        }
    }

    fn names(found: &[FoundFile], root: &Path) -> Vec<String> {
        found
            .iter()
            .map(|(path, folders)| {
                format!(
                    "{} in {:?}",
                    path.strip_prefix(root)
                        .unwrap_or(path)
                        .display()
                        .to_string()
                        .replace('\\', "/"),
                    folders
                )
            })
            .collect()
    }

    #[test]
    fn files_are_listed_in_name_order_with_their_folders() {
        let dir = TempDir::new("order");
        dir.write("b.xsh", b"");
        dir.write("A/z.xsh", b"");
        dir.write("A/B/y.xsh", b"");
        dir.write("a.txt", b"");
        let found = session_files(ImportClient::Xshell, dir.path(), &|path, _| {
            path.extension().is_some_and(|ext| ext == "xsh")
        })
        .expect("listed");
        assert_eq!(
            names(&found, dir.path()),
            [
                r#"A/B/y.xsh in ["A", "B"]"#,
                r#"A/z.xsh in ["A"]"#,
                r#"b.xsh in []"#,
            ]
        );
    }

    #[test]
    fn a_folder_that_links_back_to_its_parent_is_not_entered() {
        let dir = TempDir::new("loop");
        dir.write("Prod/web.xsh", b"");
        let looped = dir.path().join("Prod").join("again");
        if !link_dir(dir.path(), &looped) {
            eprintln!("skipped: this system cannot create a directory link");
            return;
        }
        let found = session_files(ImportClient::Xshell, dir.path(), &|_, _| true)
            .expect("the loop is not followed");
        assert_eq!(names(&found, dir.path()), [r#"Prod/web.xsh in ["Prod"]"#]);
        // Remove the link first so cleaning up cannot follow it either.
        let _ = std::fs::remove_file(&looped).or_else(|_| std::fs::remove_dir(&looped));
    }

    #[test]
    fn a_tree_deeper_than_the_limit_is_refused() {
        let dir = TempDir::new("deep");
        let mut path = dir.path().to_path_buf();
        for _ in 0..=MAX_FOLDER_DEPTH {
            path.push("d");
        }
        std::fs::create_dir_all(&path).expect("deep dirs");
        std::fs::write(path.join("s.ini"), b"").expect("written");
        let error =
            session_files(ImportClient::SecureCrt, dir.path(), &|_, _| true).expect_err("too deep");
        assert!(error.to_string().contains("levels deep"), "{error}");
    }
}
