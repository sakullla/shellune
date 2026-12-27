//! Shell integration that loads itself, without touching the user's files (R1).
//!
//! Command blocks need the shell to report where a prompt, an input line, a
//! command's output and its end are (OSC 133 / OSC 633), and where it is (OSC 7).
//! Shells do not do that on their own, and asking users to edit their rc files is
//! what this module exists to avoid. Instead, a local shell is started so that it
//! reads its usual startup files and then the scripts embedded here:
//!
//! * zsh: `ZDOTDIR` points at an application-owned directory whose `.zshenv` hands
//!   `ZDOTDIR` straight back to the user's value and reads the user's own
//!   `.zshenv`; the hooks install themselves at the first prompt, after every
//!   other startup file ran;
//! * bash: `--rcfile` names an application-owned file that reads the user's own
//!   startup files in bash's order (the login files when a login shell was asked
//!   for, since `--rcfile` only applies to a non-login shell) and then the hooks;
//! * fish: `--init-command` sources the hooks after the user's `config.fish`;
//! * PowerShell 5.1 and 7: `-NoExit -EncodedCommand` carries the script inline, so
//!   no execution policy applies and `$PROFILE` still loads first.
//!
//! Every other shell (sh, dash, cmd, a WSL entry, Git Bash) starts exactly as
//! before. The scripts are written to a versioned directory the application owns
//! ([`install`]); when that fails, the shell starts without the integration.
//!
//! An SSH session cannot be started this way, so [`ssh_bootstrap_command`] builds
//! one line to type at the first remote prompt: it loads the same bash/zsh hooks
//! from memory, writes no file, and erases its own echo.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use shellune_core::LocalShell;

/// The directory under the application data directory the scripts are kept in.
pub const DIRECTORY_NAME: &str = "shell-integration";

const ZSHENV: &str = include_str!("shell_integration/zshenv.zsh");
const ZSH_HOOKS: &str = include_str!("shell_integration/zsh-hooks.zsh");
const BASHRC: &str = include_str!("shell_integration/bashrc.bash");
const BASH_HOOKS: &str = include_str!("shell_integration/bash-hooks.bash");
const FISH: &str = include_str!("shell_integration/fish.fish");
const POWERSHELL: &str = include_str!("shell_integration/powershell.ps1");

/// The files [`install`] writes, relative to the versioned directory.
const FILES: [(&str, &str); 5] = [
    ("zsh/.zshenv", ZSHENV),
    ("zsh/shellune-hooks.zsh", ZSH_HOOKS),
    ("bash/shellune.bash", BASHRC),
    ("bash/shellune-hooks.bash", BASH_HOOKS),
    ("fish/shellune.fish", FISH),
];

/// The longest encoded PowerShell command this module produces (ADR-1).
///
/// Windows allows about 32K characters on a command line; staying far below it
/// leaves room for the entry's own arguments and a longer path to the program.
pub const MAX_ENCODED_COMMAND: usize = 8 * 1024;

/// A shell the integration knows how to load into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntegratedShell {
    /// zsh, through `ZDOTDIR`.
    Zsh,
    /// bash, through `--rcfile`.
    Bash,
    /// fish, through `--init-command`.
    Fish,
    /// Windows PowerShell 5.1 or PowerShell 7, through `-EncodedCommand`.
    PowerShell,
}

impl IntegratedShell {
    /// The shell `program` is, judged by its file name the way the login flag is.
    ///
    /// `None` for every shell the integration does not cover; those start exactly
    /// as configured.
    #[must_use]
    pub fn from_program(program: &str) -> Option<Self> {
        // A Windows path is split on both separators, wherever this runs.
        let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        match name {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            "fish" => Some(Self::Fish),
            "pwsh" | "pwsh-preview" | "powershell" => Some(Self::PowerShell),
            _ => None,
        }
    }

    /// Whether the integration for this shell needs the installed script directory.
    ///
    /// PowerShell's script travels on its command line, so it never does.
    #[must_use]
    pub const fn needs_scripts(self) -> bool {
        !matches!(self, Self::PowerShell)
    }
}

/// The platform a command line is built for.
///
/// A parameter rather than a `cfg!` inside, so the command line every platform
/// produces can be asserted from one test host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOs {
    /// macOS: shells start as login shells.
    MacOs,
    /// Windows: only PowerShell is integrated; a `bash.exe` there is Git Bash or the
    /// WSL launcher, which cannot read a Windows path as its rc file.
    Windows,
    /// Linux and the other Unix systems.
    Other,
}

impl HostOs {
    /// The platform this build runs on.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// Whether a local shell should be started with the integration, and where its
/// scripts are.
///
/// Built once per application start by [`ShellIntegration::prepare`]; a caller with
/// the integration switched off passes no `ShellIntegration` at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellIntegration {
    scripts: Option<PathBuf>,
    install_error: Option<String>,
}

impl ShellIntegration {
    /// Writes the scripts under `data_dir` and remembers where they are.
    ///
    /// A failed write is kept as [`ShellIntegration::install_error`] for the log;
    /// zsh, bash and fish then start without the integration, while PowerShell,
    /// which needs no file, still gets it.
    #[must_use]
    pub fn prepare(data_dir: &Path) -> Self {
        match install(data_dir) {
            Ok(scripts) => Self::with_scripts(scripts),
            Err(error) => Self {
                scripts: None,
                install_error: Some(format!(
                    "the shell integration scripts could not be written under {}: {error}",
                    data_dir.display()
                )),
            },
        }
    }

    /// Integration with the scripts already installed in `scripts`.
    #[must_use]
    pub fn with_scripts(scripts: PathBuf) -> Self {
        Self {
            scripts: Some(scripts),
            install_error: None,
        }
    }

    /// The versioned directory the scripts are in, when they were written.
    #[must_use]
    pub fn scripts(&self) -> Option<&Path> {
        self.scripts.as_deref()
    }

    /// Why the scripts could not be written, if they could not.
    #[must_use]
    pub fn install_error(&self) -> Option<&str> {
        self.install_error.as_deref()
    }
}

/// The name of the versioned directory: the application version and a hash of the
/// scripts, so a changed script never reuses a directory an older build wrote.
#[must_use]
pub fn version() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, content) in FILES {
        for byte in name.bytes().chain([0]).chain(content.bytes()).chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{}-{hash:016x}", env!("CARGO_PKG_VERSION"))
}

/// Writes the scripts into `<data_dir>/shell-integration/<version>/` and returns
/// that directory.
///
/// Only files in that application-owned directory are written, and a file that
/// already has the right content is left alone. Each file is written to a
/// temporary name and renamed into place, so a second window starting at the same
/// moment never reads half a script.
///
/// # Errors
///
/// Returns the first I/O error; the caller then starts shells without the
/// integration.
pub fn install(data_dir: &Path) -> io::Result<PathBuf> {
    let root = data_dir.join(DIRECTORY_NAME).join(version());
    for (name, content) in FILES {
        let path = root.join(name);
        if std::fs::read(&path).is_ok_and(|existing| existing == content.as_bytes()) {
            continue;
        }
        let parent = path.parent().unwrap_or(&root);
        std::fs::create_dir_all(parent)?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("script");
        let temporary = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
        std::fs::write(&temporary, content)?;
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            // Another process may have put the same file in place first.
            if !std::fs::read(&path).is_ok_and(|existing| existing == content.as_bytes()) {
                return Err(error);
            }
        }
    }
    Ok(root)
}

/// How a shell's command line and environment change to load the integration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Injection {
    /// The shell the integration is for.
    pub shell: IntegratedShell,
    /// Variables set after the terminal's own and before the entry's.
    pub env: Vec<(String, String)>,
    /// Arguments placed right after the program, before the login flag and the
    /// entry's arguments.
    pub leading_args: Vec<String>,
    /// Arguments placed after the entry's own (PowerShell's switches have to come
    /// after any parameter the entry sets).
    pub trailing_args: Vec<String>,
    /// Whether the platform's login flag may still be added. bash reads its login
    /// files from the rc file instead, because `--rcfile` does not apply to a
    /// login shell.
    pub login_flag: bool,
    /// Entry arguments that are left out (bash's own login flags, for the same
    /// reason).
    pub dropped_args: &'static [&'static str],
    /// Entry variables that are left out because the integration carries them on
    /// (zsh's `ZDOTDIR`, which reaches the user's files as
    /// `SHELLUNE_USER_ZDOTDIR`).
    pub dropped_env: &'static [&'static str],
}

const BASH_LOGIN_ARGS: &[&str] = &["-l", "--login"];

/// How `shell` is started with the integration, or `None` when it is started
/// exactly as configured.
///
/// `scripts` is the directory [`install`] returned; without it only PowerShell is
/// integrated. `lookup` reads a variable of the environment the shell would
/// otherwise inherit (the terminal's, then the login environment's, then this
/// process's); the entry's own variables are read from `shell`.
#[must_use]
pub fn injection(
    shell: &LocalShell,
    scripts: Option<&Path>,
    os: HostOs,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<Injection> {
    let kind = IntegratedShell::from_program(shell.program())?;
    if kind != IntegratedShell::PowerShell && os == HostOs::Windows {
        return None;
    }
    let scripts = if kind.needs_scripts() {
        Some(scripts?)
    } else {
        None
    };
    let path = |name: &str| -> String {
        scripts
            .map(|scripts| scripts.join(name).to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut injection = Injection {
        shell: kind,
        env: Vec::new(),
        leading_args: Vec::new(),
        trailing_args: Vec::new(),
        login_flag: true,
        dropped_args: &[],
        dropped_env: &[],
    };
    match kind {
        IntegratedShell::Zsh => {
            let user_zdotdir = shell
                .env()
                .iter()
                .rev()
                .find(|variable| variable.name == "ZDOTDIR")
                .map(|variable| variable.value.clone())
                .or_else(|| lookup("ZDOTDIR"));
            injection.env.push(("ZDOTDIR".to_owned(), path("zsh")));
            if let Some(user) = user_zdotdir {
                injection
                    .env
                    .push(("SHELLUNE_USER_ZDOTDIR".to_owned(), user));
            }
            injection.dropped_env = &["ZDOTDIR"];
        }
        IntegratedShell::Bash => {
            let login = os == HostOs::MacOs
                || shell
                    .args()
                    .iter()
                    .any(|argument| BASH_LOGIN_ARGS.contains(&argument.as_str()));
            if login {
                injection
                    .env
                    .push(("SHELLUNE_BASH_LOGIN".to_owned(), "1".to_owned()));
            }
            injection.leading_args = vec!["--rcfile".to_owned(), path("bash/shellune.bash")];
            injection.login_flag = false;
            injection.dropped_args = BASH_LOGIN_ARGS;
        }
        IntegratedShell::Fish => {
            let file = path("fish/shellune.fish");
            injection.leading_args = vec![
                "--init-command".to_owned(),
                format!("source {}", fish_quote(&file)),
            ];
        }
        IntegratedShell::PowerShell => {
            if !powershell_args_allow_injection(shell.args()) {
                return None;
            }
            injection.trailing_args = vec![
                "-NoExit".to_owned(),
                "-EncodedCommand".to_owned(),
                powershell_encoded_command(),
            ];
        }
    }
    Some(injection)
}

/// A fish single-quoted string holding `text`.
fn fish_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for character in text.chars() {
        if matches!(character, '\\' | '\'') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('\'');
    quoted
}

/// PowerShell parameters that run something other than an interactive session, or
/// already keep one open: an entry with any of them is started as configured.
const POWERSHELL_COMMAND_PARAMETERS: &[&str] = &[
    "command",
    "file",
    "encodedcommand",
    "noexit",
    "commandwithargs",
];

/// PowerShell parameters that take a value, so the next argument is not a script
/// path.
const POWERSHELL_VALUED_PARAMETERS: &[&str] = &[
    "executionpolicy",
    "ep",
    "ex",
    "workingdirectory",
    "wd",
    "inputformat",
    "if",
    "outputformat",
    "of",
    "o",
    "windowstyle",
    "w",
    "configurationname",
    "configurationfile",
    "settingsfile",
    "psconsolefile",
    "custompipename",
    "version",
    "v",
];

/// Whether PowerShell started with `args` is an interactive session the
/// integration may be added to.
///
/// PowerShell accepts any unambiguous prefix of a parameter, so a prefix of a
/// command parameter is refused too, and so is a bare argument that is not the
/// value of a known parameter: PowerShell takes it as a command or a script.
fn powershell_args_allow_injection(args: &[String]) -> bool {
    let mut value_expected = false;
    for argument in args {
        if value_expected {
            value_expected = false;
            continue;
        }
        let Some(name) = argument
            .strip_prefix("--")
            .or_else(|| argument.strip_prefix('-'))
            .or_else(|| argument.strip_prefix('/'))
        else {
            return false;
        };
        let name = name.split(':').next().unwrap_or(name).to_ascii_lowercase();
        if name.is_empty() {
            return false;
        }
        if name == "c"
            || name == "f"
            || name == "e"
            || name == "ec"
            || name == "cwa"
            || POWERSHELL_COMMAND_PARAMETERS
                .iter()
                .any(|parameter| parameter.starts_with(&name) && name.len() >= 3)
        {
            return false;
        }
        value_expected =
            !argument.contains(':') && POWERSHELL_VALUED_PARAMETERS.contains(&name.as_str());
    }
    true
}

/// A script without its comment lines, blank lines and indentation.
///
/// The PowerShell command line and the SSH bootstrap both carry a script inline,
/// where every character counts; the scripts are written so that no line continues
/// a string across a line break, which is what makes this safe.
fn compact(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    for line in script.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// The PowerShell integration as the value of `-EncodedCommand`: the compacted
/// script in UTF-16LE, base64-encoded.
#[must_use]
pub fn powershell_encoded_command() -> String {
    let script = compact(POWERSHELL);
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The text the SSH bootstrap decodes and evaluates: the zsh or the bash hooks,
/// whichever shell runs it, then the sequence that erases `erase_rows` rows above
/// the cursor (the echo of the bootstrap line).
fn ssh_payload(erase_rows: usize) -> String {
    let mut payload = String::new();
    let _ = write!(
        payload,
        "if [ -n \"${{ZSH_VERSION-}}\" ]; then eval {}; else eval {}; fi\nprintf '\\033[%sF\\033[J' {erase_rows}\n",
        sh_quote(&compact(ZSH_HOOKS)),
        sh_quote(&compact(BASH_HOOKS)),
    );
    payload
}

/// A POSIX single-quoted string holding `text`.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn ssh_line(erase_rows: usize) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(gzip(&ssh_payload(erase_rows)));
    // `base64 -d` is GNU, busybox and current macOS; an older macOS only knows -D.
    // The choice is made by a decode of nothing, so the payload is carried once.
    format!(
        " test -n \"$BASH_VERSION$ZSH_VERSION\" && eval \"$(printf %s {encoded} | base64 -$(base64 -d </dev/null >/dev/null 2>&1 && echo d || echo D) | gzip -dc)\""
    )
}

/// `text` compressed with gzip: the echo of the typed line is what the user would
/// otherwise see scroll past, so it is kept to a few rows.
fn gzip(text: &str) -> Vec<u8> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    // Writing into a vector cannot fail.
    let _ = encoder.write_all(text.as_bytes());
    encoder.finish().unwrap_or_default()
}

/// The line typed at the first prompt of an SSH session to load the integration
/// there (ADR-2), without the Enter that sends it.
///
/// The line starts with a space, so a shell configured to ignore such lines keeps
/// it out of its history; it only does anything in bash or zsh (`test` fails
/// everywhere else); it writes no file; and once the hooks are loaded it moves the
/// cursor back over its own echo and erases it. `prompt_column` is the cursor
/// column the line is typed at and `columns` the terminal width, which together
/// decide how many rows the echo takes.
///
/// The hooks travel gzip-compressed and base64-encoded, which keeps the echo to a
/// few rows; a server without `base64` or `gzip` decodes nothing and the session
/// simply stays without the integration.
#[must_use]
pub fn ssh_bootstrap_command(prompt_column: usize, columns: usize) -> String {
    let columns = columns.max(1);
    let mut rows = 1;
    // The row count is part of the line, so the line is rebuilt until the count it
    // carries is the count it occupies. That settles after a step or two.
    for _ in 0..8 {
        let line = ssh_line(rows);
        let needed = (prompt_column + line.chars().count())
            .div_ceil(columns)
            .max(1);
        if needed == rows {
            return line;
        }
        rows = needed;
    }
    ssh_line(rows)
}
