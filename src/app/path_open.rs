//! File paths recognised in terminal output (R6): where a hovered path points and
//! how a click opens it.
//!
//! Recognition lives in `shellune-terminal`; this module only decides what the
//! recognised text means for one pane - a file on this computer or one on the
//! server the session talks to - and turns a click into an editor command or the
//! system's own opener. Nothing here touches a window, so it is tested directly.

use std::path::{Path, PathBuf};

/// Where a hovered path points, resolved against the pane it was printed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathTarget {
    /// A file on this computer that exists.
    Local(PathBuf),
    /// An absolute POSIX path on the server of an SSH session.
    Remote(String),
}

/// A clicked path and the position the output pointed at in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathOpen {
    /// The file.
    pub target: PathTarget,
    /// The 1-based line, when the output named one.
    pub line: Option<u32>,
    /// The 1-based column, when the output named one.
    pub col: Option<u32>,
}

/// Resolves `text` the way the local shell that printed it would.
///
/// `~` and `~/...` start at `home`; a relative path starts at the directory the
/// shell reported (OSC 7). Without a reported directory a relative path is `None`:
/// the shell may have changed directory without saying so, and guessing could
/// open a different file with the same name.
#[must_use]
pub fn resolve_local(text: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = text.strip_prefix("~/") {
        return home.map(|home| join_native(home.to_path_buf(), rest));
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return Some(join_native(PathBuf::new(), text));
    }
    Some(join_native(cwd?.to_path_buf(), text))
}

/// `base` followed by each component of `relative`, so the result uses the
/// platform's own separator (output may say `src/a.rs` on Windows) and `.`
/// components are dropped.
fn join_native(mut base: PathBuf, relative: &str) -> PathBuf {
    for component in Path::new(relative).components() {
        if !matches!(component, std::path::Component::CurDir) {
            base.push(component);
        }
    }
    base
}

/// Resolves `text` printed by a remote shell into an absolute POSIX path.
///
/// A relative path needs the directory the shell reported; `~` paths are left
/// alone (`None`), because the server's home directory is not known here.
#[must_use]
pub fn resolve_remote(text: &str, cwd: Option<&str>) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('~') {
        return None;
    }
    let joined = if text.starts_with('/') {
        text.to_owned()
    } else {
        let cwd = cwd.filter(|cwd| cwd.starts_with('/'))?;
        format!("{}/{text}", cwd.trim_end_matches('/'))
    };
    Some(normalize_posix(&joined))
}

/// Removes `.` and `..` steps and repeated slashes from an absolute POSIX path.
fn normalize_posix(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The directory a remote path is in and its own name, for listing the directory
/// and selecting the entry. The root has no name.
#[must_use]
pub fn remote_parent_and_name(path: &str) -> (String, Option<String>) {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(at) if !trimmed[at + 1..].is_empty() => {
            let parent = if at == 0 { "/" } else { &trimmed[..at] };
            (parent.to_owned(), Some(trimmed[at + 1..].to_owned()))
        }
        _ => ("/".to_owned(), None),
    }
}

/// How a click opens a local file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenPlan {
    /// Run the user's editor command.
    Editor {
        /// The program.
        program: String,
        /// Its arguments, with the placeholders filled in.
        args: Vec<String>,
    },
    /// Hand the file to the system's default application.
    System(PathBuf),
}

/// Plans opening `path` at `line`/`col`.
///
/// `template` is the editor setting, such as `code -g {path}:{line}:{col}`: it is
/// split into words like a shell would (single and double quotes group words) and
/// `{path}`, `{line}` and `{col}` are filled in each word; a missing line or
/// column is `1`. A template without `{path}` gets the path as its last word. No
/// shell runs it, so nothing in the path is ever interpreted. A blank template, or
/// one that names no program, opens the file with the system default.
#[must_use]
pub fn plan_open(
    template: Option<&str>,
    path: &Path,
    line: Option<u32>,
    col: Option<u32>,
) -> OpenPlan {
    let Some(words) = template
        .map(split_words)
        .filter(|words| words.first().is_some_and(|program| !program.is_empty()))
    else {
        return OpenPlan::System(path.to_path_buf());
    };
    let path_text = path.to_string_lossy();
    let line = line.unwrap_or(1).to_string();
    let col = col.unwrap_or(1).to_string();
    let mut has_path = false;
    let mut filled = words.into_iter().map(|word| {
        has_path |= word.contains("{path}");
        word.replace("{path}", &path_text)
            .replace("{line}", &line)
            .replace("{col}", &col)
    });
    let program = filled.next().unwrap_or_default();
    let mut args: Vec<String> = filled.collect();
    if !has_path {
        args.push(path_text.into_owned());
    }
    OpenPlan::Editor { program, args }
}

/// Splits a command template into words: whitespace separates them, and single or
/// double quotes keep spaces inside one word.
fn split_words(template: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for character in template.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => current.push(character),
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                in_word = true;
            }
            None if character.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            None => {
                current.push(character);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// Builds a safe local browser URL (`http://127.0.0.1:<port>`, `http://[::1]:<port>`, or
/// a validated loopback IPv4 bind) for an active local port forward (R8).
///
/// Rejects zero ports and any non-loopback / non-wildcard / malformed host so `Open in Browser`
/// can never emit non-local URLs or untrusted schemes.
#[must_use]
pub fn local_forward_browser_url(listen_host: &str, listen_port: u16) -> Option<String> {
    if listen_port == 0 {
        return None;
    }
    let trimmed = listen_host.trim().trim_matches(|c| c == '[' || c == ']');
    let host = if trimmed.is_empty()
        || trimmed == "0.0.0.0"
        || trimmed == "*"
        || trimmed == "127.0.0.1"
        || trimmed.eq_ignore_ascii_case("localhost")
    {
        "127.0.0.1".to_owned()
    } else if trimmed == "::" || trimmed == "::1" {
        "[::1]".to_owned()
    } else if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) if v4.is_loopback() => v4.to_string(),
            std::net::IpAddr::V4(v4) if v4.is_unspecified() => "127.0.0.1".to_owned(),
            std::net::IpAddr::V6(v6) if v6.is_loopback() || v6.is_unspecified() => {
                "[::1]".to_owned()
            }
            _ => return None,
        }
    } else {
        return None;
    };
    Some(format!("http://{host}:{listen_port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_paths_resolve_against_the_reported_directory_only() {
        let cwd = Path::new("/work/project");
        let home = Path::new("/home/me");
        assert_eq!(
            resolve_local("src/main.rs", Some(cwd), Some(home)),
            Some(PathBuf::from("/work/project/src/main.rs"))
        );
        assert_eq!(
            resolve_local("./a.txt", Some(cwd), Some(home)),
            Some(PathBuf::from("/work/project/a.txt"))
        );
        assert_eq!(
            resolve_local("./src/./main.rs", Some(cwd), Some(home)),
            Some(cwd.join("src").join("main.rs"))
        );
        // No reported directory: a relative path is not guessed.
        assert_eq!(resolve_local("./a.txt", None, Some(home)), None);
        assert_eq!(resolve_local("a.txt", None, Some(home)), None);
        assert_eq!(
            resolve_local("~/notes.md", None, Some(home)),
            Some(PathBuf::from("/home/me/notes.md"))
        );
        #[cfg(windows)]
        assert_eq!(
            resolve_local("src/main.rs", Some(Path::new(r"C:\work")), None)
                .map(|path| path.to_string_lossy().into_owned()),
            Some(r"C:\work\src\main.rs".to_owned()),
            "forward slashes from the output become native separators"
        );
        #[cfg(unix)]
        assert_eq!(
            resolve_local("/etc/hosts", None, None),
            Some(PathBuf::from("/etc/hosts"))
        );
    }

    #[test]
    fn remote_paths_need_an_absolute_start_and_are_normalized() {
        assert_eq!(
            resolve_remote("src/../lib/x.rs", Some("/srv/app/")),
            Some("/srv/app/lib/x.rs".to_owned())
        );
        assert_eq!(
            resolve_remote("/var//log/./syslog", None),
            Some("/var/log/syslog".to_owned())
        );
        assert_eq!(resolve_remote("x.rs", None), None);
        assert_eq!(resolve_remote("~/x.rs", Some("/srv")), None);
    }

    #[test]
    fn a_remote_path_splits_into_its_directory_and_name() {
        assert_eq!(
            remote_parent_and_name("/srv/app/x.rs"),
            ("/srv/app".to_owned(), Some("x.rs".to_owned()))
        );
        assert_eq!(
            remote_parent_and_name("/x.rs"),
            ("/".to_owned(), Some("x.rs".to_owned()))
        );
        assert_eq!(remote_parent_and_name("/"), ("/".to_owned(), None));
    }

    #[test]
    fn the_editor_template_is_filled_word_by_word() {
        let path = Path::new("/w/my file.rs");
        assert_eq!(
            plan_open(Some("code -g {path}:{line}:{col}"), path, Some(12), Some(4)),
            OpenPlan::Editor {
                program: "code".to_owned(),
                args: vec!["-g".to_owned(), "/w/my file.rs:12:4".to_owned()],
            }
        );
        assert_eq!(
            plan_open(Some("'/Apps/My Editor' --line {line}"), path, None, None),
            OpenPlan::Editor {
                program: "/Apps/My Editor".to_owned(),
                args: vec![
                    "--line".to_owned(),
                    "1".to_owned(),
                    "/w/my file.rs".to_owned()
                ],
            }
        );
    }

    #[test]
    fn no_template_opens_with_the_system_default() {
        let path = Path::new("/w/a.txt");
        assert_eq!(
            plan_open(None, path, Some(3), None),
            OpenPlan::System(path.to_path_buf())
        );
        assert_eq!(
            plan_open(Some("   "), path, None, None),
            OpenPlan::System(path.to_path_buf())
        );
    }

    #[test]
    fn local_forward_browser_url_allows_only_safe_local_binds() {
        assert_eq!(
            local_forward_browser_url("127.0.0.1", 8080).as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            local_forward_browser_url("0.0.0.0", 3000).as_deref(),
            Some("http://127.0.0.1:3000")
        );
        assert_eq!(
            local_forward_browser_url("localhost", 5173).as_deref(),
            Some("http://127.0.0.1:5173")
        );
        assert_eq!(
            local_forward_browser_url("::1", 8080).as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(
            local_forward_browser_url("[::]", 9000).as_deref(),
            Some("http://[::1]:9000")
        );
        assert_eq!(
            local_forward_browser_url("127.0.1.1", 4000).as_deref(),
            Some("http://127.0.1.1:4000")
        );
        assert_eq!(local_forward_browser_url("127.0.0.1", 0), None);
        assert_eq!(local_forward_browser_url("example.com", 8080), None);
        assert_eq!(local_forward_browser_url("10.0.0.5", 8080), None);
        assert_eq!(local_forward_browser_url("javascript:alert(1)", 8080), None);
    }
}
