//! The shell integration loaded into real shells (R1).
//!
//! Each shell this machine has is started the way the application starts it -
//! through `LocalSession::spawn_integrated` - with HOME (and the other places a
//! shell reads its configuration from) moved to a temporary directory holding rc
//! files of its own. Three commands are run: one that succeeds using a function the
//! rc file defined, one that fails with a known code, and a `cd`. The blocks the
//! terminal recorded, their exit codes and the reported directory are compared,
//! and the rc files are compared with what was written before the shell started.
//!
//! A shell that is not installed is reported on standard output and skipped; the
//! Windows PowerShell 5.1 case only exists on Windows.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use shellune_core::{LocalShell, ShellEnvVar};
use shellune_terminal::{
    BlockStatus, CommandBlock, GridSize, IntegratedShell, LocalSession, PtyEvent, ShellIntegration,
    TerminalCore, program_exists, ssh_bootstrap_command,
};

const WAIT: Duration = Duration::from_secs(30);

const PROMPT_START: &[u8] = b"\x1b]133;A";

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// A temporary directory removed when the test ends, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "shellune-it-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("home/work")).unwrap();
        // macOS hands out /var/folders/..., which is a link to /private/var/...;
        // the shell reports the real path.
        // On Windows canonicalize adds a \\?\ prefix, which breaks relative
        // Set-Location calls in PowerShell. Keep the drive path from temp_dir.
        #[cfg(not(windows))]
        let root = root.canonicalize().unwrap();
        Self(root)
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A shell in a PTY and the terminal reading it.
struct Rig {
    pty: LocalSession,
    core: TerminalCore,
    /// Prompt starts (OSC 133 A) seen so far.
    prompts: usize,
    transcript: Vec<u8>,
}

impl Rig {
    fn new(pty: LocalSession, grid: GridSize) -> Self {
        Self {
            pty,
            core: TerminalCore::new(grid.cols, grid.rows, 2000),
            prompts: 0,
            transcript: Vec::new(),
        }
    }

    fn pump(&mut self) {
        for event in self.pty.drain() {
            match event {
                PtyEvent::Data(bytes) => {
                    // A marker split between two reads is counted once the
                    // transcript holds all of it.
                    let before = count(&self.transcript, PROMPT_START);
                    self.transcript.extend_from_slice(&bytes);
                    self.prompts += count(&self.transcript, PROMPT_START) - before;
                    let effects = self.core.feed(&bytes);
                    if !effects.writes.is_empty() {
                        let _ = self.pty.write(&effects.writes);
                    }
                }
                PtyEvent::Exited(report) => panic!(
                    "the shell exited: {report:?}\n{}",
                    String::from_utf8_lossy(&self.transcript)
                ),
                PtyEvent::ReadFailed(reason) => panic!("the PTY failed: {reason}"),
            }
        }
    }

    fn wait(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.pump();
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; the shell wrote:\n{}\n--- screen:\n{}",
                String::from_utf8_lossy(&self.transcript),
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn screen(&self) -> String {
        self.core.snapshot().text().join("\n")
    }

    /// Types `line`, waits for its echo, then presses Enter on its own, the way a
    /// person would. PSReadLine on Unix reads cursor-position replies from the
    /// same input, and an Enter that arrives while it waits for one can be lost.
    fn type_line(&mut self, line: &str) {
        if !line.is_empty() {
            let written = self.transcript.len();
            self.pty
                .write(line.as_bytes())
                .expect("the shell accepts input");
            self.wait(&format!("the echo of `{line}`"), |rig| {
                rig.transcript.len() > written
            });
            self.settle();
        }
        self.pty.write(b"\r").expect("the shell accepts input");
    }

    /// Waits until the shell has written nothing new for a moment.
    fn settle(&mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            let seen = self.transcript.len();
            std::thread::sleep(Duration::from_millis(150));
            self.pump();
            if self.transcript.len() == seen || Instant::now() >= deadline {
                return;
            }
        }
    }

    /// The blocks that ended. The prompt being typed at is listed as a running
    /// block of its own and is left out.
    fn finished(&self) -> Vec<CommandBlock> {
        self.core
            .command_blocks()
            .into_iter()
            .filter(|block| block.status != BlockStatus::Running)
            .collect()
    }

    /// Runs one command at a fresh prompt and waits for the next prompt.
    fn run(&mut self, line: &str) {
        let prompts = self.prompts;
        let finished = self.finished().len();
        self.type_line(line);
        self.wait(&format!("the prompt after `{line}`"), |rig| {
            rig.prompts > prompts && rig.finished().len() > finished
        });
    }
}

/// The rc files of one test home, read back to prove nothing changed them.
fn snapshot(files: &[PathBuf]) -> Vec<(PathBuf, Vec<u8>)> {
    files
        .iter()
        .map(|file| (file.clone(), std::fs::read(file).unwrap()))
        .collect()
}

fn write(path: &Path, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    path.to_path_buf()
}

/// What a shell needs to be tested.
struct Case {
    label: &'static str,
    program: String,
    /// The command that succeeds by calling the function the rc file defined.
    success: &'static str,
    failure: &'static str,
    /// The failure's exit code.
    code: i32,
}

/// Writes the rc files a shell reads into `home` and returns them.
fn rc_files(shell: IntegratedShell, home: &Path) -> Vec<PathBuf> {
    match shell {
        IntegratedShell::Zsh => vec![
            write(
                &home.join(".zshenv"),
                "export SHELLUNE_TEST_ENV=from-zshenv\n",
            ),
            write(
                &home.join(".zshrc"),
                "PS1='PROMPT> '\nshellune_test_fn() { echo \"rc-function-ok-$SHELLUNE_TEST_ENV\"; }\n",
            ),
        ],
        IntegratedShell::Bash => vec![
            write(
                &home.join(".bashrc"),
                "PS1='PROMPT> '\nPROMPT_COMMAND='SHELLUNE_TEST_PC=1'\nshellune_test_fn() { echo \"rc-function-ok-$SHELLUNE_TEST_PC\"; }\n",
            ),
            write(&home.join(".bash_profile"), ". \"$HOME/.bashrc\"\n"),
        ],
        IntegratedShell::Fish => vec![write(
            &home.join(".config/fish/config.fish"),
            "function fish_prompt; echo -n 'PROMPT> '; end\nfunction shellune_test_fn; echo rc-function-ok; end\n",
        )],
        IntegratedShell::PowerShell => {
            if cfg!(windows) {
                // $PROFILE lives in the real Documents folder on Windows, which a
                // test must not write; the user's own profile is only compared.
                Vec::new()
            } else {
                vec![write(
                    &home.join(".config/powershell/Microsoft.PowerShell_profile.ps1"),
                    "function shellune_test_fn { 'rc-function-ok' }\nfunction prompt { 'PROMPT> ' }\n",
                )]
            }
        }
    }
}

fn environment(shell: IntegratedShell, home: &Path) -> Vec<ShellEnvVar> {
    let home_text = home.to_string_lossy().into_owned();
    let mut variables = vec![
        ShellEnvVar::new("HOME", home_text.clone()),
        ShellEnvVar::new("XDG_CONFIG_HOME", home.join(".config").to_string_lossy()),
        ShellEnvVar::new("BASH_SILENCE_DEPRECATION_WARNING", "1"),
    ];
    if shell == IntegratedShell::Zsh {
        // Whatever the machine's own environment says, the test's files are read.
        variables.push(ShellEnvVar::new("ZDOTDIR", home_text));
    }
    variables
}

fn check(case: &Case) {
    if !program_exists(&case.program) {
        println!(
            "skipped {}: `{}` is not installed on this machine",
            case.label, case.program
        );
        return;
    }
    let kind = IntegratedShell::from_program(&case.program).unwrap();
    let scratch = Scratch::new(case.label);
    let home = scratch.home();
    let rc = rc_files(kind, &home);
    let rc_before = snapshot(&rc);
    let windows_profile = windows_profile_snapshot(kind);

    let integration = ShellIntegration::prepare(&scratch.0.join("data"));
    assert_eq!(integration.install_error(), None);
    let shell = LocalShell::new(case.label, case.program.clone())
        .with_cwd(Some(home.clone()))
        .with_env(environment(kind, &home));
    let grid = GridSize::new(120, 40);
    let pty = LocalSession::spawn_integrated(&shell, grid, None, Some(&integration))
        .expect("the shell starts");
    assert_eq!(pty.integrated_shell(), Some(kind));
    let mut rig = Rig::new(pty, grid);
    rig.wait("the first prompt", |rig| rig.prompts > 0);

    rig.run(case.success);
    rig.run(case.failure);
    rig.run("cd work");

    let blocks: Vec<CommandBlock> = rig.finished();
    let summary: Vec<(String, BlockStatus)> = blocks
        .iter()
        .map(|block| (block.command.clone(), block.status))
        .collect();
    assert_eq!(
        summary,
        vec![
            (case.success.to_owned(), BlockStatus::Exited(0)),
            (case.failure.to_owned(), BlockStatus::Exited(case.code)),
            ("cd work".to_owned(), BlockStatus::Exited(0)),
        ],
        "{}: the transcript was\n{}",
        case.label,
        String::from_utf8_lossy(&rig.transcript)
    );
    assert!(
        blocks[0].output.contains("rc-function-ok"),
        "{}: the rc file's definitions are in effect: {:?}",
        case.label,
        blocks[0].output
    );
    // Windows TEMP can use an 8.3 alias. Both PowerShell editions report the
    // expanded directory name, so resolve the expected path for comparison.
    let home_text = normalize(&home.canonicalize().unwrap().to_string_lossy());
    assert_eq!(
        blocks[0].cwd.as_deref().map(normalize),
        Some(home_text.clone()),
        "{}",
        case.label
    );
    assert_eq!(
        rig.core.directory().map(normalize),
        Some(format!("{home_text}/work")),
        "{}: the directory follows the cd",
        case.label
    );
    rig.pty.close();

    assert_eq!(
        snapshot(&rc),
        rc_before,
        "{}: the rc files are untouched",
        case.label
    );
    assert_eq!(
        windows_profile_snapshot(kind),
        windows_profile,
        "{}: $PROFILE is untouched",
        case.label
    );
    for file in &rc {
        let parent = file.parent().unwrap();
        let names: Vec<String> = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("shellune"))
            .collect();
        assert!(
            names.is_empty(),
            "{}: nothing of ours was put next to the user's files: {names:?}",
            case.label
        );
    }
}

/// A Windows drive path the way the blocks report it, compared case-insensitively.
fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) {
        path.strip_prefix("//?/")
            .unwrap_or(&path)
            .trim_start_matches('/')
            .to_ascii_lowercase()
    } else {
        path
    }
}

/// The user's own PowerShell profiles on Windows, which the test only reads.
fn windows_profile_snapshot(kind: IntegratedShell) -> Vec<(PathBuf, Vec<u8>)> {
    if !cfg!(windows) || kind != IntegratedShell::PowerShell {
        return Vec::new();
    }
    let Some(profile) = std::env::var_os("USERPROFILE") else {
        return Vec::new();
    };
    let documents = PathBuf::from(profile).join("Documents");
    [
        "PowerShell/Microsoft.PowerShell_profile.ps1",
        "WindowsPowerShell/Microsoft.PowerShell_profile.ps1",
    ]
    .iter()
    .map(|name| documents.join(name))
    .filter(|path| path.exists())
    .map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    })
    .collect()
}

fn unix_failure() -> &'static str {
    "sh -c 'exit 3'"
}

#[test]
fn zsh_records_blocks_through_the_injected_integration() {
    check(&Case {
        label: "zsh",
        program: "zsh".to_owned(),
        success: "shellune_test_fn",
        failure: unix_failure(),
        code: 3,
    });
}

#[test]
fn bash_records_blocks_through_the_injected_integration() {
    if cfg!(windows) {
        println!("skipped bash: a Windows bash.exe is Git Bash or WSL, which are not integrated");
        return;
    }
    check(&Case {
        label: "bash",
        program: "bash".to_owned(),
        success: "shellune_test_fn",
        failure: unix_failure(),
        code: 3,
    });
}

#[test]
fn fish_records_blocks_through_the_injected_integration() {
    check(&Case {
        label: "fish",
        program: "fish".to_owned(),
        success: "shellune_test_fn",
        failure: unix_failure(),
        code: 3,
    });
}

#[test]
fn pwsh_records_blocks_through_the_injected_integration() {
    check(&Case {
        label: "pwsh",
        program: "pwsh".to_owned(),
        success: if cfg!(windows) {
            "Write-Output rc-function-ok"
        } else {
            "shellune_test_fn"
        },
        failure: if cfg!(windows) {
            "cmd /c exit 3"
        } else {
            unix_failure()
        },
        code: 3,
    });
}

#[test]
fn windows_powershell_records_blocks_through_the_injected_integration() {
    if !cfg!(windows) {
        println!("skipped powershell.exe: Windows PowerShell 5.1 only exists on Windows");
        return;
    }
    check(&Case {
        label: "powershell",
        program: "powershell.exe".to_owned(),
        success: "Write-Output rc-function-ok",
        failure: "cmd /c exit 3",
        code: 3,
    });
}

/// The SSH bootstrap typed into a shell that was started without the integration
/// loads the same hooks and erases its own echo (ADR-2).
fn check_bootstrap(label: &'static str, program: &str) {
    if cfg!(windows) || !program_exists(program) {
        println!("skipped the {label} bootstrap: `{program}` is not available here");
        return;
    }
    let kind = IntegratedShell::from_program(program).unwrap();
    let scratch = Scratch::new(label);
    let home = scratch.home();
    let rc = rc_files(kind, &home);
    let rc_before = snapshot(&rc);
    let shell = LocalShell::new(label, program)
        .with_cwd(Some(home.clone()))
        .with_env(environment(kind, &home));
    let grid = GridSize::new(100, 40);
    let pty = LocalSession::spawn(&shell, grid, None).expect("the shell starts");
    assert_eq!(pty.integrated_shell(), None);
    let mut rig = Rig::new(pty, grid);
    rig.wait("the plain prompt", |rig| rig.screen().contains("PROMPT>"));
    // Let the shell finish drawing before the cursor column is read.
    std::thread::sleep(Duration::from_millis(200));
    rig.pump();
    let column = rig.core.visible_cursor().map_or(0, |cursor| cursor.column);
    let line = ssh_bootstrap_command(column, grid.cols);
    rig.type_line(&line);
    rig.wait("the integrated prompt", |rig| rig.prompts > 0);
    rig.wait("the echo to be erased", |rig| {
        !rig.screen().contains("base64")
    });

    rig.run("shellune_test_fn");
    rig.run(unix_failure());
    rig.run("cd work");
    let summary: Vec<(String, BlockStatus)> = rig
        .finished()
        .iter()
        .map(|block| (block.command.clone(), block.status))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("shellune_test_fn".to_owned(), BlockStatus::Exited(0)),
            (unix_failure().to_owned(), BlockStatus::Exited(3)),
            ("cd work".to_owned(), BlockStatus::Exited(0)),
        ],
        "{label}: the transcript was\n{}",
        String::from_utf8_lossy(&rig.transcript)
    );
    assert!(
        !rig.screen().contains("base64"),
        "{label}: the bootstrap line stays erased:\n{}",
        rig.screen()
    );
    assert_eq!(
        rig.core.directory(),
        Some(format!("{}/work", home.to_string_lossy()).as_str())
    );
    rig.pty.close();
    assert_eq!(snapshot(&rc), rc_before);
    let leftovers: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("shellune"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "{label}: no file was written: {leftovers:?}"
    );
}

/// bash with a DEBUG trap of the user's own, set the way bash-preexec and similar
/// tools set one on bash 3.2: the integration chains it instead of losing to it,
/// leaves `$_` as the user's command sees it, and records a line that is only a
/// subshell, which the DEBUG trap never sees. Run with the local injection and,
/// when `bootstrap` is set, through the SSH bootstrap line.
fn check_bash_edge_cases(label: &'static str, bootstrap: bool, user_trap: bool) {
    if cfg!(windows) || !program_exists("bash") {
        println!("skipped {label}: bash is not available here");
        return;
    }
    let scratch = Scratch::new(label);
    let home = scratch.home();
    let bashrc = if user_trap {
        // Like bash-preexec, the trap passes `$_` on so that it survives.
        "PS1='PROMPT> '\nSHELLUNE_TEST_TRAPS=0\nshellune_test_trap() { SHELLUNE_TEST_TRAPS=$((SHELLUNE_TEST_TRAPS+1)); }\ntrap 'shellune_test_trap \"$_\"' DEBUG\n"
    } else {
        "PS1='PROMPT> '\n"
    };
    let rc = vec![
        write(&home.join(".bashrc"), bashrc),
        write(&home.join(".bash_profile"), ". \"$HOME/.bashrc\"\n"),
    ];
    let rc_before = snapshot(&rc);
    let integration = ShellIntegration::prepare(&scratch.0.join("data"));
    let shell = LocalShell::new(label, "bash")
        .with_cwd(Some(home.clone()))
        .with_env(environment(IntegratedShell::Bash, &home));
    let grid = GridSize::new(100, 40);
    let mut rig = if bootstrap {
        let pty = LocalSession::spawn(&shell, grid, None).expect("the shell starts");
        let mut rig = Rig::new(pty, grid);
        rig.wait("the plain prompt", |rig| rig.screen().contains("PROMPT>"));
        std::thread::sleep(Duration::from_millis(200));
        rig.pump();
        let column = rig.core.visible_cursor().map_or(0, |cursor| cursor.column);
        rig.type_line(&ssh_bootstrap_command(column, grid.cols));
        rig
    } else {
        let pty = LocalSession::spawn_integrated(&shell, grid, None, Some(&integration))
            .expect("the shell starts");
        assert_eq!(pty.integrated_shell(), Some(IntegratedShell::Bash));
        Rig::new(pty, grid)
    };
    rig.wait("the first integrated prompt", |rig| rig.prompts > 0);

    rig.run("mkdir -p dd && cd $_ && pwd");
    rig.run("(exit 3)");
    rig.run("echo traps-$SHELLUNE_TEST_TRAPS");
    let blocks = rig.finished();
    let summary: Vec<(String, BlockStatus)> = blocks
        .iter()
        .map(|block| (block.command.clone(), block.status))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "mkdir -p dd && cd $_ && pwd".to_owned(),
                BlockStatus::Exited(0)
            ),
            ("(exit 3)".to_owned(), BlockStatus::Exited(3)),
            (
                "echo traps-$SHELLUNE_TEST_TRAPS".to_owned(),
                BlockStatus::Exited(0)
            ),
        ],
        "{label}: the transcript was\n{}",
        String::from_utf8_lossy(&rig.transcript)
    );
    assert_eq!(
        rig.core.directory(),
        Some(format!("{}/dd", home.to_string_lossy()).as_str()),
        "{label}: `cd $_` went where the user meant"
    );
    if user_trap {
        let traps = blocks[2].output.trim();
        assert!(
            traps.starts_with("traps-") && traps != "traps-0",
            "{label}: the user's own DEBUG trap still runs: {traps:?}"
        );
    }
    rig.pty.close();
    assert_eq!(snapshot(&rc), rc_before);
}

#[test]
fn bash_keeps_dollar_underscore_and_records_a_bare_subshell() {
    check_bash_edge_cases("bash-edge", false, false);
}

#[test]
fn bash_chains_a_debug_trap_the_users_rc_file_set() {
    check_bash_edge_cases("bash-edge-trap", false, true);
}

#[test]
fn the_bash_bootstrap_keeps_dollar_underscore_subshells_and_the_users_debug_trap() {
    check_bash_edge_cases("bash-edge-bootstrap", true, true);
}

#[test]
fn the_ssh_bootstrap_integrates_a_running_bash() {
    check_bootstrap("bash-bootstrap", "bash");
}

#[test]
fn the_ssh_bootstrap_integrates_a_running_zsh() {
    check_bootstrap("zsh-bootstrap", "zsh");
}

/// The OSC 133 A/B/C/D and 633 E markers in a transcript, in order.
fn markers(transcript: &[u8]) -> String {
    transcript
        .windows(7)
        .filter_map(|window| match (&window[..6], window[6]) {
            (b"\x1b]133;", letter @ (b'A' | b'B' | b'C' | b'D')) => Some(letter as char),
            (b"\x1b]633;", b'E') => Some('E'),
            _ => None,
        })
        .collect()
}

/// A hook in the style of bash-preexec (which atuin, starship and others use on
/// bash 3.2): at the first prompt it puts an entry in front of PROMPT_COMMAND and
/// one after everything else, including Shellune's entries, and installs a DEBUG
/// trap of its own that passes `$_` on. Like bash-preexec, its first entry keeps
/// the command's exit status for the entries after it.
const PREEXEC_LIKE_RC: &str = r#"PS1='PROMPT> '
T_RUNS=0
T_MODE=
t_preexec() { if [ -n "$T_MODE" ]; then T_MODE=; T_RUNS=$((T_RUNS+1)); fi; }
t_precmd() { local s=$?; T_MODE=; return $s; }
t_interactive_mode() { T_MODE=1; }
t_install() {
  PROMPT_COMMAND="t_precmd \"\$_\"
${PROMPT_COMMAND//t_install/}
t_interactive_mode"
  trap 't_preexec "$_"' DEBUG
}
PROMPT_COMMAND=t_install
"#;

/// bash whose PROMPT_COMMAND gets entries after Shellune's, or whose DEBUG trap
/// reaches into functions (`set -T`): every command still gets its command line
/// and a C after the prompt's B, never one from a PROMPT_COMMAND entry.
fn check_bash_prompt_hooks(label: &'static str, bashrc: &str, bootstrap: bool) {
    if cfg!(windows) || !program_exists("bash") {
        println!("skipped {label}: bash is not available here");
        return;
    }
    let scratch = Scratch::new(label);
    let home = scratch.home();
    let rc = vec![
        write(&home.join(".bashrc"), bashrc),
        write(&home.join(".bash_profile"), ". \"$HOME/.bashrc\"\n"),
    ];
    let rc_before = snapshot(&rc);
    let integration = ShellIntegration::prepare(&scratch.0.join("data"));
    let shell = LocalShell::new(label, "bash")
        .with_cwd(Some(home.clone()))
        .with_env(environment(IntegratedShell::Bash, &home));
    let grid = GridSize::new(100, 40);
    let mut rig = if bootstrap {
        let pty = LocalSession::spawn(&shell, grid, None).expect("the shell starts");
        let mut rig = Rig::new(pty, grid);
        rig.wait("the plain prompt", |rig| rig.screen().contains("PROMPT>"));
        std::thread::sleep(Duration::from_millis(200));
        rig.pump();
        let column = rig.core.visible_cursor().map_or(0, |cursor| cursor.column);
        rig.type_line(&ssh_bootstrap_command(column, grid.cols));
        rig
    } else {
        let pty = LocalSession::spawn_integrated(&shell, grid, None, Some(&integration))
            .expect("the shell starts");
        Rig::new(pty, grid)
    };
    rig.wait("the first integrated prompt", |rig| rig.prompts > 0);

    let commands = [
        "echo one",
        "(exit 4)",
        "mkdir -p dd && cd $_ && pwd",
        "false",
        "echo runs-$T_RUNS",
    ];
    for (index, command) in commands.iter().enumerate() {
        if index == 3 {
            // Enter on an empty line runs nothing but PROMPT_COMMAND.
            let prompts = rig.prompts;
            rig.type_line("");
            rig.wait("the prompt after an empty line", |rig| {
                rig.prompts > prompts
            });
        }
        rig.run(command);
    }
    let blocks = rig.finished();
    let summary: Vec<(String, BlockStatus)> = blocks
        .iter()
        .map(|block| (block.command.clone(), block.status))
        .collect();
    let transcript = String::from_utf8_lossy(&rig.transcript).into_owned();
    assert_eq!(
        summary,
        vec![
            ("echo one".to_owned(), BlockStatus::Exited(0)),
            ("(exit 4)".to_owned(), BlockStatus::Exited(4)),
            (
                "mkdir -p dd && cd $_ && pwd".to_owned(),
                BlockStatus::Exited(0)
            ),
            ("false".to_owned(), BlockStatus::Exited(1)),
            ("echo runs-$T_RUNS".to_owned(), BlockStatus::Exited(0)),
        ],
        "{label}: the transcript was\n{transcript}"
    );
    // Every command: the prompt, its input, the command line, its output, its end.
    // The empty line only shows a new prompt.
    let seen = markers(&rig.transcript);
    assert_eq!(
        seen.get(seen.find('A').unwrap_or(0)..),
        Some("ABECDABECDABECDABABECDABECDAB"),
        "{label}: the transcript was\n{transcript}"
    );
    assert_eq!(
        rig.core.directory(),
        Some(format!("{}/dd", home.to_string_lossy()).as_str()),
        "{label}: `cd $_` went where the user meant"
    );
    rig.pty.close();
    assert_eq!(snapshot(&rc), rc_before);
}

#[test]
fn bash_records_every_command_with_a_preexec_style_hook_after_its_own() {
    check_bash_prompt_hooks("bash-preexec", PREEXEC_LIKE_RC, false);
}

#[test]
fn the_bash_bootstrap_records_every_command_with_a_preexec_style_hook() {
    check_bash_prompt_hooks("bash-preexec-bootstrap", PREEXEC_LIKE_RC, true);
}

#[test]
fn bash_records_every_command_with_functrace_on() {
    check_bash_prompt_hooks(
        "bash-functrace",
        "PS1='PROMPT> '\nT_RUNS=x\nset -T\n",
        false,
    );
}
