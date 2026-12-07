//! A shell program the user can run on this machine (R2, R6).
//!
//! The type carries what a picker and a session title need — a human name, the
//! program to start, its arguments, working directory and extra environment — and
//! nothing about how it is spawned. Spawning belongs to the terminal crate, which is
//! the layer that can report a real launch failure, so this model stays usable in a
//! window-less test.
//!
//! A shell configured by the user is kept in the device-local preferences: a path such
//! as `C:\Program Files\Git\bin\bash.exe` only means something on the machine that
//! chose it, so the record never travels with a backup or a sync.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where a shell entry came from (R6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalShellKind {
    /// A shell this build finds on its own (PowerShell, cmd, the login shell...).
    #[default]
    Builtin,
    /// A distribution of the Windows Subsystem for Linux.
    Wsl {
        /// The distribution name `wsl.exe -d` takes.
        distro: String,
    },
    /// Git for Windows' Bash.
    GitBash,
    /// A shell configured by the user.
    Custom,
}

/// One environment variable a shell starts with.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShellEnvVar {
    /// The variable name.
    pub name: String,
    /// Its value.
    pub value: String,
}

impl ShellEnvVar {
    /// A variable from a name and a value.
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

/// One shell executable available on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LocalShell {
    name: String,
    program: String,
    /// Arguments passed to the program, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    /// The directory the shell starts in, when it is not the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
    /// Extra environment variables, applied after the terminal's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env: Vec<ShellEnvVar>,
    /// Where the entry came from.
    #[serde(default, skip_serializing_if = "is_builtin")]
    kind: LocalShellKind,
}

fn is_builtin(kind: &LocalShellKind) -> bool {
    *kind == LocalShellKind::Builtin
}

impl LocalShell {
    /// Builds a shell entry from a display name and the program to start.
    ///
    /// An empty name falls back to the program, so a picker never shows a blank
    /// entry.
    #[must_use]
    pub fn new(name: impl Into<String>, program: impl Into<String>) -> Self {
        let program = program.into();
        let name = name.into();
        let name = if name.trim().is_empty() {
            program.clone()
        } else {
            name.trim().to_owned()
        };
        Self {
            name,
            program,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            kind: LocalShellKind::Builtin,
        }
    }

    /// Name shown in the shell picker and in the session title.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Program passed to the PTY.
    #[must_use]
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Arguments passed to the program.
    #[must_use]
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The directory the shell starts in, when one was chosen.
    #[must_use]
    pub fn cwd(&self) -> Option<&std::path::Path> {
        self.cwd.as_deref()
    }

    /// Extra environment variables.
    #[must_use]
    pub fn env(&self) -> &[ShellEnvVar] {
        &self.env
    }

    /// Where the entry came from.
    #[must_use]
    pub fn kind(&self) -> &LocalShellKind {
        &self.kind
    }

    /// The same shell with these arguments.
    #[must_use]
    pub fn with_args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// The same shell starting in this directory; `None` keeps the default.
    #[must_use]
    pub fn with_cwd(mut self, cwd: Option<impl Into<PathBuf>>) -> Self {
        self.cwd = cwd
            .map(Into::into)
            .filter(|path| !path.as_os_str().is_empty());
        self
    }

    /// The same shell with these extra environment variables.
    #[must_use]
    pub fn with_env(mut self, env: impl IntoIterator<Item = ShellEnvVar>) -> Self {
        self.env = env
            .into_iter()
            .filter(|var| !var.name.trim().is_empty())
            .collect();
        self
    }

    /// The same shell, marked as coming from `kind`.
    #[must_use]
    pub fn with_kind(mut self, kind: LocalShellKind) -> Self {
        self.kind = kind;
        self
    }
}

impl std::fmt::Display for LocalShell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_name_falls_back_to_the_program() {
        let shell = LocalShell::new("  ", "pwsh.exe");
        assert_eq!(shell.name(), "pwsh.exe");
        assert_eq!(shell.program(), "pwsh.exe");
        assert_eq!(shell.to_string(), "pwsh.exe");
    }

    #[test]
    fn a_named_shell_keeps_both_fields() {
        let shell = LocalShell::new("PowerShell 7", "pwsh.exe");
        assert_eq!(shell.name(), "PowerShell 7");
        assert_eq!(shell.program(), "pwsh.exe");
        assert_ne!(shell.name(), shell.program());
        assert!(shell.args().is_empty());
        assert_eq!(shell.cwd(), None);
        assert!(shell.env().is_empty());
        assert_eq!(shell.kind(), &LocalShellKind::Builtin);
    }

    #[test]
    fn a_configured_shell_keeps_its_arguments_directory_environment_and_kind() {
        let shell = LocalShell::new("Ubuntu", "wsl.exe")
            .with_args(["-d", "Ubuntu"])
            .with_cwd(Some("/tmp"))
            .with_env([
                ShellEnvVar::new("LANG", "C.UTF-8"),
                ShellEnvVar::new(" ", "x"),
            ])
            .with_kind(LocalShellKind::Wsl {
                distro: "Ubuntu".into(),
            });
        assert_eq!(shell.args(), ["-d", "Ubuntu"]);
        assert_eq!(shell.cwd(), Some(std::path::Path::new("/tmp")));
        assert_eq!(shell.env(), [ShellEnvVar::new("LANG", "C.UTF-8")]);
        let text = serde_json::to_string(&shell).expect("encodes");
        let back: LocalShell = serde_json::from_str(&text).expect("decodes");
        assert_eq!(back, shell);
    }

    #[test]
    fn a_plain_shell_is_stored_with_only_its_name_and_program() {
        let shell = LocalShell::new("cmd", "cmd.exe");
        assert_eq!(
            serde_json::to_string(&shell).expect("encodes"),
            r#"{"name":"cmd","program":"cmd.exe"}"#
        );
    }
}
