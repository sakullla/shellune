//! The local shell profiles a user configures in Settings (R6).
//!
//! A profile is a [`LocalShell`] with a name, a program, its arguments, a working
//! directory and extra environment variables. It stays on this device: a path such as
//! `C:\Program Files\Git\bin\bash.exe` means something only on the machine that chose
//! it. The form keeps every value as text until it is saved, and [`ProfileDraft::build`]
//! is the one place the text becomes a shell, so the rules are tested without a window.

use std::path::PathBuf;

use shellune_core::{LocalShell, LocalShellKind, ShellEnvVar};

use crate::app::copy::{self, Locale};

/// The fields of the profile form, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileDraft {
    /// The name shown in the shell lists.
    pub name: String,
    /// The program to start.
    pub program: String,
    /// The arguments, as [`split_args`] reads them.
    pub args: String,
    /// The working directory; blank keeps the default.
    pub cwd: String,
    /// The environment, as [`parse_env`] reads it.
    pub env: String,
}

impl ProfileDraft {
    /// The form filled with a saved profile.
    #[must_use]
    pub fn of(shell: &LocalShell) -> Self {
        Self {
            name: shell.name().to_owned(),
            program: shell.program().to_owned(),
            args: join_args(shell.args()),
            cwd: shell
                .cwd()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            env: format_env(shell.env()),
        }
    }

    /// The profile this form describes, or what to change first.
    ///
    /// `others` are the names already in the shell lists, besides the profile being
    /// edited: two shells of the same name could not be told apart, nor chosen as the
    /// default by name.
    ///
    /// # Errors
    ///
    /// The sentence to show, in `locale`.
    pub fn build(&self, others: &[&str], locale: Locale) -> Result<LocalShell, String> {
        let strings = copy::telnet_for(locale);
        let program = self.program.trim();
        if program.is_empty() {
            return Err(strings.shell_program_missing.to_owned());
        }
        let args = split_args(&self.args).map_err(|()| strings.shell_args_invalid.to_owned())?;
        let env = parse_env(&self.env).map_err(|entry| {
            strings
                .shell_env_invalid
                .replace("{line}", &entry.to_string())
        })?;
        let shell = LocalShell::new(self.name.trim(), program);
        if others.iter().any(|name| *name == shell.name()) {
            return Err(strings.shell_name_taken.to_owned());
        }
        let cwd = self.cwd.trim();
        Ok(shell
            .with_args(args)
            .with_cwd((!cwd.is_empty()).then(|| PathBuf::from(cwd)))
            .with_env(env)
            .with_kind(LocalShellKind::Custom))
    }
}

/// Splits the text of a profile's argument field into arguments.
///
/// Spaces separate arguments; a double-quoted run keeps its spaces, and `\"` inside
/// quotes is a literal quote.
///
/// # Errors
///
/// Returns `Err(())` when a quote is not closed.
#[allow(clippy::result_unit_err)]
pub fn split_args(text: &str) -> Result<Vec<String>, ()> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut started = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                started = true;
            }
            '\\' if in_quotes && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            ch if ch.is_whitespace() && !in_quotes => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            ch => {
                current.push(ch);
                started = true;
            }
        }
    }
    if in_quotes {
        return Err(());
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

/// Writes arguments back as the text [`split_args`] reads.
#[must_use]
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty() || arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Reads `NAME=value; NAME2=value2` into variables. Blank entries are skipped.
///
/// # Errors
///
/// The one-based number of the first entry that is not `NAME=value`.
pub fn parse_env(text: &str) -> Result<Vec<ShellEnvVar>, usize> {
    let mut vars = Vec::new();
    for (index, entry) in text.split([';', '\n']).enumerate() {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name, value)) = entry.split_once('=') else {
            return Err(index + 1);
        };
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(index + 1);
        }
        vars.push(ShellEnvVar::new(name, value));
    }
    Ok(vars)
}

/// Writes variables back as the text [`parse_env`] reads.
#[must_use]
pub fn format_env(vars: &[ShellEnvVar]) -> String {
    vars.iter()
        .map(|var| format!("{}={}", var.name, var.value))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_split_on_spaces_and_keep_quoted_runs() {
        assert_eq!(
            split_args(r#"-d Ubuntu  --cd "C:\My Files" "say \"hi\"" """#).expect("valid"),
            vec!["-d", "Ubuntu", "--cd", r"C:\My Files", r#"say "hi""#, ""]
        );
        assert_eq!(split_args("   ").expect("valid"), Vec::<String>::new());
        assert!(split_args(r#"--login "open"#).is_err());
        let args = vec!["-d".to_owned(), "My Distro".to_owned(), String::new()];
        assert_eq!(split_args(&join_args(&args)).expect("valid"), args);
    }

    #[test]
    fn the_environment_is_name_value_pairs_separated_by_semicolons() {
        assert_eq!(
            parse_env("LANG=C.UTF-8; ; EDITOR = vim ;EMPTY=").expect("valid"),
            vec![
                ShellEnvVar::new("LANG", "C.UTF-8"),
                ShellEnvVar::new("EDITOR", " vim"),
                ShellEnvVar::new("EMPTY", ""),
            ]
        );
        assert_eq!(parse_env("A=1; nonsense"), Err(2));
        assert_eq!(parse_env("=1"), Err(1));
        let vars = vec![ShellEnvVar::new("A", "1"), ShellEnvVar::new("B", "x=y")];
        assert_eq!(parse_env(&format_env(&vars)).expect("valid"), vars);
    }

    #[test]
    fn a_profile_is_built_with_its_arguments_directory_and_environment() {
        let draft = ProfileDraft {
            name: " Dev bash ".to_owned(),
            program: r"C:\Tools\bash.exe".to_owned(),
            args: "--login -i".to_owned(),
            cwd: r" C:\work ".to_owned(),
            env: "LANG=C.UTF-8".to_owned(),
        };
        let shell = draft
            .build(&["PowerShell"], Locale::English)
            .expect("valid");
        assert_eq!(shell.name(), "Dev bash");
        assert_eq!(shell.program(), r"C:\Tools\bash.exe");
        assert_eq!(shell.args(), ["--login", "-i"]);
        assert_eq!(shell.cwd(), Some(std::path::Path::new(r"C:\work")));
        assert_eq!(shell.env(), [ShellEnvVar::new("LANG", "C.UTF-8")]);
        assert_eq!(shell.kind(), &LocalShellKind::Custom);
        assert_eq!(
            ProfileDraft::of(&shell).build(&[], Locale::English),
            Ok(shell)
        );
    }

    #[test]
    fn a_profile_without_a_program_or_with_a_taken_name_is_refused() {
        let missing = ProfileDraft {
            name: "x".to_owned(),
            ..ProfileDraft::default()
        };
        assert_eq!(
            missing.build(&[], Locale::English),
            Err(copy::ENGLISH_TELNET.shell_program_missing.to_owned())
        );
        let taken = ProfileDraft {
            name: "PowerShell".to_owned(),
            program: "pwsh.exe".to_owned(),
            ..ProfileDraft::default()
        };
        assert_eq!(
            taken.build(&["PowerShell"], Locale::Chinese),
            Err(copy::CHINESE_TELNET.shell_name_taken.to_owned())
        );
        let quotes = ProfileDraft {
            program: "bash".to_owned(),
            args: "\"open".to_owned(),
            ..ProfileDraft::default()
        };
        assert!(quotes.build(&[], Locale::English).is_err());
        let env = ProfileDraft {
            program: "bash".to_owned(),
            env: "A=1;B".to_owned(),
            ..ProfileDraft::default()
        };
        assert_eq!(
            env.build(&[], Locale::English),
            Err("Entry 2 of the environment is not NAME=value.".to_owned())
        );
    }
}
