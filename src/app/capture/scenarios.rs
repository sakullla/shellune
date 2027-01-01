//! The capture scenarios: what the tool can photograph, and how each one is built.
//!
//! A scenario is one state of the real [`ShelluneView`]: a page, a terminal, a tool
//! open over a page. Nothing here is a copy of the interface. Each scenario says
//!
//! * where the shell starts ([`Scenario::start`]), with the destination the shot is
//!   about already selected;
//! * what data it needs on disk before the view exists ([`Scenario::prepare`], written
//!   into the run's own temporary root);
//! * what state it puts the view in afterwards ([`Scenario::install`]);
//! * what "arrived" means ([`Scenario::ready`]), read from the same model the render
//!   reads.
//!
//! The evidence boundary is part of the scenario, not of the report text: a shot of a
//! terminal fed with bytes proves layout, colour and text rendering, and proves nothing
//! about a live shell. Later tasks (the merged header, the host list, the batch panel)
//! add their own entries here rather than editing a shot list.
//!
//! No scenario dials a host, starts a shell, opens a PTY or runs a command: sessions are
//! display-only, and every secret store is in memory (R1, R2).

mod more;

use std::path::Path;

use gpui::{App, Context, Window};

use shellune_core::{
    AiProtocol, AiProviderBook, HostConfig, LocalShell, NoteBook, NoteScope, SessionFailure,
    SessionId, SessionState, SnippetBook, SplitAxis, TerminalMode,
};
use shellune_storage::{
    AiHistoryBook, AiHistoryMessage, AiHistoryStore, AiMessageRole, AiProviderStore, HostEdit,
    HostStore, KeymapEntry, KeymapPreferences, NoteStore, Preferences, PreferencesStore,
    SnippetStore,
};
use shellune_terminal::SelectionType;

use crate::app::ShelluneView;
use crate::app::copy::Locale;
use crate::app::desktop::scripted::{ScriptedLink, solid};
use crate::app::desktop::{DriveProblem, LinkError, LinkEvent, LinkFailure, LinkState, Notice};
use crate::app::files::FileSource;
use crate::app::hosts::{ConnectionChoice, ConnectionFormField};
use crate::app::keymap::Problem;
use crate::app::nav::{Destination, Platform};
use crate::app::remote::{MethodChoice, RemoteFailure, RemoteStatus};
use crate::app::serial::PortScan;
use crate::app::terminal::PaneState;
use crate::app::theme::{self, Motion, Zoom};
use crate::app::view::settings::Item;
use crate::app::workspace::{AttentionKind, SectionState, Workspace};

/// Where the tab menu scenario right-clicks: on the first terminal tab.
const TAB_MENU_AT: (f32, f32) = (140.0, 40.0);

/// Where the host menu scenario right-clicks: on the first saved host's row.
const HOST_MENU_AT: (f32, f32) = (560.0, 330.0);

/// Where the file menu scenario right-clicks: on the server file's row.
const FILES_MENU_AT: (f32, f32) = (900.0, 330.0);

/// What kind of surface a scenario shows, so the gallery can group them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// The hosts home in one of its states.
    Home,
    /// A terminal with a session around it.
    Terminal,
    /// A remote desktop session: an RDP or VNC surface in its tab.
    Desktop,
    /// The settings page.
    Settings,
    /// A tool or palette open over a page.
    Overlay,
    /// The window's start, before its first page (R7).
    Startup,
    /// The component catalogue: every shared component in every state (ADR-2).
    Design,
}

impl Category {
    /// Stable identifier written to the manifest.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Terminal => "terminal",
            Self::Desktop => "desktop",
            Self::Settings => "settings",
            Self::Overlay => "overlay",
            Self::Startup => "startup",
            Self::Design => "design",
        }
    }
}

/// One shot of a scenario: a palette, a window size, a density preset, a text size and a language.
#[derive(Clone, Copy, Debug)]
pub struct Variant {
    /// Palette to draw in. Never [`theme::ThemeChoice::System`]: a shot must not depend
    /// on the machine it runs on.
    pub theme: theme::ThemeChoice,
    /// Logical client width in pixels.
    pub width: f32,
    /// Logical client height in pixels.
    pub height: f32,
    /// Interface density preset (`Auto` adapts to viewport size).
    pub density: theme::UiDensity,
    /// Text size the shot is drawn at.
    pub zoom: Zoom,
    /// Language of the strings the shot renders.
    pub locale: Locale,
}

impl Variant {
    /// The dark defaults every scenario is shot in.
    pub const fn dark() -> Self {
        Self {
            theme: theme::ThemeChoice::Dark,
            width: crate::app::DEFAULT_WINDOW_SIZE.0,
            height: crate::app::DEFAULT_WINDOW_SIZE.1,
            density: theme::UiDensity::Auto,
            zoom: Zoom::Regular,
            locale: Locale::English,
        }
    }

    /// The same shot in the light palette.
    pub const fn light() -> Self {
        Self {
            theme: theme::ThemeChoice::Light,
            ..Self::dark()
        }
    }

    /// `dark` or `light`, as the manifest and the file name spell it.
    #[must_use]
    pub fn theme_name(self) -> &'static str {
        match self.theme {
            theme::ThemeChoice::Dark => "dark",
            theme::ThemeChoice::Light => "light",
            theme::ThemeChoice::System => "system",
        }
    }

    /// `en` or `zh`, as the manifest spells it.
    #[must_use]
    pub fn language_name(self) -> &'static str {
        match self.locale {
            Locale::English => "en",
            Locale::Chinese => "zh",
        }
    }

    /// Interface density identifier (`auto`, `compact`, `regular`, `comfortable`).
    #[must_use]
    pub fn density_name(self) -> &'static str {
        self.density.id()
    }

    /// Text size in percent, as the manifest and the file name spell it.
    #[must_use]
    pub fn zoom_percent(self) -> u32 {
        (self.zoom.factor() * 100.0).round() as u32
    }

    /// Base file name of the PNG: scenario, size, theme, and the modifiers only
    /// when they are not the default.
    #[must_use]
    pub fn file_stem(self, scenario: &str) -> String {
        let mut stem = format!(
            "{scenario}-{}x{}-{}",
            self.width as u32,
            self.height as u32,
            self.theme_name()
        );
        if self.density != theme::UiDensity::Auto {
            stem.push_str(&format!("-d{}", self.density_name()));
        }
        if self.zoom != Zoom::Regular {
            stem.push_str(&format!("-z{}", self.zoom_percent()));
        }
        if self.locale != Locale::English {
            stem.push('-');
            stem.push_str(self.language_name());
        }
        stem
    }
}

/// One state the tool can capture.
#[derive(Clone, Copy)]
pub struct Scenario {
    /// Stable identifier, also the pattern `--only` matches and the file name prefix.
    pub id: &'static str,
    /// What the shot shows, for a person reading the gallery.
    pub title: &'static str,
    /// Which kind of surface it is.
    pub category: Category,
    /// What data the shot was built from, said in one line.
    pub fixture: &'static str,
    /// What this shot cannot prove.
    pub evidence: &'static str,
    /// Where the shell starts: the destination the shot is about, already selected.
    pub start: fn() -> Workspace,
    /// Data written into the run's temporary root before the view exists.
    pub prepare: fn(&Path) -> Result<(), String>,
    /// State the view is put into after it exists.
    pub install:
        fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>) -> Result<(), String>,
    /// Whether the shot has arrived, read from the model the render reads.
    pub ready: fn(&ShelluneView, &App) -> Result<(), String>,
}

impl Scenario {
    /// The three pages included when no scenario is requested.
    pub fn preview(&self) -> bool {
        matches!(self.id, "home-hosts" | "terminal-local" | "desktop-rdp")
    }

    /// Choose a desktop layout for each fixture. Explicit CLI dimensions take precedence.
    pub fn variant(&self, mut variant: Variant) -> Variant {
        if let Some(size) = more::sized(self.id, &mut variant) {
            (variant.width, variant.height) = size;
            return variant;
        }
        (variant.width, variant.height) = match self.id {
            id if id.starts_with("ai-diagnostics") => (1120.0, 734.0),
            "terminal-overlay-busy-compact" => {
                variant.zoom = Zoom::Compact;
                crate::app::DEFAULT_WINDOW_SIZE
            }
            "files-split" => (1680.0, 940.0),
            "monitor-fullscreen-1080p" => (1920.0, 1080.0),
            // Every component of the catalogue in one shot.
            "design-catalog" => (1440.0, 1500.0),
            // Multi-density IDE workbench verification matrix (R1-R10):
            // 1920x1080@100%; the 1536 and 2560 shots are sized by the end of their id.
            "workbench-home-1080p" | "workbench-terminal-1080p" => (1920.0, 1080.0),
            "workbench-home-compact-1080p" => {
                variant.density = theme::UiDensity::Compact;
                (1920.0, 1080.0)
            }
            _ => crate::app::DEFAULT_WINDOW_SIZE,
        };
        variant
    }
}

/// The dark and light default for a workspace that starts on `destination`.
fn page(destination: Destination) -> Workspace {
    let mut workspace = Workspace::new();
    workspace.select(destination);
    workspace
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// The shell a terminal shot is titled after. Nothing is started from this name: the
/// pane it appears on has no process.
const SHOT_SHELL: &str = "pwsh";

/// What a serial device would have sent, for the shot where the port is open.
///
/// The bytes are a boot banner of the kind a console cable shows. They were fed to a
/// display-only pane: no device sent them, and the shot does not claim one did.
const SERIAL_TRANSCRIPT: &str = "\x1b[1mU-Boot 2024.01 (Jan 12 2026 - 09:14:02)\x1b[0m\r\n\
                                DRAM:  512 MiB\r\n\
                                Loading environment from SPI Flash... OK\r\n\
                                In:    serial\r\n\
                                Out:   serial\r\n\
                                Err:   serial\r\n\
                                Net:   eth0: ethernet@1c30000\r\n\
                                Hit any key to stop autoboot:  0\r\n\
                                => ";

/// The identifiers of the fixture hosts.
///
/// A saved host is identified by a random UUID, and the list tints a row from that
/// identifier. Seeding fresh identifiers would make the same scenario differ from one run
/// to the next, which is exactly what a baseline must not do, so the fixture writes the
/// identifiers a previous run would have left.
const HOST_IDS: [&str; 6] = [
    "00000000-0000-4000-8000-0000000000b1",
    "00000000-0000-4000-8000-0000000000b2",
    "00000000-0000-4000-8000-0000000000b3",
    "00000000-0000-4000-8000-0000000000b4",
    "00000000-0000-4000-8000-0000000000b5",
    "00000000-0000-4000-8000-0000000000b6",
];

/// The hosts themselves: name, address, user, and the group the list shows them under.
///
/// Addresses are from the documentation ranges (RFC 5737), so a capture never points at a
/// machine that could answer.
const HOST_ROWS: [(&str, &str, &str, Option<&str>); 6] = [
    ("build-01", "192.0.2.11", "deploy", Some("Prod")),
    ("api-02", "192.0.2.24", "deploy", Some("Prod")),
    ("edge-03", "198.51.100.7", "ops", Some("Prod")),
    ("stage-01", "198.51.100.31", "deploy", Some("Staging")),
    ("stage-02", "198.51.100.32", "deploy", Some("Staging")),
    ("lab-07", "203.0.113.19", "lab", None),
];

/// Builds the fixture hosts as records, with the identifiers above.
fn saved_hosts() -> Result<Vec<HostConfig>, String> {
    let mut hosts = Vec::new();
    for (id, (name, address, user, group)) in HOST_IDS.iter().zip(HOST_ROWS) {
        let (notes, color) = match name {
            "build-01" => (Some("主构建机\n发布前先跑完整测试"), Some("iris")),
            "api-02" => (None, Some("teal")),
            "edge-03" => (Some("边缘入口\n维护窗口：周日 02:00-04:00"), Some("clay")),
            "lab-07" => (None, Some("orchid")),
            _ => (None, None),
        };
        let record = serde_json::json!({
            "id": id,
            "name": name,
            "address": address,
            "port": 22,
            "user": user,
            "group": group,
            "notes": notes,
            "color": color,
        });
        let host: HostConfig = serde_json::from_value(record)
            .map_err(|error| format!("the host fixture {name} is not a valid record: {error}"))?;
        hosts.push(host);
    }
    Ok(hosts)
}

/// The eighteen more hosts the home page's shots list beside the six above: 24 in all,
/// in nested groups and without one, so the list is longer than a window and the sidebar
/// has a tree to show (ADR-3).
const HOME_ROWS: [(&str, &str, &str, Option<&str>); 18] = [
    ("web-01", "192.0.2.41", "deploy", Some("Prod/Web")),
    ("web-02", "192.0.2.42", "deploy", Some("Prod/Web")),
    ("web-03", "192.0.2.43", "deploy", Some("Prod/Web")),
    ("db-primary", "192.0.2.51", "postgres", Some("Prod/DB")),
    ("db-replica", "192.0.2.52", "postgres", Some("Prod/DB")),
    ("cache-01", "192.0.2.61", "ops", Some("Prod")),
    ("queue-01", "192.0.2.62", "ops", Some("Prod")),
    ("stage-db", "198.51.100.41", "postgres", Some("Staging")),
    ("stage-web", "198.51.100.42", "deploy", Some("Staging")),
    ("ci-runner-01", "198.51.100.61", "ci", Some("CI")),
    ("ci-runner-02", "198.51.100.62", "ci", Some("CI")),
    ("ci-cache", "198.51.100.63", "ci", Some("CI")),
    ("bastion", "203.0.113.5", "jump", None),
    ("monitoring", "203.0.113.21", "ops", None),
    ("backup-nas", "203.0.113.30", "backup", None),
    ("lab-08", "203.0.113.20", "lab", None),
    ("printer-gw", "203.0.113.40", "admin", None),
    ("design-ws", "203.0.113.50", "design", None),
];

/// How many hosts the home page's shots hold.
const HOME_HOSTS: usize = 24;

/// Builds the 24 hosts of the home page's shots: the six above, then [`HOME_ROWS`].
fn home_hosts() -> Result<Vec<HostConfig>, String> {
    let mut hosts = saved_hosts()?;
    for (number, (name, address, user, group)) in HOME_ROWS.iter().enumerate() {
        let record = serde_json::json!({
            "id": format!("00000000-0000-4000-8000-000000000c{number:02}"),
            "name": name,
            "address": address,
            "port": if number % 5 == 3 { 2222 } else { 22 },
            "user": user,
            // A path, not a label: `group` would read "Prod/Web" as one segment and
            // the sidebar would show it beside Prod instead of inside it.
            "group_path": group,
        });
        let host: HostConfig = serde_json::from_value(record)
            .map_err(|error| format!("the host fixture {name} is not a valid record: {error}"))?;
        hosts.push(host);
    }
    Ok(hosts)
}

/// Writes the 24 hosts with five of them reached before, stamped relative to the moment
/// the fixture is written, and three of them marked as favourites (ADR-3). Nothing was
/// dialled: the stamps are written, not earned.
fn seed_home(root: &Path) -> Result<(), String> {
    let mut book = shellune_storage::HostBook::new();
    let hosts = home_hosts()?;
    for host in &hosts {
        book.apply(&HostEdit::create(host.clone()))
            .map_err(|error| format!("the host fixture could not be built: {error}"))?;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("the clock is before 1970: {error}"))?
        .as_secs();
    // api-02 two hours ago, build-01 yesterday, stage-01 five days ago, web-01 ten
    // minutes ago and bastion three weeks ago.
    for (index, age) in [
        (1usize, 2 * 3_600u64),
        (0, 30 * 3_600),
        (3, 5 * 86_400),
        (6, 600),
        (18, 21 * 86_400),
    ] {
        book.record_connection(hosts[index].id(), now.saturating_sub(age))
            .map_err(|error| format!("the history fixture could not be built: {error}"))?;
    }
    // edge-03, web-01 and lab-07 are the favourites, in that order.
    for index in [2usize, 6, 5] {
        book.set_favorite(hosts[index].id(), true)
            .map_err(|error| format!("the favourite fixture could not be built: {error}"))?;
    }
    HostStore::at(root)
        .save(&book)
        .map_err(|error| format!("the host fixture could not be written: {error}"))?;
    Ok(())
}

/// Writes the saved hosts as a previous run would have left them.
fn seed_hosts(root: &Path) -> Result<(), String> {
    let mut book = shellune_storage::HostBook::new();
    for host in saved_hosts()? {
        book.apply(&HostEdit::create(host))
            .map_err(|error| format!("the host fixture could not be built: {error}"))?;
    }
    HostStore::at(root)
        .save(&book)
        .map_err(|error| format!("the host fixture could not be written: {error}"))?;
    Ok(())
}

/// Writes three saved commands, so the manager has rows to show: two one-liners and one
/// block, whose line count the row has to say out loud (R17).
fn seed_snippets(root: &Path) -> Result<(), String> {
    let mut book = SnippetBook::new();
    for (name, body) in [
        ("release", "cargo test --workspace --all-features"),
        ("logs", "journalctl -u shellune -n 200 --no-pager"),
        (
            "checks",
            "cargo fmt --all -- --check\ncargo clippy --workspace --all-targets\ncargo test --workspace",
        ),
    ] {
        book.create(name, body)
            .map_err(|error| format!("the command fixture could not be built: {error}"))?;
    }
    SnippetStore::at(root)
        .save(&book)
        .map_err(|error| format!("the command fixture could not be written: {error}"))?;
    Ok(())
}

/// Writes a saved key map in which two actions answer the same combination, the way a
/// hand-edited preferences file does: the shot shows what the page says about it, and the
/// defaults that are in force instead.
fn seed_command_library(root: &Path) -> Result<(), String> {
    use shellune_core::{GroupPath, SnippetSendMode};
    let mut book = SnippetBook::new();
    let checks = book.create(
        "Service health check",
        "systemctl status {{service}} --no-pager\njournalctl -u {{service}} -n {{lines:50}} --since '{{since:1 hour ago}}'\ncurl -I {{endpoint}}",
    ).map_err(|e| e.to_string())?;
    book.set_labels(
        checks,
        ["linux", "services", "health"],
        Some(GroupPath::parse("Operations/Health").map_err(|e| e.to_string())?),
    )
    .map_err(|e| e.to_string())?;
    book.set_send_options(checks, SnippetSendMode::LineByLine, Some(300))
        .map_err(|e| e.to_string())?;
    for (name, body, tag, folder) in [
        (
            "Inspect network listeners",
            "ss -tulpn",
            "network",
            "Operations",
        ),
        ("Build & test", PASTE_BLOCK, "release", "Development/Rust"),
        (
            "Find active containers",
            "docker ps --format '{{.Names}} {{.Status}}'",
            "docker",
            "Operations/Containers",
        ),
        (
            "Show branch summary",
            "git status --short --branch",
            "git",
            "Development",
        ),
        (
            "Check disk usage",
            "df -h\ndu -sh .",
            "linux",
            "Operations/Health",
        ),
        (
            "Follow app logs",
            "journalctl -f -u {{service}}",
            "logs",
            "Operations/Logs",
        ),
        (
            "Review software versions",
            "cargo --version\nrustc --version\nrustup show",
            "rust",
            "Development/Rust",
        ),
        (
            "List environment files",
            "ls -lah .env*",
            "files",
            "Development",
        ),
        (
            "Inspect a service across multiple environments",
            "printf '%s\\n' '{{team}}' '{{service}}' '{{cluster}}' '{{region}}' '{{env:staging}}' '{{namespace}}' '{{replica}}' '{{port:8000}}' '{{version}}' '{{owner}}' '{{zone}}' '{{component}}'",
            "services",
            "Operations/Health",
        ),
    ] {
        let id = book.create(name, body).map_err(|e| e.to_string())?;
        book.set_labels(
            id,
            [tag],
            Some(GroupPath::parse(folder).map_err(|e| e.to_string())?),
        )
        .map_err(|e| e.to_string())?;
    }
    let store = SnippetStore::at(root);
    store.save(&book).map_err(|e| e.to_string())?;
    crate::app::snippets::SnippetLibrary::load(store).toggle_favorite(checks)
}

fn seed_conflicting_keymap(root: &Path) -> Result<(), String> {
    let mut saved = KeymapPreferences::default();
    saved.set_for_platform(
        Platform::current().id(),
        vec![
            KeymapEntry::new("nav.hosts", "shell", Some("ctrl-alt-h".to_owned())),
            KeymapEntry::new("nav.settings", "shell", Some("ctrl-alt-h".to_owned())),
        ],
    );
    PreferencesStore::at(root)
        .save(&Preferences {
            keymap: Some(saved),
            ..Default::default()
        })
        .map_err(|error| format!("the shortcut fixture could not be written: {error}"))?;
    Ok(())
}

/// Nothing to prepare: the empty page is what a fresh data directory holds.
fn nothing(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Writes two non-secret provider records. Their documentation-only URLs are never opened.
fn seed_ai_providers(root: &Path) -> Result<(), String> {
    let mut book = AiProviderBook::new();
    for (name, protocol, url, model) in [
        (
            "Fixture OpenAI",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.example.invalid/v1",
            "gpt-fixture",
        ),
        (
            "Fixture Anthropic",
            AiProtocol::Anthropic,
            "https://api.anthropic.example.invalid",
            "claude-fixture",
        ),
    ] {
        book.create(name, protocol, url, model, false, false)
            .map_err(|error| format!("the AI provider fixture is invalid: {error}"))?;
    }
    AiProviderStore::at(root)
        .save(&book)
        .map_err(|error| format!("the AI provider fixture could not be written: {error}"))
}

/// Adds a fixed two-turn global conversation. No model produced or receives these words.
fn seed_ai_history(root: &Path) -> Result<(), String> {
    seed_ai_providers(root)?;
    let provider = AiProviderStore::at(root)
        .load()
        .map_err(|error| format!("the AI provider fixture could not be read: {error}"))?
        .default_provider_id();
    let mut book = AiHistoryBook::new();
    for (role, content, created_unix) in [
        (
            AiMessageRole::User,
            "Why did the fixture deployment return HTTP 502?",
            1_794_816_000,
        ),
        (
            AiMessageRole::Assistant,
            "Check the upstream health first.\n\n```sh\ncurl -i https://status.example.invalid/health\n```\n\nThen compare the upstream timeout with the gateway log. This reply is static fixture text.",
            1_794_816_005,
        ),
    ] {
        book.push_message(
            "global",
            provider,
            AiHistoryMessage::new(role, content, created_unix),
        );
    }
    AiHistoryStore::at(root)
        .save(&book)
        .map_err(|error| format!("the AI history fixture could not be written: {error}"))
}

/// The fixed conversation, updated now, plus four more whose last turns fall on
/// earlier days of the capture's own clock, so the list shows every date section.
/// Each is one static question and answer; no model produced or receives them.
fn seed_ai_history_grouped(root: &Path) -> Result<(), String> {
    const DAY: u64 = 86_400;
    seed_ai_providers(root)?;
    let provider = AiProviderStore::at(root)
        .load()
        .map_err(|error| format!("the AI provider fixture could not be read: {error}"))?
        .default_provider_id();
    let now = crate::app::notes::now_unix();
    let mut book = AiHistoryBook::new();
    for (id, scope, question, answer, at) in [
        (
            "global",
            None,
            "Why did the fixture deployment return HTTP 502?",
            "Check the upstream health first. This reply is static fixture text.",
            now,
        ),
        (
            "thread:fixture-yesterday",
            Some("global"),
            "How do I rotate the nginx logs without a restart?",
            "Send USR1 to the master process after moving the files. Static fixture text.",
            now.saturating_sub(DAY),
        ),
        (
            "thread:fixture-three-days",
            Some("session:fixture"),
            "What does exit code 137 mean?",
            "The process was killed, usually by the OOM killer. Static fixture text.",
            now.saturating_sub(3 * DAY),
        ),
        (
            "thread:fixture-five-days",
            Some("global"),
            "Compare rsync and scp for a large tree",
            "rsync resumes and skips unchanged files; scp copies everything. Static fixture text.",
            now.saturating_sub(5 * DAY),
        ),
        (
            "thread:fixture-earlier",
            Some("global"),
            "Write a systemd timer that runs a backup nightly",
            "Pair a oneshot service with a timer using OnCalendar=daily. Static fixture text.",
            now.saturating_sub(40 * DAY),
        ),
    ] {
        for (role, content, created_unix) in [
            (AiMessageRole::User, question, at.saturating_sub(5)),
            (AiMessageRole::Assistant, answer, at),
        ] {
            book.push_message_in_scope(
                id,
                scope.map(str::to_owned),
                provider,
                AiHistoryMessage::new(role, content, created_unix),
            );
        }
    }
    AiHistoryStore::at(root)
        .save(&book)
        .map_err(|error| format!("the AI history fixture could not be written: {error}"))
}

/// A long Markdown answer: headings, a list, a code block with an unbroken line and
/// enough paragraphs that the transcript overflows the window. Static text only.
const AI_LONG_REPLY: &str = "## Where the 502 comes from\n\nThe gateway returns 502 when the upstream closes the connection before a complete response. This reply is static fixture text; no model produced it.\n\n1. Compare the upstream response time with the gateway's `proxy_read_timeout`.\n2. Check whether the upstream restarts during deploys.\n3. Look for connection resets in the upstream log.\n\n```sh\ncurl -sS -o /dev/null -w '%{http_code} %{time_total}\\n' https://status.example.invalid/health?probe=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\njournalctl -u gateway --since '10 min ago' | grep -E 'upstream (prematurely closed|timed out)'\n```\n\n## What to change first\n\nRaise the timeout only after the upstream's own latency is understood. A retry policy hides slow upstreams instead of fixing them, and doubles the load during an incident.\n\n- Keep the original request ID in the incident log.\n- Record the time of each deploy beside the 502 count.\n- Re-run the probe after each change and compare.\n\n## If the upstream is healthy\n\nLook at the gateway itself: worker limits, keep-alive settings and the connection pool. A pool that is too small queues requests until they time out, which shows up as 502 or 504 depending on where the wait ends.\n\nWhen the numbers are in, write them into the runbook so the next incident starts from them.";

/// Adds a longer conversation: the fixed first turn, then a second question and the
/// long Markdown answer above. No model produced or receives these words.
fn seed_ai_long(root: &Path) -> Result<(), String> {
    seed_ai_history(root)?;
    push_ai_turns(
        root,
        &[
            (
                AiMessageRole::User,
                "Walk me through the 502 triage step by step.",
                1_794_816_060,
            ),
            (AiMessageRole::Assistant, AI_LONG_REPLY, 1_794_816_065),
        ],
    )
}

/// A static Markdown answer with a three-column and a four-column table whose cells are
/// Chinese sentences of 10 to 30 characters: the shape that used to collapse to one or
/// two characters a column in a narrow panel (ADR-5). No model produced it.
const AI_TABLE_REPLY: &str = "## 磁盘占用排查\n\n以下为夹具中的静态文本，不是模型回复。\n\n| 排名 | 占用目录 | 清理建议 |\n| --- | --- | --- |\n| 第一名 | /var/log/journal 中积累的系统日志 | 使用 journalctl 设置保留天数后再清理旧的归档文件 |\n| 第二名 | /var/lib/docker 下的悬空镜像与停止的容器 | 先确认没有服务依赖这些镜像，再执行 prune 命令 |\n| 第三名 | 用户主目录里的下载缓存和临时压缩包 | 与使用者确认后移动到对象存储或直接删除 |\n\n| 主机 | 分区 | 已用比例 | 下一步 |\n| --- | --- | --- | --- |\n| build-01 构建服务器 | 根分区挂载在 /dev/nvme0n1p2 | 百分之九十二，接近告警阈值 | 今晚维护窗口内清理构建缓存并扩容 |\n| api-02 接口服务器 | 数据分区挂载在 /data | 百分之七十八，仍有余量 | 下周复查日志轮转策略是否生效 |";

/// Adds a turn whose answer is [`AI_TABLE_REPLY`] after the fixed first turn.
fn seed_ai_table(root: &Path) -> Result<(), String> {
    seed_ai_history(root)?;
    push_ai_turns(
        root,
        &[
            (
                AiMessageRole::User,
                "按占用排一下磁盘目录，并给出清理建议。",
                1_794_816_060,
            ),
            (AiMessageRole::Assistant, AI_TABLE_REPLY, 1_794_816_065),
        ],
    )
}

/// Long wrapped conclusions immediately after a table used to disappear below
/// the composer or overlap the next user message. Nothing in this fixture runs.
fn seed_diagnostics(root: &Path, follow_up: bool) -> Result<(), String> {
    use shellune_storage::{
        AiExecutionPlan, AiPlanStep, AiPlanStepStatus, AiStoredToolRecord, AiStoredUsage,
    };

    seed_ai_providers(root)?;
    let provider = AiProviderStore::at(root)
        .load()
        .map_err(|e| e.to_string())?
        .default_provider_id();
    let mut book = AiHistoryBook::new();
    let time = 1_794_816_000;
    let mut add = |message| book.push_message("global", provider, message);
    add(AiHistoryMessage::user(
        "请分析以下系统资源指标与高占用进程，指出可能的瓶颈并给出排查建议。",
        time,
    ));
    let mut reply = AiHistoryMessage::new(
        AiMessageRole::Assistant,
        r#"### 资源概况

CPU 负载平稳。先检查内存压力与当前分页速率，再看磁盘空间变化。

```sh
# 查看分页与交换空间
vm_stat
sysctl vm.swapusage
```

### 建议处理顺序

| 优先级 | 操作 | 预期结果 |
| --- | --- | --- |
| P0 🔴 | 检查实时内存压力和换页频率 | 确认内存瓶颈 |
| P0 🔴 | 定位内存占用最高的 20 个进程 | 找出资源消耗来源 |
| P0 🔴 | 查看磁盘空间和增长速度 | 确认交换空间余量 |
| P1 🟠 | 关闭闲置应用和后台服务 | 降低物理内存占用 |
| P1 🟠 | 检查 Docker、虚拟机和本地服务 | 减少持续资源消耗 |
| P1 🟠 | 保存工作后重启并对比 | 排查内存泄漏 |
| P2 🟢 | 优化开机启动项 | 降低日常资源占用 |
| P2 🟢 | 持续监控资源变化 | 判断问题是否复发 |

**结论**　目前交换空间占用了 10.2 GiB，磁盘只剩 19 GiB。需要结合换页频率和磁盘写入量，判断它们是否影响了系统响应速度。

建议先执行上面的诊断命令，把输出作为上下文附加到对话中。我可以逐个分析占用较高的进程，判断哪些属于正常占用、哪些可能存在内存泄漏，以及哪些可以安全关闭或优化。"#,
        time + 8,
    );
    reply.model = Some("gpt-fixture".into());
    reply.usage = Some(AiStoredUsage {
        input_units: 3102,
        output_units: 1163,
        total_units: 4265,
    });
    add(reply);
    if follow_up {
        add(AiHistoryMessage::user(
            "帮我检查一下，只查看当前状态。",
            time + 53,
        ));
        let mut reply = AiHistoryMessage::new(
            AiMessageRole::Assistant,
            "当前内存压力正常。单个进程最高占用 611 MiB。终端还未返回最后一条命令的退出状态，暂时无法确认磁盘使用量。",
            time + 81,
        );
        reply.model = Some("gpt-fixture".into());
        reply.usage = Some(AiStoredUsage {
            input_units: 12482,
            output_units: 294,
            total_units: 12776,
        });
        let mut plan = AiExecutionPlan::default();
        for (index, (name, status, summary, duration)) in [
            ("read_monitor_metrics", "ok", "CPU、内存与网络", 21),
            ("list_monitor_processes", "ok", "按内存占用排序", 42),
            ("list_monitor_processes", "ok", "按 CPU 占用排序", 38),
            ("execute_terminal_command", "ok", "vm_stat", 1530),
            ("execute_terminal_command", "ok", "sysctl vm.swapusage", 844),
            ("execute_terminal_command", "command_unknown", "df -h", 1600),
            ("read_command_blocks", "ok", "读取最近的命令", 7),
            ("read_terminal_output", "ok", "读取最近的输出", 12),
        ]
        .into_iter()
        .enumerate()
        {
            plan.steps.push(AiPlanStep {
                call_id: Some(format!("diagnostic-{index}")),
                tool_name: name.into(),
                title: format!("{name} · {summary}"),
                status: if status == "ok" {
                    AiPlanStepStatus::Completed
                } else {
                    AiPlanStepStatus::Failed
                },
                summary: None,
            });
            reply.tool_records.push(AiStoredToolRecord {
                tool_name: name.into(),
                target: Some(
                    if name == "execute_terminal_command" {
                        "Zsh"
                    } else {
                        "2668f1c2-d008-4904-89c9-fb83f6c071d2"
                    }
                    .into(),
                ),
                status: status.into(),
                input_summary: Some(summary.into()),
                result_summary: Some(
                    if status == "ok" {
                        "已读取"
                    } else {
                        "退出状态未知"
                    }
                    .into(),
                ),
                redacted: false,
                duration_ms: Some(duration),
            });
        }
        reply.plan = Some(plan);
        add(reply);
    }
    AiHistoryStore::at(root)
        .save(&book)
        .map_err(|e| e.to_string())
}

/// Adds a question whose answer failed after the fixed first turn; the failure itself
/// is installed in memory by the scenario.
fn seed_ai_failure(root: &Path) -> Result<(), String> {
    seed_ai_history(root)?;
    push_ai_turns(
        root,
        &[(
            AiMessageRole::User,
            "Summarize the gateway log for the last hour.",
            1_794_816_060,
        )],
    )
}

/// Appends fixed turns to the global conversation written by [`seed_ai_history`].
fn push_ai_turns(root: &Path, turns: &[(AiMessageRole, &str, u64)]) -> Result<(), String> {
    let store = AiHistoryStore::at(root);
    let mut book = store
        .load()
        .map_err(|error| format!("the AI history fixture could not be read: {error}"))?;
    let provider = AiProviderStore::at(root)
        .load()
        .map_err(|error| format!("the AI provider fixture could not be read: {error}"))?
        .default_provider_id();
    for (role, content, created_unix) in turns {
        book.push_message(
            "global",
            provider,
            AiHistoryMessage::new(*role, *content, *created_unix),
        );
    }
    store
        .save(&book)
        .map_err(|error| format!("the AI history fixture could not be written: {error}"))
}

/// The fixed notes plus one long runbook, long enough that its body scrolls inside
/// the editor at every window size.
fn seed_notes_long(root: &Path) -> Result<(), String> {
    seed_notes(root)?;
    let store = NoteStore::at(root);
    let mut book = store
        .load()
        .map_err(|error| format!("the note fixture could not be read: {error}"))?;
    let body = (1..=80)
        .map(|step| {
            format!(
                "{step}. Check upstream pool {step}: compare latency with the gateway timeout and record the result."
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    book.create(
        "Gateway failover runbook",
        vec![
            "nginx".to_owned(),
            "failover".to_owned(),
            "incident".to_owned(),
        ],
        NoteScope::Global,
        format!("# Gateway failover\n\n{body}"),
        1_794_816_400,
    )
    .map_err(|error| format!("the long note fixture is invalid: {error}"))?;
    store
        .save(&book)
        .map_err(|error| format!("the long note fixture could not be written: {error}"))
}

/// The long notes and the long AI conversation together, for the side-panel shots
/// beside a display-only session.
fn seed_ai_long_and_notes_long(root: &Path) -> Result<(), String> {
    seed_ai_long(root)?;
    seed_notes_long(root)
}

/// Writes fixed Runbook records, including one whose host does not exist in this store.
fn seed_notes(root: &Path) -> Result<(), String> {
    let missing_host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the dangling-note host fixture is empty".to_owned())?
        .id();
    let mut book = NoteBook::new();
    for (title, tags, scope, body, updated) in [
        (
            "Release checklist",
            vec!["release".to_owned(), "ops".to_owned()],
            NoteScope::Global,
            "## Verify the workspace\n\n- [x] Review the changelog.\n- [ ] Run the workspace tests.\n\n```sh\ncargo test --workspace --all-features\n```\n\n## Record the release candidate\n\nSave the commit and build number in the release notes.\n\n```sh\ngit rev-parse --short HEAD\n```",
            1_794_816_000,
        ),
        (
            "Gateway 502 triage",
            vec!["nginx".to_owned(), "incident".to_owned()],
            NoteScope::Global,
            "Compare upstream response time with the gateway timeout before changing retry policy.\n\nKeep the original request ID in the incident log.",
            1_794_816_100,
        ),
        (
            "Database maintenance",
            vec!["database".to_owned(), "runbook".to_owned()],
            NoteScope::Global,
            "Confirm the backup, announce the maintenance window, and check replication after the migration.",
            1_794_816_200,
        ),
        (
            "Retired host recovery",
            vec!["archive".to_owned()],
            NoteScope::Host {
                host_id: missing_host,
            },
            "The old host was retired. Check the replacement host and update the connection before resuming recovery.",
            1_794_816_300,
        ),
    ] {
        book.create(title, tags, scope, body, updated)
            .map_err(|error| format!("the note fixture {title} is invalid: {error}"))?;
    }
    NoteStore::at(root)
        .save(&book)
        .map_err(|error| format!("the note fixture could not be written: {error}"))
}

/// A long inventory with mixed text, inline code and aligned numeric values.
fn inventory_note() -> String {
    let mut body = String::from(
        "## Release 26.12\n\n| Host | Region | Build | CPU | Memory | Disk | Last check | Status |\n\
         | :--- | :--- | :--- | ---: | ---: | ---: | :---: | :--- |",
    );
    for index in 0..36 {
        let name = ["api", "worker", "gateway", "cache"][index % 4];
        let region = ["east-1", "west-2", "central-1"][index % 3];
        let disk = 42 + (index * 19) % 51;
        let status = if disk >= 85 {
            "**Review disk**"
        } else {
            "Ready"
        };
        body.push_str(&format!(
            "\n| {name}-{:02} | {region} | `26.12.{}` | {}% | {} GiB | {disk}% | 08:{:02} | {status} |",
            index + 1,
            20 + index % 3,
            6 + (index * 13) % 69,
            4 << (index % 4),
            index + 10,
        ));
    }
    body
}

fn seed_inventory_note(root: &Path) -> Result<(), String> {
    let mut book = NoteBook::new();
    book.create(
        "Release inventory",
        vec!["release".to_owned(), "ops".to_owned()],
        NoteScope::Global,
        inventory_note(),
        1_794_816_000,
    )
    .map_err(|error| format!("the inventory note is invalid: {error}"))?;
    NoteStore::at(root)
        .save(&book)
        .map_err(|error| format!("the inventory note could not be written: {error}"))
}

/// Nothing to install: the destination is the whole state.
fn no_state(
    _: &mut ShelluneView,
    _: &mut Window,
    _: &mut Context<ShelluneView>,
) -> Result<(), String> {
    Ok(())
}

/// The bytes a terminal shot shows.
///
/// Written out rather than captured from a real shell: a shot has to be the same on every
/// machine and at every run, so the transcript is a fixture like the hosts are. It is a
/// plausible session, including colour, a Chinese line and a prompt, drawn in the same
/// grid a live shell uses.
const TRANSCRIPT: &str = "\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ git status -sb\r\n\
## main...origin/main\r\n\
 M crates/terminal/src/pty.rs\r\n\
?? docs/verification/ui/\r\n\
\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ cargo test -p shellune-terminal\r\n\
   Compiling shellune-terminal v0.4.0\r\n\
    Finished test [unoptimized + debuginfo] target(s)\r\n\
     Running unittests src/lib.rs\r\n\
running 42 tests\r\n\
test grid::wraps_at_the_last_column ... \x1b[32mok\x1b[0m\r\n\
test input::commits_a_chinese_glyph_whole ... \x1b[32mok\x1b[0m\r\n\
test pty::keeps_the_login_path ... \x1b[32mok\x1b[0m\r\n\
test paste::stages_a_confirmation ... \x1b[32mok\x1b[0m\r\n\
\r\n\
test result: \x1b[32mok\x1b[0m. 42 passed; 0 failed; 0 ignored\r\n\
\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ echo 部署完成\r\n\
部署完成\r\n\
\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ ";

/// A second shell a split shot puts beside the first. Nothing is started from it.
const SHOT_SPLIT_SHELL: &str = "zsh";

/// The bytes the second pane of a split shows: a short, different transcript, so the
/// two panes of one shot are told apart at a glance.
const SPLIT_TRANSCRIPT: &str = "\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ systemctl status shellune --no-pager\r\n\
\x1b[32m●\x1b[0m shellune.service - Shellune terminal host\r\n\
     Active: \x1b[32mactive (running)\x1b[0m since Thu 2026-11-12 09:14:03 UTC\r\n\
\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ ";

/// Puts one display-only session on screen and returns it.
fn add_session(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    program: &str,
    content: &[u8],
) -> Result<SessionId, String> {
    let shell = LocalShell::new(program, program);
    let id = view.attach_capture_session(shell, content, Some(window), cx);
    if view.pane_of(id).is_none() {
        return Err(format!(
            "the {program} session was recorded without a terminal"
        ));
    }
    Ok(id)
}

/// Three tabs: two local shells and one saved host, with the second tab carrying a
/// background bell (R5, R7).
fn show_tabs(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let first = add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    let second = add_session(
        view,
        window,
        cx,
        SHOT_SPLIT_SHELL,
        SPLIT_TRANSCRIPT.as_bytes(),
    )?;
    view.capture_note_attention(second, AttentionKind::Bell);
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.attach_capture_remote_session(
        &host,
        b"$ uptime\r\n 09:20:11 up 12 days\r\n$ ",
        Some(window),
        cx,
    );
    // The first tab is the one the shot is about: the other two say what a strip of
    // several tabs looks like, and one of them is calling from the background.
    view.activate(first, cx);
    Ok(())
}

/// The shells of the overflowing strip: enough programs that the titles differ.
const OVERFLOW_SHELLS: [&str; 7] = ["pwsh", "zsh", "bash", "fish", "nu", "cmd", "sh"];

/// How many tabs the overflowing strip holds.
const OVERFLOW_TABS: usize = 14;

/// The tab that is current in the overflowing strip: one in the middle, so tabs run on
/// past both ends.
const OVERFLOW_CURRENT: usize = 7;

/// The name the long-titled tab carries in the tab shots.
const LONG_TAB_NAME: &str = "production-database-primary eu-west-1 log watcher";

/// More tabs than the strip has room for, with one in the middle current (R2).
fn show_tabs_overflow(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut ids = Vec::new();
    for index in 0..OVERFLOW_TABS {
        let program = OVERFLOW_SHELLS[index % OVERFLOW_SHELLS.len()];
        ids.push(add_session(
            view,
            window,
            cx,
            program,
            TRANSCRIPT.as_bytes(),
        )?);
    }
    view.capture_name_tab(ids[2], LONG_TAB_NAME);
    view.activate(ids[OVERFLOW_CURRENT], cx);
    Ok(())
}

/// The title the program in the current tab of the program-title shot gives itself.
const PROGRAM_TAB_TITLE: &str = "✳ Claude Code";

/// The title the remote program of the program-title shot gives itself: a disguise
/// as a local shell, which the tooltip and the palette see through.
const REMOTE_PROGRAM_TITLE: &str = "vim /etc/nginx/nginx.conf";

/// Three tabs whose labels come from three places: the current one titled by its
/// program (OSC 0), a plain shell keeping its automatic name, and a saved host's tab
/// titled by the program running there (R2).
fn show_tabs_program_title(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let titled = format!("\x1b]0;{PROGRAM_TAB_TITLE}\x07{TRANSCRIPT}");
    let first = add_session(view, window, cx, SHOT_SHELL, titled.as_bytes())?;
    add_session(
        view,
        window,
        cx,
        SHOT_SPLIT_SHELL,
        SPLIT_TRANSCRIPT.as_bytes(),
    )?;
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let remote = format!("\x1b]2;{REMOTE_PROGRAM_TITLE}\x07$ ");
    view.attach_capture_remote_session(&host, remote.as_bytes(), Some(window), cx);
    view.activate(first, cx);
    Ok(())
}

/// A shell with a long name beside a saved host's tab that is connecting again (R2).
fn show_tabs_connecting(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let first = add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    view.capture_name_tab(first, LONG_TAB_NAME);
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let remote = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_reconnecting(remote);
    // The long-named tab is the current one, so its title is drawn at full weight and
    // the connecting tab is one in the background.
    view.activate(first, cx);
    Ok(())
}

/// The connecting-tab fixture with a newer release on offer and a failed sync, the two
/// notices the top row carries on every page (R2, R9).
fn show_tabs_notices(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_tabs_connecting(view, window, cx)?;
    view.capture_update_notice(cx);
    view.capture_sync_failed(cx);
    Ok(())
}

/// One session in a tab of its own, split left and right, with the new pane active
/// (R5, R12).
fn show_split(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    let shell = LocalShell::new(SHOT_SPLIT_SHELL, SHOT_SPLIT_SHELL);
    view.capture_split_with_session(
        SplitAxis::LeftRight,
        shell,
        SPLIT_TRANSCRIPT.as_bytes(),
        window,
        cx,
    )
    .ok_or_else(|| "the split did not produce a second pane".to_owned())?;
    Ok(())
}

/// A saved host's live terminal, nothing else open: the quiet bottom bar (R2).
fn show_ssh(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    Ok(())
}

/// The same terminal while its processor is high, which the bar names (R2).
fn show_ssh_high_usage(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_ssh(view, window, cx)?;
    view.capture_high_usage(cx)
}

/// A saved host's terminal whose connection ended (R5, R12).
fn show_disconnected(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_end_session(id, SessionFailure::ConnectionLost, cx);
    Ok(())
}

/// A long reason, the way a jump host or a dropped channel really words one: a
/// sentence, the hop it came from and the raw transport error, over several lines.
const LONG_DIAGNOSTIC: &str = "The connection to deploy@10.0.4.12:22 was lost while the \
session was live: no answer to 3 keepalive probes sent 15 seconds apart.
hop 1: jump.example.com:22 (bastion) answered; hop 2: 10.0.4.12:22 stopped answering.
transport: channel 0 closed by the peer: Connection reset by peer (os error 10054) \
at C:\\Users\\someone\\AppData\\Local\\Temp\\shellune-ssh-0123456789abcdef\\control.sock
the last 2 KiB of output were kept on screen; nothing typed after the loss was sent.
retrying will dial the same chain again with the credentials the host remembers.";

/// The banner over a saved host's terminal that failed after it had shown output
/// (ADR-6): put back into connecting, the way a reconnect starts, and refused.
fn show_banner_failed(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_reconnecting(id);
    view.capture_end_session(id, SessionFailure::TimedOut, cx);
    Ok(())
}

/// The banner of a lost connection with its details unfolded (ADR-6).
fn show_banner_details(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_disconnected(view, window, cx)?;
    let id = view
        .open_sessions()
        .into_iter()
        .next()
        .ok_or_else(|| "the fixture opened no session".to_owned())?;
    view.capture_open_diagnostic(id);
    Ok(())
}

/// The banner of a lost connection whose long diagnostic is unfolded (ADR-6).
fn show_banner_long(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_end_session(
        id,
        SessionFailure::RemoteIoFailed {
            host: host.target(),
            reason: LONG_DIAGNOSTIC.to_owned(),
        },
        cx,
    );
    view.capture_open_diagnostic(id);
    Ok(())
}

/// The serial strip, in the two states a device produces: open, and not open (R21).
///
/// Two panes: one whose port is open and carries a transcript, and one whose port did not
/// open, which names the device, the cause, the settings that were asked for and what the
/// port list really holds. No device is opened for either of them, so the shot proves what
/// the interface says in these states and nothing about a port.
fn show_serial(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let live = view.attach_capture_serial_session(
        "Console cable",
        "COM3",
        "115200 8N1, none flow control",
        PaneState::Live,
        PortScan::NotAsked,
        None,
        SERIAL_TRANSCRIPT.as_bytes(),
        Some(window),
        cx,
    );
    if view.pane_of(live).is_none() {
        return Err("the serial session was recorded without a terminal".to_owned());
    }
    let busy = "COM7: port is in use. Close the other program that holds this port, then \
                open it again.";
    view.attach_capture_serial_session(
        "Radio",
        "COM7",
        "9600 7E2, XON/XOFF flow control",
        PaneState::Failed(shellune_core::SessionFailure::ConnectionFailed {
            reason: busy.to_owned(),
        }),
        PortScan::Ready(vec![shellune_serial::PortInfo::sample(
            "COM3",
            "COM3",
            Some("USB serial adapter"),
        )]),
        Some(busy.to_owned()),
        b"",
        Some(window),
        cx,
    );
    view.activate(live, cx);
    Ok(())
}

/// Where the serial shot has arrived: two serial panes are on screen with their strips.
fn serial_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    let shown = view
        .open_sessions()
        .into_iter()
        .filter(|id| {
            view.pane_of(*id)
                .is_some_and(|pane| pane.read(cx).is_serial())
        })
        .count();
    if shown < 2 {
        return Err(format!("only {shown} serial panes are on screen"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Remote desktops
// ---------------------------------------------------------------------------

/// The desktop the scripted frames describe. Nothing is negotiated: the size is the
/// one the regions claim.
const DESKTOP_SIZE: (u32, u32) = (1280, 720);

/// A saved RDP connection for a shot. Nothing dials it.
fn capture_rdp_record() -> shellune_core::ConnectionRecord {
    shellune_core::ConnectionRecord::Rdp(
        shellune_core::RdpConfig::new("Design workstation", "10.0.0.40", Some("alice"))
            .expect("a valid RDP record"),
    )
}

/// A saved VNC connection for a shot. Nothing dials it.
fn capture_vnc_record() -> shellune_core::ConnectionRecord {
    shellune_core::ConnectionRecord::Vnc(
        shellune_core::VncConfig::new("Build monitor", "10.0.0.41").expect("a valid VNC record"),
    )
}

/// The regions the scripted desktop is made of: a wallpaper, a window with a title bar
/// and a body, and a bar along the bottom.
///
/// They are flat colours on purpose. The shot is of the chrome the application draws
/// around a picture - the controls, the zoom, the notice - and a photorealistic
/// snapshot would suggest a server drew it.
fn desktop_regions() -> Vec<LinkEvent> {
    vec![
        LinkEvent::Frame(solid(
            0,
            0,
            1280,
            720,
            DESKTOP_SIZE,
            [0x30, 0x28, 0x22, 0xff],
        )),
        LinkEvent::Frame(solid(
            120,
            96,
            640,
            420,
            DESKTOP_SIZE,
            [0xf4, 0xf4, 0xf4, 0xff],
        )),
        LinkEvent::Frame(solid(
            120,
            96,
            640,
            36,
            DESKTOP_SIZE,
            [0xb0, 0x6a, 0x2d, 0xff],
        )),
        LinkEvent::Frame(solid(
            0,
            688,
            1280,
            32,
            DESKTOP_SIZE,
            [0x2a, 0x26, 0x22, 0xff],
        )),
    ]
}

/// Mounts one scripted desktop and applies what its link already holds.
fn mount_desktop(
    view: &mut ShelluneView,
    record: &shellune_core::ConnectionRecord,
    events: Vec<LinkEvent>,
    cx: &mut Context<ShelluneView>,
) -> Result<SessionId, String> {
    let (link, _log) = ScriptedLink::new(events);
    let id = view.attach_scripted_desktop(record, Box::new(link), cx);
    let pane = view
        .desktop_of(id)
        .cloned()
        .ok_or_else(|| "the desktop surface was not mounted".to_owned())?;
    pane.update(cx, |pane, cx| {
        pane.pump_once(cx);
    });
    Ok(id)
}

/// An RDP session with its first picture: the controls, the zoom and the tab around it.
fn show_desktop_rdp(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut events = vec![LinkEvent::State {
        state: LinkState::Connected,
        failure: LinkFailure::None,
        detail: 0,
        reason: String::new(),
    }];
    events.extend(desktop_regions());
    let id = mount_desktop(view, &capture_rdp_record(), events, cx)?;
    // The zoom is one of the controls the shot is about, so it is off its default.
    if let Some(pane) = view.desktop_of(id).cloned() {
        pane.update(cx, |pane, cx| pane.zoom_in(cx));
    }
    Ok(())
}

/// A live desktop of `record` with its toolbar folded, the way an idle one is left. The
/// capture never folds it by itself, so the fixture does.
fn show_desktop_folded(
    view: &mut ShelluneView,
    record: &shellune_core::ConnectionRecord,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut events = vec![LinkEvent::State {
        state: LinkState::Connected,
        failure: LinkFailure::None,
        detail: 0,
        reason: String::new(),
    }];
    events.extend(desktop_regions());
    let id = mount_desktop(view, record, events, cx)?;
    if let Some(pane) = view.desktop_of(id).cloned() {
        pane.update(cx, |pane, cx| pane.set_controls_collapsed(true, cx));
    }
    Ok(())
}

/// Where a folded desktop shot has arrived: a live picture without its toolbar.
fn desktop_folded_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    desktop_live_ready(view, cx)?;
    let folded = view.open_sessions().into_iter().any(|id| {
        view.desktop_of(id)
            .is_some_and(|pane| !pane.read(cx).controls_shown())
    });
    folded
        .then_some(())
        .ok_or_else(|| "the desktop toolbar is not folded".to_owned())
}

/// An RDP session whose floating toolbar is under its keyboard cursor: the ring
/// around the first enabled control, the icons and the numeric zoom readout in
/// one bar, exactly where the keystroke that reveals the bar puts them.
fn show_desktop_toolbar_cursor(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut events = vec![LinkEvent::State {
        state: LinkState::Connected,
        failure: LinkFailure::None,
        detail: 0,
        reason: String::new(),
    }];
    events.extend(desktop_regions());
    let id = mount_desktop(view, &capture_rdp_record(), events, cx)?;
    if let Some(pane) = view.desktop_of(id).cloned() {
        pane.update(cx, |pane, cx| {
            // Off the default, so the readout shows its number rather than the fit
            // icon and the shot covers both texts of the zoom state. One step right
            // puts the cursor on the readout itself, so the ring and the number the
            // fixture names are the same control; the zoom-in end behind it is the
            // bar's one disabled control.
            pane.zoom_in(cx);
            pane.reveal_toolbar_cursor(cx);
            pane.advance_toolbar_cursor_for_capture(cx);
        });
    }
    Ok(())
}

/// Where a toolbar cursor shot has arrived: a live picture and the cursor on a control.
fn desktop_toolbar_cursor_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    desktop_live_ready(view, cx)?;
    let cursor = view
        .open_sessions()
        .into_iter()
        .filter_map(|id| view.desktop_of(id).cloned())
        .find_map(|pane| pane.read(cx).toolbar_cursor_selector_for_test());
    if cursor.is_none() {
        return Err("no desktop surface has its toolbar cursor up".to_owned());
    }
    Ok(())
}

/// A VNC session the server refused: the card that says which step failed and what to
/// do next.
fn show_desktop_vnc_failed(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let reason = "the server refused the password";
    let events = vec![
        LinkEvent::State {
            state: LinkState::Connecting,
            failure: LinkFailure::None,
            detail: 0,
            reason: String::new(),
        },
        LinkEvent::State {
            state: LinkState::Failed(LinkFailure::Authentication),
            failure: LinkFailure::Authentication,
            detail: 0,
            reason: reason.to_owned(),
        },
    ];
    mount_desktop(view, &capture_vnc_record(), events, cx)?;
    Ok(())
}

/// An RDP server that asks whether its certificate is trusted, before any picture: the
/// question card over the place the picture will be (ADR-7).
fn show_desktop_certificate(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let events = vec![
        LinkEvent::State {
            state: LinkState::Connecting,
            failure: LinkFailure::None,
            detail: 0,
            reason: String::new(),
        },
        LinkEvent::Certificate {
            request_id: 7,
            host: "build-monitor.example.internal".to_owned(),
            subject: "CN=build-monitor.example.internal".to_owned(),
            issuer: "CN=Example Internal CA".to_owned(),
            fingerprint: "3F:9A:61:0C:D2:7E:44:B8:19:A5:C3:70:5E:2D:88:F1:06:BC:4A:93:72:D1:15:EA:90:32:7C:84:0B:A2:6F:38".to_owned(),
            flags: 0,
        },
    ];
    mount_desktop(view, &capture_rdp_record(), events, cx)?;
    Ok(())
}

fn show_changed_certificate(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_desktop_certificate(view, window, cx)?;
    let pane = view
        .open_sessions()
        .into_iter()
        .find_map(|id| view.desktop_of(id).cloned())
        .ok_or("missing RDP pane")?;
    pane.update(cx, |pane, cx| {
        pane.capture_prior_certificate("BE:04:91:8B:C9:E8:A0:77:27:DC:A1:C5:1E:2D:80:F0:19:21:44:30:21:DC:1A:72:02:2B:78:84:0B:B0:03:94".to_owned(), cx);
    });
    Ok(())
}

fn show_desktop_credentials(
    view: &mut ShelluneView,
    _: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let event = LinkEvent::State {
        state: LinkState::Failed(LinkFailure::CredentialsRequired),
        failure: LinkFailure::CredentialsRequired,
        detail: 0,
        reason: String::new(),
    };
    mount_desktop(view, &capture_rdp_record(), vec![event], cx)?;
    Ok(())
}

/// A live RDP session whose last send did not reach the remote side: the strip over the
/// picture, which is the only place that sentence can be read.
fn show_desktop_send_problem(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut events = vec![LinkEvent::State {
        state: LinkState::Connected,
        failure: LinkFailure::None,
        detail: 0,
        reason: String::new(),
    }];
    events.extend(desktop_regions());
    let id = mount_desktop(view, &capture_rdp_record(), events, cx)?;
    let reason = LinkError::State.reason();
    if let Some(pane) = view.desktop_of(id).cloned() {
        pane.update(cx, |pane, cx| pane.show_send_problem(&reason, cx));
    }
    Ok(())
}

/// A live RDP session that reported a folder it could not map and a clipboard the
/// server refused: the notices over the picture, each said once (R1, R5).
fn show_desktop_notices(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut events = vec![LinkEvent::State {
        state: LinkState::Connected,
        failure: LinkFailure::None,
        detail: 0,
        reason: String::new(),
    }];
    events.extend(desktop_regions());
    events.push(LinkEvent::Notice(Notice::DriveUnavailable(
        DriveProblem::Missing,
    )));
    events.push(LinkEvent::Notice(Notice::ClipboardRefused));
    mount_desktop(view, &capture_rdp_record(), events, cx)?;
    Ok(())
}

/// The folder the RDP editor shot shows as mapped. Nothing reads it.
const CAPTURE_DRIVE_FOLDER: &str = r"C:\Users\alice\Exchange";

/// Writes one RDP connection that maps a folder and one VNC connection with its
/// clipboard off, so each editor opens on the new fields with a value in them.
fn seed_sharing_connections(root: &Path) -> Result<(), String> {
    let mut book = shellune_storage::HostBook::new();
    let mut rdp = shellune_core::RdpConfig::new("Design workstation", "10.0.0.40", Some("alice"))
        .map_err(|error| format!("the RDP fixture is invalid: {error}"))?;
    rdp.set_drive_folder(Some(CAPTURE_DRIVE_FOLDER))
        .map_err(|error| format!("the folder fixture is invalid: {error}"))?;
    let mut vnc = shellune_core::VncConfig::new("Build monitor", "10.0.0.41")
        .map_err(|error| format!("the VNC fixture is invalid: {error}"))?;
    vnc.set_clipboard(false);
    for record in [
        shellune_core::ConnectionRecord::Rdp(rdp),
        shellune_core::ConnectionRecord::Vnc(vnc),
    ] {
        book.insert_connection(record)
            .map_err(|error| format!("the connection fixture could not be added: {error}"))?;
    }
    HostStore::at(root)
        .save(&book)
        .map_err(|error| format!("the connection fixture could not be written: {error}"))
}

/// Opens the editor of the saved connection of one protocol, the way its row's edit
/// button does.
fn show_connection_editor(
    view: &mut ShelluneView,
    protocol: shellune_core::ProtocolKind,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let id = view
        .book()
        .connections()
        .iter()
        .find(|record| record.protocol() == protocol)
        .map(shellune_core::ConnectionRecord::id)
        .ok_or_else(|| format!("no saved {} connection to edit", protocol.label()))?;
    view.edit_connection_for_test(id, cx);
    Ok(())
}

/// The RDP editor on a saved connection: the clipboard switch and the mapped folder.
fn show_rdp_editor(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_connection_editor(view, shellune_core::ProtocolKind::Rdp, cx)
}

/// The VNC editor on a saved connection: the clipboard switch, turned off.
fn show_vnc_editor(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_connection_editor(view, shellune_core::ProtocolKind::Vnc, cx)
}

/// Where an editor shot has arrived: the form is open on a saved record of that
/// protocol and holds the values the fixture wrote.
fn connection_editor_ready_for(
    view: &ShelluneView,
    protocol: shellune_core::ProtocolKind,
) -> Result<(), String> {
    let draft = view
        .hosts_state()
        .protocol_draft()
        .ok_or_else(|| "no connection form is open".to_owned())?;
    if draft.protocol() != protocol || draft.editing().is_none() {
        return Err(format!(
            "the open form is a {} form, not the saved {} connection",
            draft.protocol().label(),
            protocol.label()
        ));
    }
    Ok(())
}

fn rdp_editor_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    connection_editor_ready_for(view, shellune_core::ProtocolKind::Rdp)?;
    let folder = view
        .hosts_state()
        .protocol_draft()
        .map(|draft| draft.text(ConnectionFormField::DriveFolder).to_owned())
        .unwrap_or_default();
    if folder != CAPTURE_DRIVE_FOLDER {
        return Err(format!("the folder field holds {folder:?}"));
    }
    Ok(())
}

fn vnc_editor_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    connection_editor_ready_for(view, shellune_core::ProtocolKind::Vnc)?;
    if view
        .hosts_state()
        .protocol_draft()
        .is_some_and(|draft| draft.clipboard())
    {
        return Err("the clipboard switch is on; the fixture turned it off".to_owned());
    }
    Ok(())
}

/// Where a desktop shot has arrived: one session with a surface that has a picture.
fn desktop_live_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    let shown = view
        .open_sessions()
        .into_iter()
        .filter(|id| {
            view.desktop_of(*id)
                .is_some_and(|pane| pane.read(cx).surface().size() == DESKTOP_SIZE)
        })
        .count();
    if shown != 1 {
        return Err(format!("{shown} desktop surfaces hold a picture"));
    }
    Ok(())
}

/// Where the certificate shot has arrived: one surface waiting for the answer.
fn desktop_certificate_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    let asked = view.open_sessions().into_iter().any(|id| {
        view.desktop_of(id)
            .is_some_and(|pane| pane.read(cx).certificate_asked())
    });
    if !asked {
        return Err("no desktop surface is asking about its certificate".to_owned());
    }
    Ok(())
}

/// Where a failed desktop shot has arrived: one session whose surface stopped with a
/// reason, whichever failure the protocol layer named.
fn desktop_failed_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    let phases: Vec<String> = view
        .open_sessions()
        .into_iter()
        .filter_map(|id| {
            view.desktop_of(id)
                .map(|pane| format!("{:?}", pane.read(cx).phase()))
        })
        .collect();
    let failed = view.open_sessions().into_iter().any(|id| {
        view.desktop_of(id)
            .is_some_and(|pane| pane.read(cx).phase().failure().is_some())
    });
    if !failed {
        return Err(format!(
            "the desktop session did not report a failure: {phases:?}"
        ));
    }
    Ok(())
}
/// Writes a hosts file that cannot be read, so the failed state is the real one.
fn damage_hosts(root: &Path) -> Result<(), String> {
    let path = HostStore::at(root.to_path_buf()).path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("the run root could not be created: {error}"))?;
    }
    std::fs::write(&path, "{ this is not a host book }")
        .map_err(|error| format!("the damaged fixture could not be written: {error}"))
}

/// Writes one book holding both kinds of record: saved hosts and desktop or serial
/// connections, so the list draws the rows of another protocol beside them.
fn seed_connections(root: &Path) -> Result<(), String> {
    let mut book = shellune_storage::HostBook::new();
    for host in saved_hosts()? {
        book.apply(&HostEdit::create(host))
            .map_err(|error| format!("the host fixture could not be built: {error}"))?;
    }
    for record in [
        shellune_core::ConnectionRecord::Rdp(
            shellune_core::RdpConfig::new("Design workstation", "10.0.0.40", Some("alice"))
                .map_err(|error| format!("the RDP fixture is invalid: {error}"))?,
        ),
        shellune_core::ConnectionRecord::Vnc(
            shellune_core::VncConfig::new("Build monitor", "10.0.0.41")
                .map_err(|error| format!("the VNC fixture is invalid: {error}"))?,
        ),
        shellune_core::ConnectionRecord::Serial(
            shellune_core::SerialConfig::new("Console cable", "COM3")
                .map_err(|error| format!("the serial fixture is invalid: {error}"))?,
        ),
    ] {
        book.insert_connection(record)
            .map_err(|error| format!("the connection fixture could not be added: {error}"))?;
    }
    HostStore::at(root)
        .save(&book)
        .map_err(|error| format!("the connection fixture could not be written: {error}"))
}

/// Where the mixed-list shot has arrived: the list holds the saved connections too.
fn connections_listed_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let saved = view.book().connections().len();
    if saved != 3 {
        return Err(format!("{saved} connections are in the book, not three"));
    }
    Ok(())
}

/// Narrows the list with a phrase nothing matches, the way a person would.
fn show_no_match(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.search_hosts("no-such-host", cx);
    Ok(())
}

/// Types an address into the home page's search: a saved host answers it, and the
/// "connect to …" row sits on top of it (ADR-3).
fn show_direct(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.search_hosts("deploy@192.0.2.24", cx);
    Ok(())
}

/// Where the direct-connection shot has arrived: the search reads as an address.
fn direct_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    home_hosts_ready(view, cx)?;
    if crate::app::hosts::parse_quick_target(view.hosts_state().search()).is_none() {
        return Err("the search does not read as user@host".to_owned());
    }
    Ok(())
}

/// The favourites place of the sidebar (ADR-3).
fn show_home_favorites(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_home_section(crate::app::hosts::HomeSection::Favorites, cx);
    Ok(())
}

/// The sidebar folded to its icons on a wide window (ADR-3).
fn show_home_folded(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_home_fold(true, cx);
    Ok(())
}

/// Where the folded shot has arrived.
fn home_folded_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    home_hosts_ready(view, cx)?;
    if !view.home_sidebar_folded() {
        return Err("the sidebar is not folded".to_owned());
    }
    Ok(())
}

/// Where the zero-result shot has arrived: the phrase is the one the list reads, and
/// it keeps nothing.
fn no_match_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.hosts_state().search() != "no-such-host" {
        return Err("the search phrase did not reach the list".to_owned());
    }
    Ok(())
}

/// Where the failed-store shot has arrived: the hosts destination reports the failure
/// instead of an empty book.
fn hosts_failed_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.workspace().state(Destination::Hosts) {
        SectionState::Failed => Ok(()),
        other => Err(format!("the hosts page is {other:?}, not failed")),
    }
}

/// One OSC 133 sequence as shell integration writes it.
fn capture_osc(payload: &str) -> Vec<u8> {
    let mut bytes = b"\x1b]".to_vec();
    bytes.extend_from_slice(payload.as_bytes());
    bytes.push(0x07);
    bytes
}

/// The marker bytes of one command block: input, output and, unless `end` is empty,
/// its exit status. These are fed to a display-only pane; no command ever runs.
fn capture_block_bytes(command: &str, output: &str, end: &str) -> Vec<u8> {
    let mut bytes = capture_osc("133;B");
    bytes.extend_from_slice(command.as_bytes());
    bytes.extend_from_slice(&capture_osc("133;C"));
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(output.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    if !end.is_empty() {
        bytes.extend_from_slice(&capture_osc(end));
    }
    bytes
}

/// Three realistic blocks. `omitted` makes the first output longer than the terminal's
/// scrollback, so the details honestly carry the "earlier output omitted" state.
fn capture_blocks_content(omitted: bool) -> Vec<u8> {
    let test_output = if omitted {
        let mut output = String::new();
        for line in 0..1120 {
            output.push_str(&format!("test case_{line:04} ... ok\r\n"));
        }
        output.push_str("test result: ok. 1120 passed; 0 failed");
        output
    } else {
        "running 42 tests\r\ntest grid::wraps_at_the_last_column ... ok\r\ntest result: ok. 42 passed; 0 failed".to_owned()
    };
    let mut bytes = capture_block_bytes("cargo test -p shellune-terminal", &test_output, "133;D;0");
    bytes.extend_from_slice(&capture_block_bytes(
        "cargo clippy --workspace --all-targets",
        "warning: one lint needs attention\r\nwarning: shellune generated 1 warning",
        "133;D;1",
    ));
    bytes.extend_from_slice(&capture_block_bytes(
        "cargo run --bin shellune",
        "Compiling shellune\r\nRunning the workspace shell",
        "",
    ));
    bytes
}

/// Attaches a display-only integrated terminal and feeds the block bytes after the
/// presentation is integrated, the same order a live shell produces them in.
fn add_integrated_session(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    content: &[u8],
) -> Result<SessionId, String> {
    let id = add_session(view, window, cx, SHOT_SHELL, b"")?;
    let pane = view
        .pane_of(id)
        .cloned()
        .ok_or_else(|| "the integrated session has no terminal".to_owned())?;
    pane.update(cx, |pane, cx| {
        pane.set_presentation(TerminalMode::Integrated, cx);
        pane.feed_for_test(content, cx);
    });
    Ok(id)
}

fn capture_terminal_present(view: &ShelluneView, cx: &App) -> Result<(), String> {
    on_page(view, Destination::LocalShells, SectionState::Populated)?;
    let Some(pane) = view.pane() else {
        return Err("the terminal destination has no pane on screen".to_owned());
    };
    if pane
        .read(cx)
        .visible_text()
        .iter()
        .all(|line| line.trim().is_empty())
    {
        return Err("the terminal grid is blank".to_owned());
    }
    Ok(())
}

fn terminal_block_rows_ready(view: &ShelluneView, cx: &App, rows: usize) -> Result<(), String> {
    capture_terminal_present(view, cx)?;
    let count = view
        .pane()
        .map_or(0, |pane| pane.read(cx).capture_block_row_count());
    if count < rows {
        return Err(format!(
            "the block panel lists {count} rows, not at least {rows}"
        ));
    }
    Ok(())
}

fn show_terminal_blocks(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_integrated_session(view, window, cx, &capture_blocks_content(false))?;
    Ok(())
}

fn terminal_blocks_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_block_rows_ready(view, cx, 3)
}

fn show_terminal_block_details(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal_block_at(0, view, window, cx)
}

fn show_terminal_block_at(
    index: usize,
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let id = add_integrated_session(view, window, cx, &capture_blocks_content(index == 0))?;
    let pane = view
        .pane_of(id)
        .cloned()
        .ok_or_else(|| "the integrated session has no terminal".to_owned())?;
    if !pane.update(cx, |pane, cx| pane.capture_open_block_details(index, cx)) {
        return Err("the block fixture produced no details to open".to_owned());
    }
    Ok(())
}

fn terminal_block_details_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_blocks_ready(view, cx)?;
    let Some(pane) = view.pane() else {
        return Err("the integrated session has no terminal".to_owned());
    };
    if !pane.read(cx).capture_block_details_open() {
        return Err("no command block details are open".to_owned());
    }
    if !pane.read(cx).capture_open_block_output_omitted() {
        return Err("the open details do not report omitted output".to_owned());
    }
    Ok(())
}

fn show_terminal_blocks_empty(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal_blocks(view, window, cx)?;
    view.capture_open_search("no-such-command", window, cx);
    Ok(())
}

fn terminal_blocks_empty_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    capture_terminal_present(view, cx)?;
    if !view.capture_search_open(cx) {
        return Err("the zero-result query is not open".to_owned());
    }
    let count = view
        .pane()
        .map_or(usize::MAX, |pane| pane.read(cx).capture_block_row_count());
    if count != 0 {
        return Err(format!("the block panel lists {count} rows, not zero"));
    }
    Ok(())
}

fn show_terminal_scrolled_new_output(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut transcript = String::new();
    for line in 0..90 {
        transcript.push_str(&format!(
            "build step {line:02}: compiling workspace crate\r\n"
        ));
    }
    let id = add_session(view, window, cx, SHOT_SHELL, transcript.as_bytes())?;
    let pane = view
        .pane_of(id)
        .cloned()
        .ok_or_else(|| "the scrolled session has no terminal".to_owned())?;
    pane.update(cx, |pane, cx| {
        pane.capture_scroll_back(18, cx);
        pane.feed_for_test(b"new output: tests finished while you were reading\r\n", cx);
    });
    if !pane.read(cx).capture_scrolled_back() || !pane.read(cx).capture_unseen_output() {
        return Err("the fixture is not parked in scrollback with new output".to_owned());
    }
    Ok(())
}

fn terminal_scrolled_new_output_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    capture_terminal_present(view, cx)?;
    let Some(pane) = view.pane() else {
        return Err("the scrolled session has no terminal".to_owned());
    };
    if !pane.read(cx).capture_scrolled_back() {
        return Err("the viewport is not parked in scrollback".to_owned());
    }
    if !pane.read(cx).capture_unseen_output() {
        return Err("the new-output indicator state is not set".to_owned());
    }
    Ok(())
}

fn show_terminal_search_no_match(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_search("no such line in this transcript", window, cx);
    Ok(())
}

fn terminal_search_empty_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_search_ready(view, cx)?;
    let count = view.pane().map_or(usize::MAX, |pane| {
        pane.read(cx).capture_search_match_count()
    });
    if count != 0 {
        return Err(format!("the find bar counted {count} matches, not zero"));
    }
    Ok(())
}

fn show_terminal_search_invalid_regex(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    let Some(pane) = view.pane().cloned() else {
        return Err("the terminal destination has no pane on screen".to_owned());
    };
    pane.update(cx, |pane, cx| {
        pane.capture_regex_search("([broken", window, cx)
    });
    Ok(())
}

fn terminal_search_invalid_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let invalid = view
        .pane()
        .is_some_and(|pane| pane.read(cx).capture_search_error());
    if !invalid {
        return Err("the find bar is not reporting an invalid regex".to_owned());
    }
    Ok(())
}

fn show_terminal_tools_menu(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    let Some(pane) = view.pane().cloned() else {
        return Err("the terminal destination has no pane on screen".to_owned());
    };
    pane.update(cx, |pane, cx| pane.capture_open_tools_menu(cx));
    Ok(())
}

fn terminal_tools_menu_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let open = view
        .pane()
        .is_some_and(|pane| pane.read(cx).capture_tools_menu_open());
    if !open {
        return Err("the terminal tools menu is not open".to_owned());
    }
    Ok(())
}

/// The overlay boundary fixture in one frame: command blocks open the panel, the
/// viewport is parked in scrollback with new output, and an OSC 8 link is hovered.
fn show_terminal_overlay_busy(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let mut content = capture_blocks_content(false);
    // Even the short boundary window shows dozens of terminal rows; without a long
    // transcript the capture would silently remain at the live bottom instead of
    // photographing the scrolled-back overlay state it names.
    for line in 0..90 {
        content.extend_from_slice(
            format!(
                "build log {line:02}: \x1b]8;;https://ci.example.com/builds/4821\x1b\\open the CI log\x1b]8;;\x1b\\\r\n"
            )
            .as_bytes(),
        );
    }
    let id = add_integrated_session(view, window, cx, &content)?;
    let pane = view
        .pane_of(id)
        .cloned()
        .ok_or_else(|| "the overlay fixture has no terminal".to_owned())?;
    pane.update(cx, |pane, cx| {
        // The fixture is installed before the first viewport measurement. That first
        // resize can grow the screen and pull more than a handful of rows out of
        // history, so park far enough back that the measured pane is still parked.
        pane.capture_scroll_back(40, cx);
        pane.feed_for_test(
            b"new output: deploy finished while you were reading\r\n",
            cx,
        );
        let _ = pane.capture_hover_link(cx);
    });
    let arrived = pane.read(cx).capture_scrolled_back()
        && pane.read(cx).capture_unseen_output()
        && pane.read(cx).capture_link_hovered();
    if !arrived {
        return Err(
            "the fixture is not scrolled back with new output and a hovered link".to_owned(),
        );
    }
    Ok(())
}

fn terminal_overlay_busy_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_block_rows_ready(view, cx, 3)?;
    terminal_scrolled_new_output_ready(view, cx)?;
    terminal_link_ready(view, cx)
}

fn show_terminal_split_vertical(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    let shell = LocalShell::new(SHOT_SPLIT_SHELL, SHOT_SPLIT_SHELL);
    view.capture_split_with_session(
        SplitAxis::TopBottom,
        shell,
        SPLIT_TRANSCRIPT.as_bytes(),
        window,
        cx,
    )
    .ok_or_else(|| "the top-bottom split did not produce a second pane".to_owned())?;
    Ok(())
}

/// Three display-only sessions in one tab - side by side, then stacked - with broadcast
/// input started over them, the picker open or closed (R1).
fn show_broadcast_tab(
    picker: bool,
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    for axis in [SplitAxis::LeftRight, SplitAxis::TopBottom] {
        let shell = LocalShell::new(SHOT_SPLIT_SHELL, SHOT_SPLIT_SHELL);
        view.capture_split_with_session(axis, shell, SPLIT_TRANSCRIPT.as_bytes(), window, cx)
            .ok_or_else(|| format!("the {axis:?} split did not produce a pane"))?;
    }
    view.capture_start_broadcast(picker, window, cx)
}

fn show_terminal_broadcast(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_broadcast_tab(false, view, window, cx)
}

/// The broadcast tab in focus mode, where the pane heads are hidden and each member
/// carries its mark over its corner (R1).
fn show_terminal_broadcast_focus(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_broadcast_tab(false, view, window, cx)?;
    view.capture_enter_focus_mode(window, cx)
}

fn show_terminal_broadcast_picker(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_broadcast_tab(true, view, window, cx)
}

/// Puts one display-only session on screen, titled like a real one.
fn show_terminal(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let shell = LocalShell::new(SHOT_SHELL, SHOT_SHELL);
    let id = view.attach_capture_session(shell, TRANSCRIPT.as_bytes(), Some(window), cx);
    if view.pane_of(id).is_none() {
        return Err("the session was recorded without a terminal".to_owned());
    }
    Ok(())
}

/// Shows the terminal, then opens the saved commands over it.
fn show_snippets(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.open_snippets(false, cx);
    Ok(())
}

/// Opens the command palette over the hosts page.
fn show_palette(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.toggle_palette(window, cx);
    Ok(())
}

/// Type into the ordinary field without activating a result.
fn show_palette_query(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    query: &'static str,
) -> Result<(), String> {
    show_palette(view, window, cx)?;
    view.set_palette_search(query.to_owned(), window, cx);
    Ok(())
}

/// The block the paste confirmation in a capture holds: long enough that the dialog has
/// to scroll it, and made of the commands this project really runs (R17).
const PASTE_BLOCK: &str = "cargo fmt --all -- --check\n\
cargo clippy --workspace --all-targets --all-features -- -D warnings\n\
cargo test --workspace --all-features\n\
git status -sb\n\
git diff --check\n";

/// Shows the terminal, with a paste waiting for its answer as a dialog over it (R17).
#[derive(Clone, Copy)]
enum PasteFixture {
    Text,
    Controls,
    LineByLine,
    Long,
    Group,
    Bracketed,
}

fn show_paste(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    fixture: PasteFixture,
) -> Result<(), String> {
    match fixture {
        PasteFixture::Group => show_terminal_broadcast(view, window, cx)?,
        _ => show_terminal(view, window, cx)?,
    }
    let pane = view
        .pane()
        .ok_or_else(|| "the terminal destination has no pane on screen".to_owned())?
        .clone();
    pane.update(cx, |pane, cx| match fixture {
        PasteFixture::Text | PasteFixture::Group => pane.stage_paste(PASTE_BLOCK, cx),
        PasteFixture::Bracketed => {
            pane.feed_for_test(b"\x1b[?2004h", cx);
            pane.stage_paste(PASTE_BLOCK, cx);
        }
        PasteFixture::Controls => pane.stage_paste("echo preview\x07\npwd\n", cx),
        PasteFixture::Long => {
            let text = (1..=100)
                .map(|line| format!("echo 'Build report · task {line:03}'\n"))
                .collect::<String>();
            pane.stage_paste(&text, cx);
        }
        PasteFixture::LineByLine => {
            let _ = pane.stage_snippet_with_options(
                PASTE_BLOCK,
                true,
                shellune_core::SnippetSendMode::LineByLine,
                350,
                cx,
            );
        }
    });
    Ok(())
}

/// Shows a saved host's connection dialog while the transport is connecting (R17).
fn show_connection(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_connection(&host, cx);
    Ok(())
}

fn show_connection_stage(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    status: impl FnOnce(&HostConfig) -> RemoteStatus,
) -> Result<(), String> {
    show_connection(view, window, cx)?;
    let stage = status(view.remote_state().ok_or("no connection panel")?.host());
    view.capture_remote_stage(stage, cx);
    Ok(())
}

/// Display-only test identity. No private key or login is involved.
fn identity_changed(host: &HostConfig) -> RemoteStatus {
    RemoteStatus::Failed(RemoteFailure::from_server_error(
        host.address(),
        host.port().get(),
        &shellune_ssh::ConnectError::HostKeyChanged {
            stored: shellune_core::sha256_fingerprint(&[7; 32]).expect("fixture fingerprint"),
            presented: example_host_key(),
        },
    ))
}

fn example_host_key() -> shellune_ssh::PresentedKey {
    shellune_ssh::PresentedKey {
        algorithm: "ssh-ed25519".to_owned(),
        fingerprint: shellune_core::sha256_fingerprint(&[17; 32]).expect("fixture fingerprint"),
        public_key: "AAAAC3NzaC1lZDI1NTE5AAAAIK6Lk1FqcnKXBppTRsW38vMVUrRnrLv6rQbxs6aDboAs"
            .to_owned(),
    }
}

/// The local terminal with its find bar open on a query (R5).
fn show_terminal_search(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_search("deploy", window, cx);
    Ok(())
}

fn show_terminal_window_search(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.attach_capture_session(
        LocalShell::new("build-01", "zsh"),
        b"$ release --check\r\n[ok] deploy manifest validated\r\n",
        Some(window),
        cx,
    );
    show_terminal_search(view, window, cx)?;
    let pane = view
        .active_session()
        .and_then(|id| view.pane_of(id))
        .ok_or_else(|| "no terminal to search from".to_owned())?;
    pane.update(cx, |pane, cx| pane.capture_window_search(window, cx));
    Ok(())
}

fn terminal_window_search_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_search_ready(view, cx)?;
    if view
        .active_session()
        .and_then(|id| view.pane_of(id))
        .is_some_and(|pane| pane.read(cx).captured_search_sources() == 2)
    {
        Ok(())
    } else {
        Err("waiting for matches from both terminal tabs".to_owned())
    }
}

/// The local terminal with a selection that starts on the left half of a character and
/// runs over two lines into a line of wide characters (R4, ADR-5).
fn show_terminal_selection(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_select_in_terminal("42 passed", "部署完成", SelectionType::Simple, cx);
    Ok(())
}

fn terminal_selection_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let text = view
        .capture_terminal_selection(cx)
        .ok_or_else(|| "the terminal has no selection".to_owned())?;
    if !text.starts_with("42 passed") || !text.ends_with("部署完成") {
        return Err(format!(
            "the selection is {text:?}, not the two lines from \"42 passed\" to \"部署完成\""
        ));
    }
    Ok(())
}

/// The local terminal with an Alt-drag block selection over four test names (R4, ADR-5).
fn show_terminal_block_selection(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_select_in_terminal("grid", "paste", SelectionType::Block, cx);
    Ok(())
}

fn terminal_block_selection_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let text = view
        .capture_terminal_selection(cx)
        .ok_or_else(|| "the terminal has no selection".to_owned())?;
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    if lines.first() != Some(&"grid:") || lines.last() != Some(&"paste") || lines.len() != 4 {
        return Err(format!(
            "the block selection is {text:?}, not the four columns from \"grid\" to \"paste\""
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Font ligatures (R9)
// ---------------------------------------------------------------------------

/// The faces a ligature shot is drawn in, in the order they are tried.
///
/// The capture does choose a face: it is written as the terminal font preference,
/// the same field a person types it into, before the session is attached. Cascadia
/// Code comes first because Windows 11 and Windows Terminal ship it, and it joins
/// `->`, `!=`, `=>` and `===` through `calt`, the very case the switch has to hold
/// off; JetBrains Mono, which joins them the same way, is taken when Cascadia Code
/// is missing. When the machine has neither, the terminal shots never arrive: the
/// pane falls back to the default face, and a frame in a face without ligatures
/// would show the two states alike and prove nothing, so their readiness refuses it
/// and names the faces to install.
const LIGATURE_FACES: [&str; 2] = ["Cascadia Code", "JetBrains Mono"];

/// What a ligature shot's terminal shows: code with `->`, `!=`, `=>`, `===` and the
/// comparison pairs a ligature face joins, one line mixing Chinese and English around
/// them, and a prompt whose cursor is moved back onto the middle `=` of `===`.
///
/// The bytes are a fixture fed to a display-only pane; no shell ran them.
const LIGATURE_TRANSCRIPT: &str = "\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ cat src/route.rs\r\n\
fn route(code: u16) -> Option<&'static str> {\r\n\
\x20   if code != 0 && code >= 200 && code <= 299 { Some(\"ok\") } else { None }\r\n\
}\r\n\
let verdict = match kind { Kind::Ready => 0, Kind::Busy => 1, _ => 2 };\r\n\
const same = (left === right) || (left !== undefined); // JS 严格相等\r\n\
部署 deploy -> 生产 prod => 完成 done != 失败 fail\r\n\
\x1b[1;36mdeploy@staging\x1b[0m:\x1b[1;34m~/project/release\x1b[0m$ test a === b\x1b[4D";

/// Where the ligature shot's selection starts and ends: on the `>` of `->` and on the
/// `!` of `!=` in the mixed line, so both of its edges cut through a ligature and the
/// `=>` between them is wholly inside it.
const LIGATURE_SELECTION: (&str, &str) = ("> 生产", "done !");

/// Writes the first installed ligature face (the first listed when neither is) and
/// the switch into the terminal preferences, the way the typography card does (R9).
fn use_ligature_face(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    on: bool,
) {
    let installed = window.text_system().all_font_names();
    let face = LIGATURE_FACES
        .into_iter()
        .find(|face| crate::app::terminal::font_family_available(face, &installed))
        .unwrap_or(LIGATURE_FACES[0]);
    view.set_terminal_font_family(Some(face.to_owned()), cx);
    view.set_terminal_ligatures(on, cx);
}

/// A display-only terminal in a ligature face, with ligatures `on` or off, the cursor
/// on the middle of `===` and a selection whose edges cut through two ligatures (R9).
fn show_terminal_ligatures(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    on: bool,
) -> Result<(), String> {
    use_ligature_face(view, window, cx, on);
    add_session(view, window, cx, SHOT_SHELL, LIGATURE_TRANSCRIPT.as_bytes())?;
    let (from, to) = LIGATURE_SELECTION;
    view.capture_select_in_terminal(from, to, SelectionType::Simple, cx);
    Ok(())
}

fn show_terminal_ligatures_on(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal_ligatures(view, window, cx, true)
}

fn show_terminal_ligatures_off(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal_ligatures(view, window, cx, false)
}

/// The face the view would draw a terminal in is a ligature face, with the switch
/// in the wanted state.
fn ligature_preference_is(view: &ShelluneView, on: bool) -> Result<(), String> {
    let config = view.terminal_style_config();
    if config.ligatures != on {
        return Err(format!(
            "the ligature switch is {}, not {}",
            config.ligatures, on
        ));
    }
    match config.font_family.as_deref() {
        Some(face) if LIGATURE_FACES.contains(&face) => Ok(()),
        other => Err(format!(
            "the terminal font is {other:?}, not one of {LIGATURE_FACES:?}"
        )),
    }
}

fn terminal_ligatures_ready(view: &ShelluneView, cx: &App, on: bool) -> Result<(), String> {
    capture_terminal_present(view, cx)?;
    ligature_preference_is(view, on)?;
    let pane = view
        .pane()
        .ok_or_else(|| "the terminal destination has no pane on screen".to_owned())?
        .read(cx);
    let text = pane.visible_text().join("\n");
    for needle in [
        "->",
        "!=",
        "=>",
        "===",
        "!==",
        "部署 deploy",
        "test a === b",
    ] {
        if !text.contains(needle) {
            return Err(format!(
                "the terminal does not show {needle:?}, so its grid did not receive the fixture"
            ));
        }
    }
    let font = pane.resolved_font();
    if font.ligatures != on {
        return Err(format!(
            "the pane draws with ligatures {}, not {on}",
            font.ligatures
        ));
    }
    let (from, to) = LIGATURE_SELECTION;
    let selected = view
        .capture_terminal_selection(cx)
        .ok_or_else(|| "the terminal has no selection".to_owned())?;
    if !selected.starts_with(from) || !selected.ends_with(to) {
        return Err(format!(
            "the selection is {selected:?}, not the stretch from {from:?} to {to:?}"
        ));
    }
    // Last, so every other part of the state is known to have arrived when this is
    // the one refusal: the face the pane resolved after the window checked it
    // against the installed fonts. A missing face draws the default one, which would
    // be photographed under this scenario's name.
    if font.primary_missing || !LIGATURE_FACES.contains(&font.primary.as_str()) {
        return Err(format!(
            "{LIGATURE_FACE_MISSING}: the pane draws in {:?}; install one of \
             {LIGATURE_FACES:?} on the capture machine",
            font.primary
        ));
    }
    Ok(())
}

/// How the terminal ligature shots say their face is not installed here.
pub(crate) const LIGATURE_FACE_MISSING: &str = "no ligature face is installed";

fn terminal_ligatures_on_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ligatures_ready(view, cx, true)
}

fn terminal_ligatures_off_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ligatures_ready(view, cx, false)
}

/// The typography card scrolled to the installed-font pickers, with the live terminal
/// preview pinned above and the decoupled Font Ligatures row on screen in its on state
/// (R9, R12).
fn show_settings_typography_ligatures(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use_ligature_face(view, window, cx, true);
    view.capture_settings_item(Item::FontLigatures, Item::FontLigatures, cx);
    Ok(())
}

fn settings_typography_ligatures_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("terminal", "font-ligatures"))?;
    view.capture_settings_item_visible(Item::FontLigatures)?;
    ligature_preference_is(view, true)
}

/// Terminal settings with the searchable installed-font combobox open beneath the pinned
/// live typography preview (R12).
fn show_settings_terminal_fonts(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_settings_terminal_font_picker(window, cx);
    Ok(())
}

fn settings_terminal_fonts_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("terminal", "font-family"))?;
    view.capture_settings_item_visible(Item::FontFamily)?;
    if !view.capture_settings_terminal_font_picker_open() {
        return Err("the installed terminal font picker is not open".to_owned());
    }
    Ok(())
}

fn terminal_search_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    if !view.capture_search_open(cx) {
        return Err("the find bar is not open with a query".to_owned());
    }
    Ok(())
}

/// The connection dialog after a refused sign-in (R7).
fn show_connection_failed(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_fail_connection(&host, cx);
    Ok(())
}

fn connection_failed_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("connect") {
        return Err("the connection dialog is not on screen".to_owned());
    }
    if !view.capture_connection_failed() {
        return Err("the dialog is not showing a failure".to_owned());
    }
    Ok(())
}

/// The deletion question before a host is removed (R2, R7).
fn show_delete_question(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_ask_delete_first(cx);
    Ok(())
}

fn delete_question_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.capture_delete_question() {
        return Err("the deletion question is not open".to_owned());
    }
    Ok(())
}

/// The empty form a new host starts from, as the dialog draws it (R5).
fn show_new_host(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_new_host(cx);
    Ok(())
}

fn new_host_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.capture_new_host_open() {
        return Err("the new host form is not open".to_owned());
    }
    Ok(())
}

/// How many saved hosts the jump picker shot offers: the book size at which the old
/// wall of buttons filled half the form (R3).
const JUMP_HOSTS: usize = 24;

/// Writes the hosts the jump picker shot chooses from.
fn seed_jump_hosts(root: &Path) -> Result<(), String> {
    write_hosts(root, scale_hosts(JUMP_HOSTS)?)
}

/// The new host form with two jump hosts chosen and the picker open on the rest (R3).
fn show_new_host_jumps(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_new_host_jumps(2, window, cx);
    Ok(())
}

fn new_host_jumps_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.capture_jump_picker_chain() {
        Some(2) => Ok(()),
        Some(other) => Err(format!("the chain holds {other} hops, not 2")),
        None => Err("the new host form with its jump picker is not open".to_owned()),
    }
}

/// The question asked before a session that is copying a file closes (R5, R9).
///
/// The transfer is the one the transfer strip scenario seeds: the queue holds it as a
/// worker's events would, and no byte moves. The close is asked the way the tab's close
/// button asks it, so the shot is the question and nothing was closed.
fn show_close_question(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_running_transfer(view, window, cx)?;
    let id = view
        .active_session()
        .ok_or_else(|| "no session".to_owned())?;
    view.capture_ask_close(id, cx);
    Ok(())
}

fn close_question_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.capture_close_question() {
        return Err("the close question is not open".to_owned());
    }
    Ok(())
}

/// A notification over the terminal, as an action would raise it (R2).
fn show_notification(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_toast(
        theme::Tone::Positive,
        "Host saved",
        Some("web · 10.0.0.5"),
        cx,
    );
    Ok(())
}

fn notification_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_toast_count() == 0 {
        return Err("no notification is on screen".to_owned());
    }
    Ok(())
}

/// Opens the settings page on one of its items, the way the navigation does (R16).
fn show_settings_item(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
    item: Item,
) -> Result<(), String> {
    view.capture_settings_page(item, cx);
    Ok(())
}

/// Opens the host-trust page with fixture accepted identities in the page's
/// in-memory vault: the shot shows the searchable list, not a vault that
/// exists (R7).
fn show_settings_trust(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::HostTrust)?;
    view.capture_trust_entries(3);
    Ok(())
}

const fn trust_preview(
    id: &'static str,
    title: &'static str,
    install: fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>) -> Result<(), String>,
) -> Scenario {
    Scenario {
        id,
        title,
        category: Category::Settings,
        fixture: "Isolated host identities in memory, no server contacted or key persisted",
        evidence: "Shows the effective identity, local differences and the exact scope of a review",
        start: || page(Destination::Settings),
        prepare: nothing,
        install,
        ready: settings_trust_ready,
    }
}

/// Opens the lock page with the biometric protection on: the shot shows the
/// switch, the two modes and the idle setting, and raises no prompt (R3).
fn show_settings_lock(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Lock)?;
    view.capture_lock_engaged();
    Ok(())
}

/// Opens the shortcut page.
fn show_settings_keys(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Shortcuts)
}

/// Opens the shortcut page with a query in its search, so the shot shows the list narrowed
/// by a combination rather than the whole catalogue (R16).
fn show_settings_keys_search(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_keys(view, window, cx)?;
    view.capture_settings_query("ctrl", cx);
    Ok(())
}

/// A saved host's session with the file view open on fixture listings (R2, R6).
///
/// Both columns answer from the fixture, so the shot shows the dual view this build
/// draws and says nothing about a server or about this computer's own disk.
fn show_files(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files_of(view, window, cx, false)
}

/// The Files page of the drawer while a transfer and a tunnel run.
fn show_busy_drawer(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files(view, window, cx)?;
    let id = view.active_session().ok_or("missing file session")?;
    let host = saved_hosts()?.into_iter().next().ok_or("missing host")?;
    view.capture_forwards(&host, true, cx);
    view.capture_transfer_queue(id, false, cx);
    view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Files, cx);
    Ok(())
}

/// The same view on a directory that really is empty (R6).
fn show_empty_files(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files_of(view, window, cx, true)
}

fn show_files_of(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
    empty: bool,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_files(id, empty, cx);
    if !view.files_visible(id) {
        return Err("the file view did not open".to_owned());
    }
    Ok(())
}

/// The file view with the server's column asking where an upload goes (ADR-7).
fn show_files_question(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files(view, window, cx)?;
    let id = view
        .active_session()
        .ok_or_else(|| "no session".to_owned())?;
    view.capture_files_question(id, cx);
    Ok(())
}

/// The file view with two rows of the server's column marked (R14).
fn show_marked_files(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_files_marked(
        id,
        FileSource::Remote,
        &["构建 产物.tar.zst", "部署 记录.log"],
        cx,
    );
    if !view.files_visible(id) {
        return Err("the file view did not open".to_owned());
    }
    Ok(())
}

/// The file view of a session whose server refused the read (R14).
fn show_isolated_failure(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    let id = view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
    view.capture_files_remote_failed(id, cx);
    if !view.files_visible(id) {
        return Err("the file view did not open".to_owned());
    }
    Ok(())
}

/// The file view with a transfer in flight (R6).
fn show_running_transfer(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files(view, window, cx)?;
    let id = view
        .active_session()
        .ok_or_else(|| "no session".to_owned())?;
    view.capture_transfer(id, true, cx);
    Ok(())
}

/// The file view with a transfer that stopped because the connection ended (R6).
fn show_failed_transfer(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files(view, window, cx)?;
    let id = view
        .active_session()
        .ok_or_else(|| "no session".to_owned())?;
    view.capture_transfer(id, false, cx);
    Ok(())
}

/// The forwarding page with no saved rule (R6).
fn show_forwards_empty(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_forwards(&host, false, cx);
    Ok(())
}

/// The forwarding page with all three kinds, one of them listening (R6).
fn show_forwards_running(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_forwards(&host, true, cx);
    Ok(())
}

/// The forwarding page on a new tunnel's form (ADR-7).
fn show_forward_form(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_forward_form(&host, cx);
    Ok(())
}

/// Opens the tunnel form through the first saved host with its host picker unfolded.
fn show_forward_host_picker(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_forward_host_picker(&host, window, cx);
    Ok(())
}

/// Shows several tabs, then lists all of them over the terminal (R17).
fn show_tab_list(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_tabs(view, window, cx)?;
    view.capture_open_tab_list(window, cx);
    Ok(())
}

// ---------------------------------------------------------------------------
// AI, MCP and Runbook fixtures
// ---------------------------------------------------------------------------

fn show_ai_empty(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.open_ai_panel(cx);
    Ok(())
}

/// A display-only integrated terminal holding a failed command, then the AI beside
/// it on an empty conversation, so its empty page suggests from that terminal.
fn show_ai_empty_terminal(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_integrated_session(view, window, cx, &capture_blocks_content(false))?;
    view.open_ai_panel(cx);
    Ok(())
}

fn show_ai_provider(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_ai_provider_editor(cx)
}

/// The Models & connections tab with its providers listed and no editor open.
fn show_ai_providers_list(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::AiProviders)
}

fn show_ai_tool_permissions(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::ToolPermissions)
}

fn show_ai_rules(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::AiRules)
}

fn show_ai_terminal_linkage(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::TerminalLinkage)
}

fn settings_ai_providers_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("workspace", "ai-providers"))
}

fn settings_ai_tool_permissions_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("workspace", "tool-permissions"))
}

fn settings_ai_rules_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("workspace", "ai-rules"))
}

fn settings_ai_terminal_linkage_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("workspace", "terminal-linkage"))
}

fn show_ai_conversation(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_ai_state(crate::app::ai::AiCaptureState::Conversation, window, cx)
}

fn show_ai_scrolled_up(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_ai_state(crate::app::ai::AiCaptureState::ScrolledUp, window, cx)
}

fn show_ai_failure(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_ai_state(crate::app::ai::AiCaptureState::Failure, window, cx)
}

/// The display-only session, then the AI beside it in the side panel.
fn show_ai_side(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_ai_state(crate::app::ai::AiCaptureState::Conversation, window, cx)
}

/// Shows the terminal with Monitor + AI concurrent right dock and bottom drawer at 1080p (R1-R3).
fn show_workbench_terminal_1080p(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Resources, false, cx)?;
    view.capture_ai_state(crate::app::ai::AiCaptureState::Conversation, window, cx)?;
    view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Blocks, cx);
    Ok(())
}

/// Shows the terminal with Quick Host Tree and Monitor side panel at 1536x864 (1080p@125%, R1-R2).
fn show_workbench_terminal_1536(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_workbench_left_mode(crate::app::workbench::WorkbenchLeftMode::Expanded, cx);
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Resources, false, cx)
}

/// Shows the terminal with Quick Host Tree, concurrent Monitor + AI right dock, and bottom drawer at 2560x1440 (R1-R3).
fn show_workbench_terminal_2560(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_workbench_terminal_1080p(view, window, cx)?;
    view.capture_workbench_left_mode(crate::app::workbench::WorkbenchLeftMode::Expanded, cx);
    Ok(())
}

/// Shows the terminal with the Monitor beside it on its Resources tab (ADR-3).
fn show_monitor_side(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Resources, false, cx)
}

/// Shows the same Monitor expanded to the whole window (R8).
fn show_monitor_fullscreen(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Resources, true, cx)
}

/// Shows the expanded Monitor on its Processes tab, with the columns only it has (R8).
fn show_monitor_fullscreen_processes(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Processes, true, cx)
}

/// Shows the terminal with this machine's Monitor on its Processes tab, a row open (ADR-3).
fn show_monitor_local(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_monitor_state(crate::app::monitor::MonitorTab::Processes, false, cx)
}

fn show_mcp_settings(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_mcp_settings(false, cx);
    Ok(())
}

fn show_mcp_error(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_mcp_settings(true, cx);
    Ok(())
}

type CaptureApprovalCall = shellune_mcp::BoxFuture<
    'static,
    Result<shellune_mcp::ApprovalDecision, shellune_mcp::ApprovalError>,
>;
static CAPTURE_APPROVAL_CALL: std::sync::Mutex<Option<CaptureApprovalCall>> =
    std::sync::Mutex::new(None);

/// Constructs the same live pending request the server would send, then freezes only its
/// displayed countdown. The waiting call is held, not answered, and no client exists.
fn show_mcp_approval(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    install_mcp_approval(
        view,
        shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
            session_id: "fixture-terminal-session".to_owned(),
            session_label: "display-only deployment terminal".to_owned(),
            command: "printf 'fixture only: this command is never executed'".to_owned(),
        },
        cx,
    )
}

/// A very long note a client asks to create, unfolded: the details scroll inside the
/// banner and the decision stays in its footer.
fn show_mcp_approval_long(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let body = (1..=120)
        .map(|step| {
            format!("Step {step}: check the nginx configuration, reload the service and record the rollback point.")
        })
        .collect::<Vec<_>>()
        .join("\n");
    install_mcp_approval(
        view,
        shellune_mcp::ApprovalOperation::CreateNote {
            title: "Fixture runbook with a long title that wraps over several lines".to_owned(),
            tags: vec![
                "nginx".to_owned(),
                "rollback".to_owned(),
                "production".to_owned(),
            ],
            scope: "global".to_owned(),
            body,
        },
        cx,
    )
}

/// Constructs the same live pending request the server would send, then freezes only its
/// displayed countdown. The waiting call is held, not answered, and no client exists.
fn install_mcp_approval(
    view: &mut ShelluneView,
    operation: shellune_mcp::ApprovalOperation,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use shellune_mcp::ApprovalGate as _;

    let (gate, mut receiver) = shellune_mcp::approval_channel();
    let gate: &'static shellune_mcp::ChannelApprovalGate = Box::leak(Box::new(gate));
    let mut call = gate.request_approval(shellune_mcp::ApprovalRequest {
        request_id: uuid::Uuid::parse_str("00000000-0000-4000-8000-00000000a001")
            .map_err(|error| format!("the approval fixture id is invalid: {error}"))?,
        caller: shellune_mcp::McpCallerInfo {
            client_name: "fixture-client".to_owned(),
            client_version: Some("1.0.0".to_owned()),
            session_id: "fixture-mcp-session".to_owned(),
        },
        operation,
        timeout_secs: 120,
    });
    let mut poll_cx = std::task::Context::from_waker(std::task::Waker::noop());
    if !call.as_mut().poll(&mut poll_cx).is_pending() {
        return Err("the approval fixture did not remain pending".to_owned());
    }
    let pending = receiver
        .try_recv()
        .ok_or_else(|| "the approval fixture could not be queued".to_owned())?;
    view.capture_mcp_approval(pending, cx);
    let mut slot = match CAPTURE_APPROVAL_CALL.lock() {
        Ok(slot) => slot,
        Err(poisoned) => poisoned.into_inner(),
    };
    *slot = Some(call);
    Ok(())
}

fn show_notes_empty(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::Empty, cx)
}

fn show_notes_browse(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::Browse, cx)
}

/// Leaves editor text fields after the modal's own first-frame focus request has run.
/// The static fixture keeps the editor open but does not depend on which field was focused.
fn defocus_notes_editor_for_capture(view: &ShelluneView, window: &mut Window) {
    let focus = view.root_focus().clone();
    window.on_next_frame(move |window, _cx| {
        window.focus(&focus);
        let focus = focus.clone();
        window.on_next_frame(move |window, _cx| {
            window.focus(&focus);
        });
    });
}

fn show_notes_edit(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::Edit, cx)?;
    defocus_notes_editor_for_capture(view, window);
    Ok(())
}

fn show_notes_dirty(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::Dirty, cx)?;
    defocus_notes_editor_for_capture(view, window);
    Ok(())
}

fn show_notes_long_edit(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::LongEdit, cx)?;
    defocus_notes_editor_for_capture(view, window);
    Ok(())
}

/// The display-only session, then the long note open in the Runbook side panel.
fn show_notes_side_long_edit(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_notes_state(crate::app::notes::NotesCaptureState::SideLongEdit, cx)?;
    defocus_notes_editor_for_capture(view, window);
    Ok(())
}

fn show_notes_dangling(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_notes_state(crate::app::notes::NotesCaptureState::Dangling, cx)
}

// ---------------------------------------------------------------------------
// Readiness
// ---------------------------------------------------------------------------

/// Whether the shell is on `destination` with its section in `state`.
fn on_page(
    view: &ShelluneView,
    destination: Destination,
    state: SectionState,
) -> Result<(), String> {
    if view.workspace().destination() != destination {
        return Err(format!(
            "the shell is on {:?}, not {destination:?}",
            view.workspace().destination()
        ));
    }
    let actual = view.workspace().state(destination);
    if actual != state {
        return Err(format!(
            "the {destination:?} section is {actual:?}, not {state:?}"
        ));
    }
    Ok(())
}

/// Whether the file view is open on the fixture directory, with the entries it holds.
fn files_ready_at(view: &ShelluneView, expected: (&str, usize)) -> Result<(), String> {
    let (open, path, entries) = view
        .capture_files_listing()
        .ok_or_else(|| "no file view is open".to_owned())?;
    if !open {
        return Err("the file view is not open".to_owned());
    }
    if path != expected.0 {
        return Err(format!(
            "the file view shows {path:?}, not {:?}",
            expected.0
        ));
    }
    if entries != expected.1 {
        return Err(format!(
            "the listing holds {entries} entries, not {}",
            expected.1
        ));
    }
    Ok(())
}

fn files_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    files_ready_at(view, ("/home/deploy/项目 发布/2026-11 版本", 4))
}

fn files_question_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    files_ready(view, cx)?;
    if !view.capture_files_question_open() {
        return Err("the file question is not open".to_owned());
    }
    Ok(())
}

fn forward_form_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.capture_forward_form_open() {
        return Err("the tunnel form is not open".to_owned());
    }
    Ok(())
}

fn forward_host_picker_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    forward_form_ready(view, _cx)?;
    if !view.capture_forward_host_picker_open() {
        return Err("the through-host picker is not unfolded".to_owned());
    }
    Ok(())
}

fn empty_files_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    files_ready_at(view, ("/home/deploy/备份/2026-10", 0))
}

fn marked_files_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    files_ready(view, _cx)?;
    let (marked, local) = view
        .capture_files_marks()
        .ok_or_else(|| "no file view is open".to_owned())?;
    if marked != 2 {
        return Err(format!(
            "the shot holds {marked} marked row(s), not the two the fixture marked"
        ));
    }
    if local == 0 {
        return Err("this computer's column is empty, so no batch bar could be shown".to_owned());
    }
    Ok(())
}

fn isolated_failure_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let (failed, local) = view
        .capture_files_isolation()
        .ok_or_else(|| "no file view is open".to_owned())?;
    if !failed {
        return Err("the server's column does not state a failure".to_owned());
    }
    if local == 0 {
        return Err("the failure cleared this computer's column as well".to_owned());
    }
    Ok(())
}

fn running_transfer_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    files_ready(view, _cx)?;
    if view.capture_transfer_count() == 0 {
        return Err("the transfer strip is empty".to_owned());
    }
    match view.capture_transfer_measured() {
        Some((true, true)) => Ok(()),
        other => Err(format!(
            "the running transfer shows no measured speed and time left: {other:?}"
        )),
    }
}

fn failed_transfer_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    files_ready(view, _cx)?;
    if view.capture_transfer_count() == 0 {
        return Err("the transfer strip is empty".to_owned());
    }
    match view.capture_transfer_residue() {
        Some((true, true)) => Ok(()),
        other => Err(format!(
            "the failed transfer names no partial file or checkpoint: {other:?}"
        )),
    }
}

fn forwards_empty_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_forward_counts().0 != 0 {
        return Err("the forwarding page has saved rules".to_owned());
    }
    Ok(())
}

fn forwards_running_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let (rows, listening) = view.capture_forward_counts();
    if rows != 3 || listening != 1 {
        return Err(format!(
            "the forwarding page shows {rows} rules and {listening} listening, not 3 and 1"
        ));
    }
    Ok(())
}

fn home_empty_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Hosts, SectionState::Empty)?;
    if !view.book().hosts().is_empty() {
        return Err(format!(
            "the empty page holds {} saved host(s)",
            view.book().hosts().len()
        ));
    }
    Ok(())
}

fn home_hosts_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Hosts, SectionState::Populated)?;
    let listed = view.book().hosts().len();
    if listed != HOME_HOSTS {
        return Err(format!(
            "the hosts page lists {listed} host(s), not the {HOME_HOSTS} the fixture holds"
        ));
    }
    let recent = view.book().recent_hosts().len();
    if recent != 5 {
        return Err(format!(
            "the book has {recent} recent connection(s), not the five the fixture wrote"
        ));
    }
    let nested = view
        .book()
        .hosts()
        .iter()
        .filter(|host| {
            host.group_path()
                .is_some_and(|path| path.segments().len() > 1)
        })
        .count();
    if nested != 5 {
        return Err(format!(
            "the book has {nested} host(s) in a nested group, not the five the fixture wrote"
        ));
    }
    Ok(())
}

/// The favourites place is on screen, with the three the fixture marked.
fn home_favorites_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    home_hosts_ready(view, cx)?;
    let favorites = view.book().favorite_hosts().len();
    if favorites != 3 {
        return Err(format!(
            "the book has {favorites} favourite(s), not the three the fixture marked"
        ));
    }
    let place = view.capture_host_view_id();
    if place != "hosts.view.favorites" {
        return Err(format!("the list shows {place}, not the favourites"));
    }
    Ok(())
}

fn terminal_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    on_page(view, Destination::LocalShells, SectionState::Populated)?;
    let Some(pane) = view.pane() else {
        return Err("the terminal destination has no pane on screen".to_owned());
    };
    let text = pane.read(cx).visible_text().join("\n");
    for needle in ["deploy@staging", "cargo test", "部署完成"] {
        if !text.contains(needle) {
            return Err(format!(
                "the terminal does not show {needle:?}, so its grid did not receive the fixture"
            ));
        }
    }
    Ok(())
}

/// The host-trust page arrived: its rows really drew.
fn settings_trust_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("security", "host-trust"))?;
    if view.security_trust_count_for_capture() < 3 {
        return Err("the fixture identities are not in the page's list".to_owned());
    }
    Ok(())
}

/// The lock page arrived: the settings really drew it.
fn settings_lock_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("security", "lock"))
}

/// Whether a settings page is on screen, and which one.
fn settings_page_is_on(view: &ShelluneView, wanted: (&str, &str)) -> Result<(), String> {
    if view.workspace().destination() != Destination::Settings {
        return Err("the settings page is not the destination on screen".to_owned());
    }
    let shown = view.settings_page_id();
    if shown != wanted {
        return Err(format!(
            "the settings page shows {}/{}, not {}/{}",
            shown.0, shown.1, wanted.0, wanted.1
        ));
    }
    Ok(())
}

fn settings_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("appearance", "theme"))
}

fn settings_connection_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("connection", "policy"))
}

/// The shortcut page is on screen, with the actions in force listed.
fn settings_keys_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("keys", "keys"))?;
    let listed = view.keymap().matching("", view.workspace().locale()).len();
    if listed == 0 {
        return Err("the shortcut page lists no action".to_owned());
    }
    Ok(())
}

/// The shortcut page is on screen, narrowed to the combinations the query names.
fn settings_keys_search_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    settings_keys_ready(view, cx)?;
    let query = view.keys_query(cx);
    if query.is_empty() {
        return Err("the shortcut search holds no query".to_owned());
    }
    let locale = view.workspace().locale();
    // The page's own list, narrowed by the query it holds, against the whole catalogue.
    let listed = view.settings_key_rows(cx).len();
    let all = view.keymap().matching("", locale).len();
    if listed == 0 || listed >= all {
        return Err(format!(
            "the query {query:?} lists {listed} of {all} actions, so it does not narrow them"
        ));
    }
    Ok(())
}

/// The shortcut page is on screen, saying which two actions share a combination.
fn settings_keys_conflict_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    settings_keys_ready(view, cx)?;
    match view.keymap_problem() {
        Some(Problem::Conflict { .. }) => Ok(()),
        other => Err(format!(
            "the shortcut page reports {other:?} instead of a conflict"
        )),
    }
}

fn hold_startup_settings(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_hold_startup(0, None, cx);
    Ok(())
}

fn hold_startup_hosts(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_hold_startup(1, None, cx);
    Ok(())
}

fn hold_startup_workspace(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_hold_startup(2, None, cx);
    Ok(())
}

fn hold_startup_interface(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_hold_startup(3, None, cx);
    Ok(())
}

fn hold_startup_failed(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let error = shellune_storage::StorageError::Corrupt {
        path: "Shellune/hosts.json".into(),
        reason: "expected value at line 1 column 1".into(),
    };
    view.capture_hold_startup_failure(&error, cx);
    Ok(())
}

fn show_catalog(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_show_catalog(cx);
    Ok(())
}

fn catalog_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.catalog_shown() {
        return Err("the window is not drawing the design catalogue".to_owned());
    }
    Ok(())
}

fn splash_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.starting() {
        return Err("the window is not on its start".to_owned());
    }
    Ok(())
}

fn palette_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.palette_open() {
        return Err("the command palette is not open".to_owned());
    }
    Ok(())
}

fn capture_fill(
    view: &mut ShelluneView,
    many: bool,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let commands = view.snippets().snippets();
    let command = if many {
        commands.last()
    } else {
        commands.first()
    }
    .ok_or_else(|| "no command".to_string())?;
    if command.variables().is_empty() {
        return Err("expected a template".into());
    }
    view.use_snippet(command.id(), true, cx);
    Ok(())
}

fn snippet_fill_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("snippet-fill") {
        return Err("no template fields".into());
    }
    terminal_ready(view, cx)
}

fn snippets_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("snippets") {
        return Err(format!(
            "the open tool is {:?}, not the saved commands",
            view.capture_overlay()
        ));
    }
    terminal_ready(view, cx)
}

fn tabs_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let count = view.workspace().layout().tabs().len();
    if count != 3 {
        return Err(format!(
            "the strip holds {count} tab(s), not the three the fixture opened"
        ));
    }
    let bells = view
        .workspace()
        .sessions()
        .items()
        .iter()
        .filter(|session| view.workspace().session_unread(session.id()).bell)
        .count();
    if bells != 1 {
        return Err(format!(
            "{bells} tab(s) carry a background bell, not the one the fixture rang"
        ));
    }
    Ok(())
}

fn tabs_overflow_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let count = view.workspace().layout().tabs().len();
    if count != OVERFLOW_TABS {
        return Err(format!(
            "the strip holds {count} tab(s), not the {OVERFLOW_TABS} the fixture opened"
        ));
    }
    // The point of the shot is a strip that runs on past both ends; until it has been
    // laid out that way the picture would be of something else.
    match view.capture_tab_strip_ends() {
        (true, true) => Ok(()),
        ends => Err(format!(
            "the strip does not run on past both ends yet: {ends:?}"
        )),
    }
}

fn tabs_program_title_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let titles: Vec<&str> = view
        .workspace()
        .sessions()
        .items()
        .iter()
        .filter_map(|session| view.workspace().program_title(session.id()))
        .collect();
    for wanted in [PROGRAM_TAB_TITLE, REMOTE_PROGRAM_TITLE] {
        if !titles.contains(&wanted) {
            return Err(format!(
                "no tab is titled {wanted:?} by its program yet: {titles:?}"
            ));
        }
    }
    Ok(())
}

fn tabs_connecting_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let connecting = view
        .workspace()
        .sessions()
        .items()
        .iter()
        .filter(|session| matches!(session.state(), SessionState::Connecting))
        .count();
    if connecting != 1 {
        return Err(format!(
            "{connecting} session(s) are connecting, not the one the fixture reconnected"
        ));
    }
    Ok(())
}

fn tabs_notices_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    tabs_connecting_ready(view, cx)?;
    if view.capture_update_stage() != "available" {
        return Err("no release is on offer, so the top row has no update notice".to_owned());
    }
    if !view.capture_sync_marked() {
        return Err("the sync is not marked as failed".to_owned());
    }
    Ok(())
}

fn split_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    on_page(view, Destination::LocalShells, SectionState::Populated)?;
    let panes = view.workspace().layout().leaves().len();
    if panes != 2 {
        return Err(format!(
            "the tab holds {panes} pane(s), not the two the fixture split into"
        ));
    }
    // The pane the shot is about is the one the split just made, and it holds its own
    // text: the two panes have to be told apart by what they show, not only by a frame.
    let Some(pane) = view.pane() else {
        return Err("the split has no pane on screen".to_owned());
    };
    let text = pane.read(cx).visible_text().join("\n");
    if !text.contains("systemctl status shellune") {
        return Err(
            "the active pane does not show its own transcript, so it is not the new pane"
                .to_owned(),
        );
    }
    Ok(())
}

fn broadcast_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::LocalShells, SectionState::Populated)?;
    match view.capture_broadcast() {
        (3, false) => Ok(()),
        (members, picker) => Err(format!(
            "the group holds {members} pane(s) and the picker open is {picker}, not three \
             members with the picker closed"
        )),
    }
}

fn broadcast_focus_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    broadcast_ready(view, cx)?;
    if view.focus_mode() {
        Ok(())
    } else {
        Err("the window is not in focus mode".to_owned())
    }
}

fn broadcast_picker_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.capture_broadcast() {
        (3, true) => Ok(()),
        (members, picker) => Err(format!(
            "the group holds {members} pane(s) and the picker open is {picker}, not three \
             members with the picker open"
        )),
    }
}

fn paste_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    if view.capture_paste_open(cx) {
        Ok(())
    } else {
        Err("the paste confirmation is not open".to_owned())
    }
}

fn quick_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() == Some("quick") {
        Ok(())
    } else {
        Err("the quick connect form is not open".into())
    }
}

fn connection_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() == Some("connect") {
        Ok(())
    } else {
        Err(format!(
            "the open overlay is {:?}, not the connection dialog",
            view.capture_overlay()
        ))
    }
}

fn tab_list_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.tab_list_open() {
        Ok(())
    } else {
        Err("the list of every tab is not open".to_owned())
    }
}

/// Where the failed banner shot has arrived: one session failed with its terminal kept.
fn banner_failed_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let failed = view
        .workspace()
        .sessions()
        .items()
        .iter()
        .filter(|session| {
            matches!(session.state(), SessionState::Failed(_))
                && view.pane_of(session.id()).is_some()
        })
        .count();
    if failed == 1 {
        Ok(())
    } else {
        Err(format!(
            "{failed} session(s) failed with a terminal, not the one the fixture refused"
        ))
    }
}

/// Where a details shot has arrived: the one lost session has its diagnostic open.
fn banner_details_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    disconnected_ready(view, cx)?;
    let open = view
        .open_sessions()
        .into_iter()
        .any(|id| view.diagnostics_open(id));
    if open {
        Ok(())
    } else {
        Err("the diagnostic is not unfolded".to_owned())
    }
}

/// The one saved host's terminal is on screen and connected.
fn ssh_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let connected = view
        .active_session()
        .and_then(|id| view.workspace().session(id))
        .is_some_and(|session| matches!(session.state(), SessionState::Connected));
    if !connected || view.pane().is_none() {
        return Err("no connected terminal of a saved host is on screen".to_owned());
    }
    Ok(())
}

fn disconnected_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let ended = view
        .workspace()
        .sessions()
        .items()
        .iter()
        .filter(|session| matches!(session.state(), SessionState::Disconnected(_)))
        .count();
    if ended != 1 {
        return Err(format!(
            "{ended} session(s) are disconnected, not the one the fixture lost"
        ));
    }
    Ok(())
}
// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Thousands of hosts (R18)
// ---------------------------------------------------------------------------

/// How many hosts the scale fixture holds: the number R18 asks the list to stay usable
/// at.
const SCALE_HOSTS: usize = 5_000;

/// The saved hosts of the scale fixture, derived from their position.
///
/// The identifiers are written rather than generated because the list draws a row from
/// the host's identifier: two runs of one shot have to draw the same list. Names,
/// addresses, users and groups come from the position for the same reason, and the
/// hierarchy is written as a group path rather than as a label with a separator in it.
fn scale_hosts(count: usize) -> Result<Vec<HostConfig>, String> {
    let mut hosts = Vec::with_capacity(count);
    for index in 0..count {
        let number = index + 1;
        let shape = crate::app::hosts::scale_host_shape(index);
        let record = serde_json::json!({
            "id": format!("00000000-0000-4000-8000-{number:012}"),
            "name": shape.name,
            "address": shape.address,
            "port": 22,
            "user": shape.user,
            "group_path": shape.group,
        });
        let host: HostConfig = serde_json::from_value(record).map_err(|error| {
            format!("the scale fixture host {number} is not a valid record: {error}")
        })?;
        hosts.push(host);
    }
    Ok(hosts)
}

/// Writes the scale fixture into the run's own root.
fn seed_scaled_hosts(root: &Path) -> Result<(), String> {
    write_hosts(root, scale_hosts(SCALE_HOSTS)?)
}

/// Writes a book of hosts, as a previous run would have left it.
fn write_hosts(root: &Path, hosts: Vec<HostConfig>) -> Result<(), String> {
    let mut book = shellune_storage::HostBook::new();
    for host in hosts {
        book.apply(&HostEdit::create(host))
            .map_err(|error| format!("the host fixture could not be built: {error}"))?;
    }
    HostStore::at(root)
        .save(&book)
        .map_err(|error| format!("the host fixture could not be written: {error}"))
}

/// A configuration file with eight hosts, three of which need a look.
///
/// The two that jump through an alias the file never defines are what the importer
/// reports as needing review, and the alive directives cover what it does with the
/// keepalive ones (R20): both applied, one interval that switches the probe off, one
/// count without an interval, and a TCPKeepAlive line that is named as not applied.
const IMPORT_CONFIG: &str = "\
Host web-01\n    HostName 192.0.2.11\n    User deploy\n    ServerAliveInterval 20\n    ServerAliveCountMax 4\n\
\n\
Host web-02\n    HostName 192.0.2.12\n    User deploy\n    IdentityFile ~/.ssh/id_ed25519\n    TCPKeepAlive no\n    ServerAliveInterval 60\n\
\n\
Host db-01\n    HostName 198.51.100.21\n    User postgres\n    ServerAliveInterval 0\n\
\n\
Host db-02\n    HostName 198.51.100.22\n    User postgres\n    ServerAliveCountMax 6\n\
\n\
Host edge-01\n    HostName 203.0.113.31\n    User ops\n\
\n\
Host edge-02\n    HostName 203.0.113.32\n    User ops\n\
\n\
Host through-bastion\n    HostName 203.0.113.40\n    User deploy\n    ProxyJump bastion.example.org\n\
\n\
Host through-unknown\n    HostName 203.0.113.41\n    User deploy\n    ProxyJump nowhere.example.org\n";

/// Writes that configuration into the run's own root.
fn seed_import_config(root: &Path) -> Result<(), String> {
    std::fs::write(root.join("config"), IMPORT_CONFIG)
        .map_err(|error| format!("the import fixture could not be written: {error}"))
}

/// Nothing to install: the list is what the fixture produced.
fn show_scale_hosts(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_home_section(crate::app::hosts::HomeSection::All, cx);
    Ok(())
}

/// One group of the sidebar's tree, shown in the list (R4, R18, ADR-3).
fn show_group_tree(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_home_section(
        crate::app::hosts::HomeSection::Group(
            shellune_core::GroupPath::parse("Prod")
                .map_err(|error| format!("the group fixture is not a path: {error}"))?,
        ),
        cx,
    );
    Ok(())
}

/// A selection of the current result, with the scope and the count it covers (R18).
fn show_selection(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    // The shot narrows the list first: the selection then covers a result smaller than
    // the book, which is exactly the difference the scope has to make visible.
    view.capture_group_filter("Prod", cx);
    view.capture_select_hosts(250, cx);
    Ok(())
}

/// The import panel on the fixture configuration (R18).
fn show_import(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_import_local("config", cx);
    Ok(())
}

/// Writes the global connection numbers a previous run would have saved (R20).
///
/// The page is drawn after a real read of this file, so the shot shows what a restart
/// shows rather than a value pushed into the view.
fn seed_connection_defaults(root: &Path) -> Result<(), String> {
    let defaults = shellune_core::ConnectionDefaults::new(60, 5, 45)
        .map_err(|error| format!("the connection fixture is not a valid policy: {error}"))?;
    PreferencesStore::at(root)
        .save(&Preferences {
            connection: Some(defaults),
            ..Default::default()
        })
        .map_err(|error| format!("the connection fixture could not be written: {error}"))
}

/// The connection page, with the numbers in force (R20).
fn show_settings_connection(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Policy)
}

/// A saved host in the editor, with its keepalive choice (R20).
fn show_host_connection(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
    choice: ConnectionChoice,
) -> Result<(), String> {
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.capture_host_connection(&host, choice, cx);
    // The policy section is the last block of the form; a shot that claims to show it
    // has to be scrolled to it (R20).
    view.capture_scroll_host_form_to_bottom();
    Ok(())
}

fn show_host_connection_inherit(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_host_connection(view, window, cx, ConnectionChoice::Inherit)
}

fn show_host_connection_off(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_host_connection(view, window, cx, ConnectionChoice::Off)
}

fn show_host_connection_override(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_host_connection(view, window, cx, ConnectionChoice::Override)
}

/// The connection page is on screen, showing the numbers the preferences file held.
/// The backup a capture imports, written beside the stores of the run.
const BACKUP_FIXTURE: &str = "capture-backup.json";

/// Opens the export dialog over the data category, with the passwords included and one
/// passphrase typed into both fields (R5).
///
/// Nothing is exported: the shot is the dialog before the save dialog would open.
fn show_backup_export(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::ExportBackup)?;
    view.capture_backup_export(cx);
    Ok(())
}

fn backup_export_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.backup_stage() {
        Some("export") => Ok(()),
        other => Err(format!("the export dialog is not open: {other:?}")),
    }
}

/// Writes the saved hosts, and beside them a backup made on a Mac: two of the same
/// hosts (one of them changed), two new ones - one naming a private key that is not on
/// this machine - and one group of its own (R6).
///
/// The document is built and written before the view exists; the preview the shot shows
/// is the real plan of applying it to the hosts on disk. Its time stamp is fixed, so the
/// line that says where the file came from reads the same on every run.
fn seed_backup_import(root: &Path) -> Result<(), String> {
    seed_hosts(root)?;
    let saved = saved_hosts()?;
    let mut book = shellune_storage::HostBook::new();
    let mut hosts: Vec<HostConfig> = saved.into_iter().take(2).collect();
    if let Some(changed) = hosts.get_mut(1) {
        changed.set_startup_command(Some("tmux attach || tmux"));
    }
    let mut mac = HostConfig::new("build-mac", "10.0.8.21", 22, "ci")
        .map_err(|error| format!("the backup fixture host is not valid: {error}"))?;
    mac.set_group(Some("构建"));
    mac.set_auth(Some(shellune_core::AuthMethodKind::KeyFile));
    mac.set_identity_file(Some("/Users/ci/.ssh/id_ed25519_build"));
    let mut runner = HostConfig::new("runner-02", "10.0.8.22", 22, "ci")
        .map_err(|error| format!("the backup fixture host is not valid: {error}"))?;
    runner.set_group(Some("构建"));
    hosts.push(mac);
    hosts.push(runner);
    for host in hosts {
        book.apply(&HostEdit::create(host))
            .map_err(|error| format!("the backup fixture could not be built: {error}"))?;
    }
    let local = shellune_storage::LocalState {
        hosts: book,
        ..shellune_storage::LocalState::default()
    };
    let mut options = shellune_storage::ExportOptions::new(shellune_storage::Platform::Macos);
    options.created_unix = 1_794_816_000;
    options.app_version = env!("CARGO_PKG_VERSION").to_owned();
    shellune_storage::ShelluneData::export_from_vault(&local, &options, None, None)
        .map_err(|error| format!("the backup fixture could not be made: {error}"))?
        .document
        .write_to(&root.join(BACKUP_FIXTURE))
        .map_err(|error| format!("the backup fixture could not be written: {error}"))
}

/// Opens the import preview of the fixture backup over the data category (R6).
fn show_backup_import_preview(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::ImportBackup)?;
    let path = view.capture_data_root().join(BACKUP_FIXTURE);
    view.capture_backup_import(&path, cx);
    Ok(())
}

fn show_backup_replace(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_backup_import_preview(view, window, cx)?;
    view.capture_backup_replace(cx)
}

fn backup_import_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.backup_stage() {
        Some("import.preview") => Ok(()),
        other => Err(format!("the import preview is not open: {other:?}")),
    }
}

/// Writes the saved hosts and sync settings for a server that is never reached: the
/// capture window is offline, so the page is drawn from these files alone (R7, R8).
///
/// `last` is what the state file says the last sync did; its time is fixed, so the
/// status line reads the same on every run.
fn seed_sync_with(root: &Path, last: shellune_sync::LastResult) -> Result<(), String> {
    seed_hosts(root)?;
    let mut config =
        shellune_sync::SyncConfig::new("https://dav.example.com/remote.php/dav/files/me/", "me");
    config.auto = true;
    shellune_sync::SyncConfigStore::at(root)
        .save(&config)
        .map_err(|error| format!("the sync settings could not be written: {error}"))?;
    let state = shellune_sync::SyncState {
        last_result: Some(last),
        last_time_unix: Some(1_794_816_000),
        last_success_unix: Some(1_794_816_000),
        ..shellune_sync::SyncState::default()
    };
    shellune_sync::SyncStateStore::at(root)
        .save(&state)
        .map_err(|error| format!("the sync state could not be written: {error}"))
}

fn seed_sync(root: &Path) -> Result<(), String> {
    seed_sync_with(root, shellune_sync::LastResult::Uploaded)
}

fn seed_sync_conflict(root: &Path) -> Result<(), String> {
    seed_sync_with(root, shellune_sync::LastResult::Conflict)
}

/// Three global triggers, one of them off, in the book the settings page reads.
fn seed_triggers(root: &Path) -> Result<(), String> {
    use shellune_core::{Trigger, TriggerAction, TriggerColor};
    seed_hosts(root)?;
    let mut book = HostStore::at(root)
        .load()
        .map_err(|error| format!("the host fixture could not be read back: {error}"))?;
    let mut triggers = Vec::new();
    for (name, pattern, action) in [
        (
            "Failed units",
            "(?i)failed|error",
            TriggerAction::Highlight {
                color: TriggerColor::Red,
            },
        ),
        (
            "Build finished",
            "Finished .* target",
            TriggerAction::Notify,
        ),
        (
            "Pager",
            "--More--",
            TriggerAction::Send { text: " ".into() },
        ),
    ] {
        triggers.push(
            Trigger::new(name, pattern, action)
                .map_err(|error| format!("the trigger fixture is not valid: {error:?}"))?,
        );
    }
    triggers[2].set_enabled(false);
    book.set_triggers(triggers)
        .map_err(|error| format!("the trigger fixture is not valid: {error:?}"))?;
    HostStore::at(root)
        .save(&book)
        .map(|_| ())
        .map_err(|error| format!("the trigger fixture could not be written: {error}"))
}

fn show_trigger_editor(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_trigger_editor(window, cx);
    Ok(())
}

/// Four finished recordings in the four states a log can end in, the first with text.
fn seed_session_logs(root: &Path) -> Result<(), String> {
    use shellune_storage::session_logs::{LogEntry, LogOutcome, SessionLogs};
    let directory = SessionLogs::default().prepare_directory(root)?;
    let mut entries = Vec::new();
    for (index, (source, target, raw, outcome)) in [
        ("api-02", "deploy@192.0.2.24", false, LogOutcome::Saved),
        (
            "edge-03",
            "ops@198.51.100.7",
            true,
            LogOutcome::Partial(512),
        ),
        ("pwsh", "local shell", false, LogOutcome::Unfinished),
        (
            "stage-01",
            "deploy@198.51.100.31",
            false,
            LogOutcome::Failed,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let path = directory.join(format!("fixture-{index}.log"));
        std::fs::write(&path, SSH_TRANSCRIPT_PLAIN)
            .map_err(|error| format!("the log fixture could not be written: {error}"))?;
        entries.push(LogEntry {
            source: source.to_owned(),
            target: target.to_owned(),
            proxy_host_id: None,
            started_at: 1_794_816_000 - index as u64 * 5_400,
            path,
            raw,
            outcome,
        });
    }
    SessionLogs::update(root, |logs| logs.entries = entries).map(|_| ())
}

/// The recorded output of the log shots: plain lines, as the recorder writes them.
const SSH_TRANSCRIPT_PLAIN: &str = "deploy@api-02:~$ systemctl --failed\n\
      UNIT            LOAD   ACTIVE SUB    DESCRIPTION\n\
    * nginx.service   loaded failed failed A high performance web server\n\
    1 loaded units listed.\n\
    deploy@api-02:~$ sudo systemctl restart nginx\n\
    deploy@api-02:~$ curl -sI localhost | head -1\n\
    HTTP/1.1 200 OK\n\
    deploy@api-02:~$ exit\n";

fn show_session_logs(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.open_session_logs(None, cx);
    Ok(())
}

fn show_session_log_preview(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_session_logs(view, window, cx)?;
    view.capture_session_log_preview(cx);
    Ok(())
}

fn session_logs_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    match view.capture_session_logs() {
        Some(4) => Ok(()),
        shown => Err(format!("the log browser lists {shown:?} logs, not 4")),
    }
}

/// Opens the sync category over saved settings (R7, R8).
fn show_sync_settings(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Sync)?;
    view.capture_sync_settings(cx);
    Ok(())
}

fn sync_settings_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("data", "sync"))
}

/// Opens the conflict question over the sync category, with a fixed report of a Mac's
/// cloud file; nothing is resolved (R10).
fn show_sync_conflict(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Sync)?;
    view.capture_sync_conflict(cx);
    Ok(())
}

fn sync_conflict_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_sync_conflict_open() {
        Ok(())
    } else {
        Err("the sync conflict question is not open".to_owned())
    }
}

/// Opens the update card with a fixed newer release on offer, with its notes (R2). The
/// window has no updater, so nothing is sent and nothing can be downloaded.
fn show_update_available(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Update)?;
    view.capture_update_available(cx);
    Ok(())
}

fn update_available_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("about", "update"))?;
    match view.capture_update_stage() {
        "available" => Ok(()),
        other => Err(format!(
            "the update card is {other}, not offering a release"
        )),
    }
}

/// Two local shells and a saved host are open when the install is asked for: the
/// question counts them (R3). None of them runs a process or a connection.
fn show_update_confirm(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    add_session(view, window, cx, SHOT_SHELL, TRANSCRIPT.as_bytes())?;
    add_session(
        view,
        window,
        cx,
        SHOT_SPLIT_SHELL,
        SPLIT_TRANSCRIPT.as_bytes(),
    )?;
    let host = saved_hosts()?
        .into_iter()
        .next()
        .ok_or_else(|| "the host fixture is empty".to_owned())?;
    view.attach_capture_remote_session(
        &host,
        b"$ uptime\r\n 09:20:11 up 12 days\r\n$ ",
        Some(window),
        cx,
    );
    view.capture_update_confirm(window, cx);
    Ok(())
}

fn update_confirm_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if !view.capture_update_confirm_open() {
        return Err("the question before the install is not open".to_owned());
    }
    match view.capture_update_confirm_lines() {
        0 => Err("the question lists no running session".to_owned()),
        _ => Ok(()),
    }
}

fn settings_connection_custom_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("connection", "policy"))?;
    let defaults = view.connection_defaults();
    let shown = (
        defaults.keepalive_interval_secs(),
        defaults.keepalive_max_misses(),
        defaults.connect_timeout_secs(),
    );
    if shown != (60, 5, 45) {
        return Err(format!(
            "the page shows {shown:?}, not the (60, 5, 45) the file holds"
        ));
    }
    Ok(())
}

/// The host form is open and says one of the three keepalive choices (R20).
fn host_connection_ready_for(view: &ShelluneView, choice: &str) -> Result<(), String> {
    on_page(view, Destination::Hosts, SectionState::Populated)?;
    match view.host_connection_choice() {
        Some(current) if current != choice => Err(format!(
            "the host form says {current}, not the {choice} the shot is about"
        )),
        Some(_) if view.capture_host_form_scrolled() => Ok(()),
        Some(_) => Err("the host form is still at its top; the policy section is below".to_owned()),
        None => Err("the host form is not open".to_owned()),
    }
}

fn host_connection_inherit_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    host_connection_ready_for(view, "inherit")
}

fn host_connection_off_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    host_connection_ready_for(view, "off")
}

fn host_connection_override_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    host_connection_ready_for(view, "override")?;
    // The three numbers end the page, under what Advanced is unfolded to show first.
    if !view.capture_host_form_at_bottom() {
        view.capture_scroll_host_form_to_bottom();
        return Err("the numbers of the override are below the form's edge".to_owned());
    }
    Ok(())
}

/// The list holds five thousand saved hosts and the page shows them.
fn many_hosts_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Hosts, SectionState::Populated)?;
    let listed = view.book().hosts().len();
    if listed != SCALE_HOSTS {
        return Err(format!(
            "the page holds {listed} host(s), not the {SCALE_HOSTS} the fixture wrote"
        ));
    }
    Ok(())
}

/// One group is shown, with the tree open in the sidebar.
fn group_tree_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    many_hosts_ready(view, _cx)?;
    let view_id = view.capture_host_view_id();
    if view_id != "hosts.view.group" {
        return Err(format!("the list is in {view_id}, not one group"));
    }
    let groups = view.capture_group_tree_len();
    if groups < 4 {
        return Err(format!(
            "the tree holds {groups} group(s), so the shot does not show a hierarchy"
        ));
    }
    Ok(())
}

/// The shot holds a selection and says what it covers.
fn selection_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    many_hosts_ready(view, _cx)?;
    let (count, scope) = view.capture_selection();
    if count != 250 {
        return Err(format!("the selection holds {count} host(s), not 250"));
    }
    if scope != "hosts.scope.current" {
        return Err(format!(
            "the selection covers {scope} rather than the current result"
        ));
    }
    Ok(())
}

/// The import panel read the fixture and offers its hosts.
fn import_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    let offered = view
        .capture_import_count()
        .ok_or_else(|| "the import panel holds no preview".to_owned())?;
    if offered != 8 {
        return Err(format!(
            "the preview offers {offered} host(s), not the eight the fixture describes"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Menus (R6)
// ---------------------------------------------------------------------------

/// Where a menu shot asks its menu to open, in the window's logical pixels. The menu
/// itself is kept inside the window by the same rules a right click uses, so the
/// smallest window moves it rather than cutting it.
const MENU_AT: (f32, f32) = (260.0, 120.0);

fn menu_point() -> gpui::Point<gpui::Pixels> {
    gpui::point(gpui::px(MENU_AT.0), gpui::px(MENU_AT.1))
}

/// A saved host's terminal ended the way a lost connection ends, with its tab's menu
/// open, so the menu carries the reconnect entry (R6, R8).
fn show_tab_menu(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_disconnected(view, window, cx)?;
    view.capture_open_tab_menu(
        gpui::point(gpui::px(TAB_MENU_AT.0), gpui::px(TAB_MENU_AT.1)),
        cx,
    )
}

fn tab_menu_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    disconnected_ready(view, cx)?;
    menu_is(view, "tab.menu")
}

/// The hosts page with the first saved host's right-click menu open (R6).
fn show_host_menu(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_open_host_menu(
        gpui::point(gpui::px(HOST_MENU_AT.0), gpui::px(HOST_MENU_AT.1)),
        cx,
    )
}

fn host_menu_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Hosts, SectionState::Populated)?;
    menu_is(view, "host.menu")
}

/// The file view with the right-click menu of one server file open (R6).
fn show_files_menu(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_files(view, window, cx)?;
    let id = view
        .workspace()
        .layout()
        .active_session()
        .ok_or_else(|| "the file view has no session on screen".to_owned())?;
    view.capture_open_files_menu(
        id,
        "构建 产物.tar.zst",
        gpui::point(gpui::px(FILES_MENU_AT.0), gpui::px(FILES_MENU_AT.1)),
        cx,
    );
    Ok(())
}

fn files_menu_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    files_ready(view, cx)?;
    menu_is(view, "files.menu")
}

/// The terminal with its right-click menu open over the grid (R6).
fn show_terminal_menu(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    let pane = view
        .pane()
        .cloned()
        .ok_or_else(|| "the terminal destination has no pane on screen".to_owned())?;
    pane.update(cx, |pane, cx| pane.capture_open_menu(menu_point(), cx));
    Ok(())
}

fn terminal_menu_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let open = view
        .pane()
        .is_some_and(|pane| pane.read(cx).capture_menu_open());
    if !open {
        return Err("the terminal's menu is not open".to_owned());
    }
    Ok(())
}

/// A program's OSC 8 link under a resting pointer: underlined, its target shown (R1).
fn show_terminal_link(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let shell = LocalShell::new(SHOT_SHELL, SHOT_SHELL);
    let content = format!(
        "{TRANSCRIPT}\r\nBuild finished: \x1b]8;;https://ci.example.com/runs/4821\x1b\\run #4821\x1b]8;;\x1b\\ passed\r\n"
    );
    let id = view.attach_capture_session(shell, content.as_bytes(), Some(window), cx);
    let pane = view
        .pane_of(id)
        .cloned()
        .ok_or_else(|| "the session was recorded without a terminal".to_owned())?;
    if !pane.update(cx, |pane, cx| pane.capture_hover_link(cx)) {
        return Err("no OSC 8 link reached the grid".to_owned());
    }
    Ok(())
}

/// A Sixel image a program drew, with its text going on below it (R4).
fn show_terminal_image(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    let shell = LocalShell::new(SHOT_SHELL, SHOT_SHELL);
    // A 160 x 96 gradient in eight bands of colour, the way an encoder writes it.
    let mut content = format!("{TRANSCRIPT}\r\n$ img2sixel chart.png\r\n").into_bytes();
    content.extend_from_slice(b"\x1bP0;1q\"1;1;160;96");
    for band in 0..16u32 {
        let register = band % 8;
        content.extend_from_slice(
            format!(
                "#{register};2;{};{};{}#{register}!160~",
                20 + register * 10,
                40 + register * 7,
                90
            )
            .as_bytes(),
        );
        if band < 15 {
            content.push(b'-');
        }
    }
    content.extend_from_slice(b"\x1b\\$ ");
    let id = view.attach_capture_session(shell, &content, Some(window), cx);
    if view.pane_of(id).is_none() {
        return Err("the session was recorded without a terminal".to_owned());
    }
    Ok(())
}

/// Kitty images a program drew (R10): one placed at the cursor with the prompt
/// below it, and one a program put under a line of text (`z` < 0), which shows
/// through between the letters.
fn show_terminal_kitty_image(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::terminal::kitty_image_command;
    let shell = LocalShell::new(SHOT_SHELL, SHOT_SHELL);
    // A 160 x 96 RGBA picture in eight bands of colour, sent the way `icat` sends a
    // small image: in one command, transmitted and placed at once.
    let (width, height) = (160usize, 96usize);
    let mut pixels = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let band = u8::try_from(row * 8 / height).unwrap_or(7);
        for column in 0..width {
            let shade = u8::try_from(column * 120 / width).unwrap_or(120);
            pixels.extend_from_slice(&[20 + band * 10, 40 + shade, 90 + band * 15, 255]);
        }
    }
    let mut content = format!("{TRANSCRIPT}\r\n$ kitty +kitten icat chart.png\r\n").into_bytes();
    content.extend(kitty_image_command(
        &format!("a=T,f=32,s={width},v={height},i=1,q=2"),
        &pixels,
    ));
    content.extend_from_slice(b"\r\n$ timg -pk banner.png\r\n");
    // A narrow strip, stretched over a row of cells under the text written there.
    let strip: Vec<u8> = (0..32u8).flat_map(|x| [60 + x * 4, 70, 140, 255]).collect();
    content.extend(kitty_image_command(
        "a=T,f=32,s=32,v=1,i=2,c=30,r=1,C=1,z=-1,q=2",
        &strip,
    ));
    content.extend_from_slice(b"  drawn under the text (z < 0)\r\n$ ");
    let id = view.attach_capture_session(shell, &content, Some(window), cx);
    if view.pane_of(id).is_none() {
        return Err("the session was recorded without a terminal".to_owned());
    }
    Ok(())
}

fn terminal_kitty_image_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let images = view
        .pane()
        .map_or(0, |pane| pane.read(cx).capture_image_count());
    if images < 2 {
        return Err(format!(
            "the terminal holds {images} of the two Kitty images"
        ));
    }
    Ok(())
}

fn terminal_image_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    let images = view
        .pane()
        .map_or(0, |pane| pane.read(cx).capture_image_count());
    if images == 0 {
        return Err("the terminal holds no image".to_owned());
    }
    Ok(())
}

fn terminal_link_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    capture_terminal_present(view, cx)?;
    let hovered = view
        .pane()
        .is_some_and(|pane| pane.read(cx).capture_link_hovered());
    if !hovered {
        return Err("the terminal shows no hovered link".to_owned());
    }
    Ok(())
}

/// The hosts page with the header's shell menu open under its control (R6).
fn show_shell_menu(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_shell_menu(cx);
    Ok(())
}

fn shell_menu_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    menu_is(view, "shell.picker")
}

/// Local terminal with its session menu open at the end of the bottom bar.
fn show_session_more(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_session_more(false, window, cx)
}

/// Writes a few recorded commands: succeeded, failed, without a result, by hand and by
/// the assistant, on two hosts and this computer.
fn seed_command_history(root: &Path) -> Result<(), String> {
    use shellune_storage::{CommandHistoryBook, CommandHistoryEntry, CommandHistorySource};
    let now = crate::app::remote::now_unix();
    let mut book = CommandHistoryBook::new();
    for (command, host, source, code, age) in [
        (
            "df -h /var",
            "db-01",
            CommandHistorySource::Manual,
            Some(0),
            3 * 86_400,
        ),
        (
            "git pull --rebase",
            SHOT_SHELL,
            CommandHistorySource::Manual,
            Some(0),
            90_000,
        ),
        (
            "journalctl -u nginx -n 100",
            "web-01",
            CommandHistorySource::Ai,
            None,
            7_200,
        ),
        (
            "systemctl restart nginx",
            "web-01",
            CommandHistorySource::Manual,
            Some(1),
            1_500,
        ),
        ("nginx -t", "web-01", CommandHistorySource::Ai, Some(0), 600),
    ] {
        book.record(
            CommandHistoryEntry::new(command, None, Some(host.to_owned()), source, now - age)
                .with_cwd(Some("/etc/nginx".to_owned()))
                .with_exit_code(code),
        );
    }
    shellune_storage::CommandHistoryStore::at(root)
        .save(&book)
        .map_err(|error| format!("the command history fixture could not be written: {error}"))
}

/// Writes one highlight rule per kind the list tells apart.
fn seed_highlights(root: &Path) -> Result<(), String> {
    use shellune_core::{CustomHighlightRule, HighlightColorSlot, HighlightScope};
    let store = PreferencesStore::at(root);
    let mut preferences = store.load();
    let mut rules = Vec::new();
    for (name, pattern, regex, color) in [
        ("ERROR", "ERROR", false, HighlightColorSlot::Red),
        (
            "Pod crash",
            "OOMKilled|CrashLoop",
            true,
            HighlightColorSlot::Yellow,
        ),
        ("deployed", "deployed", false, HighlightColorSlot::Green),
        ("web-01", "web-01", false, HighlightColorSlot::Cyan),
    ] {
        rules.push(
            CustomHighlightRule::new(name, pattern, regex, color, HighlightScope::Global)
                .map_err(|error| format!("the highlight fixture is not valid: {error}"))?,
        );
    }
    rules[2].enabled = false;
    preferences.custom_highlight_rules = Some(rules);
    store
        .save(&preferences)
        .map_err(|error| format!("the highlight fixture could not be written: {error}"))
}

fn show_command_history(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_command_history(cx);
    Ok(())
}

fn show_highlights(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_highlights(false, cx);
    Ok(())
}

fn show_highlight_editor(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_terminal(view, window, cx)?;
    view.capture_open_highlights(true, cx);
    Ok(())
}

fn dialog_rows_ready(view: &ShelluneView, cx: &App, rows: usize) -> Result<(), String> {
    match view.capture_dialog_rows(cx) {
        Some(shown) if shown == rows => Ok(()),
        shown => Err(format!("the dialog lists {shown:?} rows, not {rows}")),
    }
}

fn session_more_ready(view: &ShelluneView, cx: &App) -> Result<(), String> {
    terminal_ready(view, cx)?;
    if !view.session_more_open() {
        return Err("the session's more menu is not open".to_owned());
    }
    Ok(())
}

/// The Workspace settings: the module switches, the AI providers and the MCP server.
fn show_settings_workspace(
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    show_settings_item(view, window, cx, Item::Modules)
}

fn settings_workspace_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    settings_page_is_on(view, ("workspace", "modules"))
}

fn menu_is(view: &ShelluneView, wanted: &str) -> Result<(), String> {
    match view.capture_menu() {
        Some(open) if open == wanted => Ok(()),
        other => Err(format!("the open menu is {other:?}, not {wanted}")),
    }
}

macro_rules! chat_overlay {
    ($id:literal, $title:literal, $scene:ident, $side:literal) => {
        Scenario {
            id: concat!("ai-", $id),
            title: concat!("AI · ", $title),
            category: Category::Overlay,
            fixture: "isolated chat, notes and host records, optional display-only SSH pane",
            evidence: "the requested menu or decision is open. No request, command or file change",
            start: || {
                page(if $side {
                    Destination::LocalShells
                } else {
                    Destination::Hosts
                })
            },
            prepare: |root| {
                use crate::app::ai::ChatOverlay as Overlay;
                seed_hosts(root)?;
                seed_snippets(root)?;
                seed_notes(root)?;
                seed_ai_history(root)?;
                match Overlay::$scene {
                    Overlay::Regenerate => push_ai_turns(
                        root,
                        &[
                            (
                                AiMessageRole::User,
                                "请检查日志里的连接超时。",
                                1_794_816_070,
                            ),
                            (
                                AiMessageRole::Assistant,
                                "上游网关连接超时，建议先检查最近一次部署。",
                                1_794_816_075,
                            ),
                        ],
                    ),
                    Overlay::Command
                    | Overlay::Danger
                    | Overlay::File
                    | Overlay::Files
                    | Overlay::Sessions => push_ai_turns(
                        root,
                        &[(
                            AiMessageRole::User,
                            "检查最近的错误，配置修改需要我确认。",
                            1_794_816_070,
                        )],
                    ),
                    _ => Ok(()),
                }
            },
            install: |view, window, cx| {
                if $side {
                    use crate::app::ai::ChatOverlay as Overlay;
                    let sessions = if Overlay::$scene == Overlay::Sessions {
                        2
                    } else {
                        1
                    };
                    for host in saved_hosts()?.iter().take(sessions) {
                        view.attach_capture_remote_session(
                            host,
                            TRANSCRIPT.as_bytes(),
                            Some(window),
                            cx,
                        );
                    }
                    if Overlay::$scene == Overlay::MonitorSamples {
                        view.capture_monitor_state(
                            crate::app::monitor::MonitorTab::Ports,
                            false,
                            cx,
                        )?;
                    }
                }
                view.capture_chat_overlay(crate::app::ai::ChatOverlay::$scene, window, cx)
            },
            ready: |view, cx| {
                view.capture_chat_overlay_ready(crate::app::ai::ChatOverlay::$scene, cx)
            },
        }
    };
}

macro_rules! ai_diagnostics {
    ($id:literal, $title:literal, $state:ident, $count:literal) => {
        Scenario {
            id: concat!("ai-diagnostics-", $id),
            title: concat!("AI · ", $title),
            category: Category::Overlay,
            fixture: "static diagnostics, eight calls with one unknown exit status",
            evidence: "checks tool disclosure and composer geometry. No actions, models or connections",
            start: || page(Destination::Hosts),
            prepare: |root| seed_diagnostics(root, true),
            install: |view, window, cx| view.capture_ai_state(crate::app::ai::AiCaptureState::$state, window, cx),
            ready: |view, _| view.capture_ai_state_ready(crate::app::ai::AiCaptureState::$state, false, $count),
        }
    };
}

macro_rules! monitor_list {
    ($id:literal, $label:literal, $tab:ident, $full:literal) => {
        Scenario {
            id: concat!("monitor-", $id),
            title: concat!("监控 · ", $label),
            category: Category::Terminal,
            fixture: "display-only terminal with synthetic telemetry",
            evidence: "checks the one line of controls, the table in its card, and the chosen row's details with the harmful commands apart. No live operations or sampling",
            start: || page(Destination::LocalShells),
            prepare: nothing,
            install: |view, window, cx| {
                show_terminal(view, window, cx)?;
                view.capture_monitor_state(crate::app::monitor::MonitorTab::$tab, $full, cx)
            },
            ready: |view, _| {
                view.capture_monitor_ready(crate::app::monitor::MonitorTab::$tab, $full)
            },
        }
    };
}

macro_rules! external_mcp {
    ($id:literal, $label:literal, $mode:literal) => {
        Scenario {
            id: concat!("mcp-external-", $id),
            title: concat!("外部 MCP · ", $label),
            category: Category::Settings,
            fixture: "offline in-memory server library and simulated tool metadata",
            evidence: "verifies settings presentation only. No process, credentials or connection",
            start: || page(Destination::Settings),
            prepare: nothing,
            install: |view, _, cx| view.capture_external_mcp_settings($mode, cx),
            ready: |view, _| view.capture_external_mcp_ready($mode),
        }
    };
}

use crate::app::view::security::{SecurityAction, SecurityRecord};

fn show_vault(
    view: &mut ShelluneView,
    cx: &mut Context<ShelluneView>,
    keys: usize,
    passwords: usize,
) {
    view.capture_home_section(crate::app::hosts::HomeSection::Vault, cx);
    view.capture_security_records(keys, passwords);
    view.capture_vault_bindings();
}

const fn vault(
    id: &'static str,
    title: &'static str,
    install: fn(&mut ShelluneView, &mut Window, &mut Context<ShelluneView>) -> Result<(), String>,
) -> Scenario {
    Scenario {
        id,
        title,
        category: Category::Home,
        fixture: "in-memory vault metadata and empty secrets in an isolated profile",
        evidence: "shows vault navigation, record details or dialogs without creating a key or saving any passwords",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install,
        ready: |view, _| {
            (view.workspace().destination() == Destination::Hosts)
                .then_some(())
                .ok_or("vault home is hidden".into())
        },
    }
}

fn vault_key(
    view: &mut ShelluneView,
    cx: &mut Context<ShelluneView>,
) -> Result<shellune_core::KeyId, String> {
    show_vault(view, cx, 8, 10);
    match view.security_visible_records(cx).first() {
        Some(SecurityRecord::Key(key)) => Ok(*key),
        _ => Err("missing fixture key".into()),
    }
}

pub(in crate::app) use more::DANGEROUS_COMMAND;
pub(super) use more::{all, preset_of};

/// The scenarios of the regular window, in the order the gallery lists them.
///
/// A later task adds its own entry here (the merged header, the host list, the batch
/// panel); it does not edit the shots of the scenarios already listed.
const SCENARIOS: &[Scenario] = &[
    Scenario {
        id: "home-empty",
        title: "首页 · 没有保存的主机",
        category: Category::Home,
        fixture: "an empty data directory",
        evidence: "shows the empty home page: the sidebar, the toolbar with its one search and the \
                   welcome in the list's place with its other ways to start; says nothing about a \
                   host list with items",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: no_state,
        ready: home_empty_ready,
    },
    Scenario {
        id: "home-hosts",
        title: "首页 · 侧栏、工具条与 24 台主机的列表",
        category: Category::Home,
        fixture: "24 saved hosts in nested groups and without one, five of them with a connection \
                  history stamped relative to the run and three marked as favourites, seeded on \
                  disk before the view starts",
        evidence: "shows the sidebar with its places and the group tree, the toolbar with \
                   title, search, filter, more and new host, and the hosts as cards in columns \
                   with avatar, name, address and time; the history was written, not earned, so \
                   no host was ever connected",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: no_state,
        ready: home_hosts_ready,
    },
    Scenario {
        id: "home-favorites",
        title: "首页 · 侧栏的收藏",
        category: Category::Home,
        fixture: "the same 24 hosts and history, with edge-03, web-01 and lab-07 marked as \
                  favourites in hosts.json and the favourites place chosen",
        evidence: "shows the favourites place chosen in the sidebar, its title and count, and the \
                   filled star on each row; marking and clearing a favourite is proved by the GPUI \
                   tests, not by this frame",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: show_home_favorites,
        ready: home_favorites_ready,
    },
    Scenario {
        id: "home-search-group",
        title: "首页 · 搜索命中分组",
        category: Category::Home,
        fixture: "the same 24 hosts, with prod typed into the search",
        evidence: "shows the count beside the title and the group that found each host on its row",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: |view, _window, cx| {
            view.search_hosts("prod", cx);
            Ok(())
        },
        ready: home_hosts_ready,
    },
    Scenario {
        id: "home-direct",
        title: "首页 · 搜索里输入 user@host",
        category: Category::Home,
        fixture: "the same 24 hosts, with deploy@192.0.2.24 typed into the search; api-02 is saved \
                  at that address",
        evidence: "shows the \"connect to …\" row on top with the Enter key cap and the saved host \
                   the address also finds under it; nothing was opened and no host was dialled",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: show_direct,
        ready: direct_ready,
    },
    Scenario {
        id: "home-collapsed",
        title: "首页 · 宽窗口里收起的侧栏",
        category: Category::Home,
        fixture: "the same 24 hosts on a wide window, with the sidebar folded by its button",
        evidence: "shows the 48-wide rail of icons with the current page marked and the list taking \
                   the room the words gave up; the rail's tooltips are not part of the frame",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: show_home_folded,
        ready: home_folded_ready,
    },
    Scenario {
        id: "hosts-5000",
        title: "主机 · 五千台的可扫描列表",
        category: Category::Home,
        fixture: "five thousand saved hosts in four groups, written to the run's own root before \
                  the view starts",
        evidence: "shows the list this build draws and the filters above it; the list is asked \
                   for the rows it shows, so the shot cannot show how many elements exist. No host \
                   was connected, so no connection state is part of it",
        start: || page(Destination::Hosts),
        prepare: seed_scaled_hosts,
        install: show_scale_hosts,
        ready: many_hosts_ready,
    },
    Scenario {
        id: "hosts-groups",
        title: "主机 · 侧栏分组树与一个分组",
        category: Category::Home,
        fixture: "the same five thousand hosts, grouped Prod/Web, Prod/DB, Prod/Edge and \
                  Staging, with the Prod group chosen in the sidebar",
        evidence: "shows the nested group tree in the sidebar with Prod chosen, the page titled \
                   by the group and its hosts as cards in columns; opening and \
                   closing a group is not part of the shot, and no group was created or moved by it",
        start: || page(Destination::Hosts),
        prepare: seed_scaled_hosts,
        install: show_group_tree,
        ready: group_tree_ready,
    },
    Scenario {
        id: "hosts-selection",
        title: "主机 · 批量选择与范围",
        category: Category::Home,
        fixture: "the same five thousand hosts with 250 of the current result selected",
        evidence: "shows the count and the scope of a selection, its bulk edit, connect and move \
                   actions, which is what a batch target would use; nothing was moved and no \
                   command was prepared",
        start: || page(Destination::Hosts),
        prepare: seed_scaled_hosts,
        install: show_selection,
        ready: selection_ready,
    },
    Scenario {
        id: "hosts-import",
        title: "主机 · 导入结果的可扫描列表",
        category: Category::Home,
        fixture: "a configuration file with eight hosts: two jumping through an alias the file \
                  never defines, one turning keepalive off, one setting only a probe count and one \
                  whose TCPKeepAlive is not applied",
        evidence: "shows the preview, its limits and a row per host with the outcome the importer \
                   produced, including the keepalive it would apply; nothing was saved and no host \
                   was dialled",
        start: || page(Destination::Hosts),
        prepare: seed_import_config,
        install: show_import,
        ready: import_ready,
    },
    Scenario {
        id: "hosts-connection-inherit",
        title: "主机表单 · 继承全局保活",
        category: Category::Home,
        fixture: "six saved hosts, none of them stating its own keepalive; the editor open on the \
                  first",
        evidence: "shows the three-way choice on inherit and the numbers it inherits; nothing was \
                   saved and no connection was made",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_host_connection_inherit,
        ready: host_connection_inherit_ready,
    },
    Scenario {
        id: "hosts-connection-off",
        title: "主机表单 · 关闭这一台的保活",
        category: Category::Home,
        fixture: "the same hosts, with the editor on the off choice",
        evidence: "shows what switching keepalive off for one host means and that the connect \
                   timeout still follows the default; nothing was saved",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_host_connection_off,
        ready: host_connection_off_ready,
    },
    Scenario {
        id: "hosts-connection-override",
        title: "主机表单 · 覆盖保活与超时",
        category: Category::Home,
        fixture: "the same hosts, with the editor on the override choice and the three numbers it \
                  would save",
        evidence: "shows the three numbers, the detection window they add up to and that they apply \
                   to this host alone; no value was typed and nothing was saved",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_host_connection_override,
        ready: host_connection_override_ready,
    },
    Scenario {
        id: "serial-session",
        title: "串口 · 会话与端口错误",
        category: Category::Terminal,
        fixture: "two display-only serial panes: one open on COM3 with a fixed transcript, one that could not open COM7 with a port list holding COM3; no port was opened",
        evidence: "proves what the serial strip, the send habits and the failure card say in these states; proves nothing about a device, a driver, hardware flow control or an unplug, none of which this machine has",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_serial,
        ready: serial_ready,
    },
    Scenario {
        id: "hosts-connections",
        title: "主机 · 桌面与串口记录及其连接动作",
        category: Category::Home,
        fixture: "six saved hosts plus one RDP, one VNC and one serial record, written before the view starts",
        evidence: "saved records share connection, selection and management actions across protocols, and the rows of all of them line up. The fixture never opens a connection",
        start: || page(Destination::Hosts),
        prepare: seed_connections,
        install: no_state,
        ready: connections_listed_ready,
    },
    Scenario {
        id: "home-no-match",
        title: "首页 · 搜索无结果与清除",
        category: Category::Home,
        fixture: "the 24 saved hosts with the phrase no-such-host typed into the search field",
        evidence: "shows the reason, the current condition and the press that drops it over a real narrowed list; proves nothing about a search across a live server list",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: show_no_match,
        ready: no_match_ready,
    },
    Scenario {
        id: "home-no-match-filters",
        title: "主机 · 清除组合筛选",
        category: Category::Home,
        fixture: "Prod sorted by name, with SSH, previously reached and an unmatched search,",
        evidence: "shows the group, sort, individual filters and clear action while no host matches",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: |view, _, cx| view.capture_narrowed_host_group(cx),
        ready: no_match_ready,
    },
    Scenario {
        id: "hosts-read-failed",
        title: "主机 · 读取失败与恢复",
        category: Category::Home,
        fixture: "a hosts file holding text that is not a host book, written before the view starts",
        evidence: "shows the save guard, retry, copy path and disclosure controls for an unreadable host file",
        start: || page(Destination::Hosts),
        prepare: damage_hosts,
        install: no_state,
        ready: hosts_failed_ready,
    },
    Scenario {
        id: "desktop-rdp",
        title: "远程桌面 · RDP 画面与控件",
        category: Category::Desktop,
        fixture: "a display-only RDP surface mounted on a scripted link: four flat regions and a connected state; no server was dialled",
        evidence: "shows the tab, the control strip and the zoom the window draws around a picture; proves \
                   nothing about a real RDP server, its frames, its input or its clipboard",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_rdp,
        ready: desktop_live_ready,
    },
    Scenario {
        id: "desktop-toolbar",
        title: "远程桌面 · 工具栏键盘光标",
        category: Category::Desktop,
        fixture: "a display-only RDP surface one zoom step in, with the floating toolbar under its keyboard \
                  cursor on the numeric zoom readout; no server was dialled",
        evidence: "shows the toolbar's icons, the focus ring the keyboard cursor draws and the numeric zoom \
                   readout in one bar; proves nothing about a real desktop's input path",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_toolbar_cursor,
        ready: desktop_toolbar_cursor_ready,
    },
    Scenario {
        id: "desktop-folded",
        title: "远程桌面 · 工具栏收起",
        category: Category::Desktop,
        fixture: "a display-only RDP surface with its toolbar folded; no server was dialled",
        evidence: "shows the thin handle an idle toolbar leaves over the picture; the folding after a \
                   while and the press that passes through it are proved by tests",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, _window, cx| show_desktop_folded(view, &capture_rdp_record(), cx),
        ready: desktop_folded_ready,
    },
    Scenario {
        id: "desktop-folded-unencrypted",
        title: "远程桌面 · 未加密的 VNC，工具栏收起",
        category: Category::Desktop,
        fixture: "a display-only VNC surface that does not require encryption, its toolbar folded; no \
                  server was dialled",
        evidence: "shows the bar under the session naming the unencrypted connection without a hover",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, _window, cx| show_desktop_folded(view, &capture_vnc_record(), cx),
        ready: desktop_folded_ready,
    },
    Scenario {
        id: "desktop-folded-unencrypted-focus",
        title: "远程桌面 · 未加密的 VNC，专注模式",
        category: Category::Desktop,
        fixture: "the same unencrypted VNC surface in focus mode; no server was dialled",
        evidence: "shows the handle naming the unencrypted connection when no bar is drawn, as in full \
                   screen",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_desktop_folded(view, &capture_vnc_record(), cx)?;
            view.capture_enter_focus_mode(window, cx)
        },
        ready: desktop_folded_ready,
    },
    Scenario {
        id: "desktop-fullscreen-unencrypted",
        title: "远程桌面 · 未加密的 VNC，全屏",
        category: Category::Desktop,
        fixture: "the same unencrypted VNC surface drawn as in full screen; no server was dialled",
        evidence: "shows the handle naming the unencrypted connection in full screen; the hidden \
                   window keeps its size, so the system's own full screen is not part of it",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, _window, cx| {
            show_desktop_folded(view, &capture_vnc_record(), cx)?;
            let id = view.active_session().ok_or("no session")?;
            if let Some(pane) = view.desktop_of(id).cloned() {
                pane.update(cx, |pane, cx| pane.capture_fullscreen(cx));
            }
            Ok(())
        },
        ready: desktop_folded_ready,
    },
    Scenario {
        id: "desktop-split-unencrypted",
        title: "远程桌面 · 分屏时非当前窗格的未加密 VNC",
        category: Category::Desktop,
        fixture: "the same unencrypted VNC surface split with a display-only terminal, which has \
                  the focus; no server was dialled",
        evidence: "shows that the pane without the focus still names its unencrypted connection",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_desktop_folded(view, &capture_vnc_record(), cx)?;
            view.capture_split_with_session(
                SplitAxis::LeftRight,
                LocalShell::new(SHOT_SHELL, SHOT_SHELL),
                TRANSCRIPT.as_bytes(),
                window,
                cx,
            )
            .map(|_| ())
            .ok_or_else(|| "the pane was not split".to_owned())
        },
        ready: |view, _cx| {
            (view.open_sessions().len() == 2)
                .then_some(())
                .ok_or_else(|| "the two panes are not open".to_owned())
        },
    },
    Scenario {
        id: "desktop-vnc-failed",
        title: "远程桌面 · VNC 认证失败",
        category: Category::Desktop,
        fixture: "a display-only VNC surface whose scripted link reports an authentication failure; no server was dialled",
        evidence: "shows the card a refused sign-in leaves and the step it stopped on; proves nothing about a \
                   real VNC server's handshake or security types",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_vnc_failed,
        ready: desktop_failed_ready,
    },
    Scenario {
        id: "desktop-certificate",
        title: "远程桌面 · 证书确认",
        category: Category::Desktop,
        fixture: "a display-only RDP surface whose scripted link asks whether a fixed \
                  certificate is trusted; no server was dialled",
        evidence: "shows the question card a certificate decision is asked in, with the \
                   fingerprint and both answers; proves nothing about a real server's \
                   certificate or the policy that checks it",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_certificate,
        ready: desktop_certificate_ready,
    },
    Scenario {
        id: "desktop-certificate-changed",
        title: "远程桌面 · 证书变更",
        category: Category::Desktop,
        fixture: "a scripted RDP certificate with a different prior fingerprint in memory",
        evidence: "checks the two fingerprint blocks and trust actions without writing a trust decision",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_changed_certificate,
        ready: desktop_certificate_ready,
    },
    Scenario {
        id: "desktop-sign-in",
        title: "远程桌面 · 输入凭据",
        category: Category::Desktop,
        fixture: "a scripted link requesting credentials on a saved RDP record",
        evidence: "checks the empty password field and available decisions without submitting credentials",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_credentials,
        ready: |view, cx| {
            view.open_sessions()
                .into_iter()
                .any(|id| {
                    view.desktop_of(id)
                        .is_some_and(|pane| pane.read(cx).capture_credentials_visible())
                })
                .then_some(())
                .ok_or_else(|| "desktop credentials are missing".to_owned())
        },
    },
    Scenario {
        id: "desktop-send-problem",
        title: "远程桌面 · 输入未送达的提示条",
        category: Category::Desktop,
        fixture: "a live display-only RDP surface with the send warning the pane draws after a send fails; no server was dialled",
        evidence: "shows where the warning sits over a picture and that it does not replace it; proves nothing \
                   about a real input path",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_send_problem,
        ready: desktop_live_ready,
    },
    Scenario {
        id: "desktop-notices",
        title: "远程桌面 · 剪贴板与文件夹映射提示",
        category: Category::Desktop,
        fixture: "a live display-only RDP surface whose scripted link reported a mapped folder that does \
                  not exist and a clipboard the server refused; no server was dialled",
        evidence: "shows the notices over the picture, each said once, and the way to dismiss them; proves \
                   nothing about a real server's clipboard channel or drive redirection",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_desktop_notices,
        ready: desktop_live_ready,
    },
    Scenario {
        id: "terminal-local",
        title: "本地终端 · 会话与标签",
        category: Category::Terminal,
        fixture: "one display-only session fed a fixed transcript; no PTY or shell ran",
        evidence: "shows terminal text, colours, status and pane controls from a display fixture",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal,
        ready: terminal_ready,
    },
    Scenario {
        id: "terminal-ssh",
        title: "SSH 终端 · 安静的底栏",
        category: Category::Terminal,
        fixture: "a saved host's display-only terminal, connected; no server was dialled",
        evidence: "shows the bottom bar at rest: state mark, address and one icon per entry",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_ssh,
        ready: ssh_ready,
    },
    Scenario {
        id: "terminal-ssh-high-usage",
        title: "SSH 终端 · 处理器偏高",
        category: Category::Terminal,
        fixture: "the same terminal with a fixture sample at 96.2% CPU; nothing was measured",
        evidence: "shows the one reading the bottom bar names while it is high",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_ssh_high_usage,
        ready: ssh_ready,
    },
    Scenario {
        id: "terminal-search",
        title: "终端 · 搜索打开",
        category: Category::Terminal,
        fixture: "one display-only session fed a fixed transcript, with the find bar open on a query",
        evidence: "shows the find bar, its query and the match count over the real grid; nothing was \
                   searched on a server",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_search,
        ready: terminal_search_ready,
    },
    Scenario {
        id: "terminal-search-window",
        title: "终端 · 跨标签查找",
        category: Category::Terminal,
        fixture: "two display-only terminal transcripts with matches in both tabs",
        evidence: "shows the scope switch, selected row, source labels and exact highlighted hits",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_window_search,
        ready: terminal_window_search_ready,
    },
    Scenario {
        id: "terminal-blocks",
        title: "终端 · 命令块列表",
        category: Category::Terminal,
        fixture: "one display-only integrated session fed three OSC 133 command blocks: \
                  one passed, one failed and one still running; no shell or command ran",
        evidence: "shows the block panel's rows, status marks, summaries and durations over \
                   the real grid; it proves nothing about shell integration being offered by \
                   a real prompt",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_blocks,
        ready: terminal_blocks_ready,
    },
    Scenario {
        id: "terminal-block-details",
        title: "终端 · 命令块详情与省略输出",
        category: Category::Terminal,
        fixture: "the same display-only integrated session, with the first block's output \
                  longer than scrollback and its details open; no command ran",
        evidence: "shows the details' command, retained-output wording, copy/rerun actions \
                   and the honestly marked omitted output; retention limits are fixture-fed, \
                   not observed from a live build",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_block_details,
        ready: terminal_block_details_ready,
    },
    Scenario {
        id: "terminal-block-failed",
        title: "终端 · 命令失败与排查",
        category: Category::Terminal,
        fixture: "second command ended with a non-zero exit in a display transcript",
        evidence: "shows a failed command, its output and available review actions",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| show_terminal_block_at(1, view, window, cx),
        ready: terminal_blocks_ready,
    },
    Scenario {
        id: "terminal-block-running",
        title: "终端 · 运行中命令",
        category: Category::Terminal,
        fixture: "third command has no completion marker in a display transcript",
        evidence: "shows the disabled actions while a command is still running",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| show_terminal_block_at(2, view, window, cx),
        ready: terminal_blocks_ready,
    },
    Scenario {
        id: "terminal-blocks-empty",
        title: "终端 · 命令块零结果",
        category: Category::Terminal,
        fixture: "the three-block display fixture with a query that no command or output \
                  contains",
        evidence: "shows the zero-result cause and its clear action rather than a blank list; \
                   no shell integration or search service ran",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_blocks_empty,
        ready: terminal_blocks_empty_ready,
    },
    Scenario {
        id: "terminal-scrolled-new-output",
        title: "终端 · 回滚时的新输出",
        category: Category::Terminal,
        fixture: "one display-only session with ninety build lines, parked eighteen lines \
                  above the live bottom when one more line arrives",
        evidence: "shows the return-to-bottom pill with its new-output mark above the grid; \
                   the bytes were fixture-fed, so nothing proves a live shell produced them",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_scrolled_new_output,
        ready: terminal_scrolled_new_output_ready,
    },
    Scenario {
        id: "terminal-search-empty",
        title: "终端 · 搜索零结果",
        category: Category::Terminal,
        fixture: "one display-only terminal transcript with the find bar open on a query \
                  that occurs nowhere in it",
        evidence: "shows the zero-match state in the real find bar; no live scrollback search \
                   or server transcript is part of the shot",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_search_no_match,
        ready: terminal_search_empty_ready,
    },
    Scenario {
        id: "terminal-search-invalid-regex",
        title: "终端 · 无效正则搜索",
        category: Category::Terminal,
        fixture: "one display-only terminal transcript with regex search open on the broken \
                  pattern ([broken",
        evidence: "shows the expression error as a state of the bar, distinct from zero \
                   matches; no regex is evaluated against a live server",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_search_invalid_regex,
        ready: terminal_search_invalid_ready,
    },
    Scenario {
        id: "terminal-tools-menu",
        title: "终端 · 更多工具菜单",
        category: Category::Terminal,
        fixture: "one display-only terminal transcript with the pane's own more-tools menu open",
        evidence: "shows every terminal tool folded into one menu inside the pane; opening it \
                   is fixture state and proves nothing about which item a user would choose",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_tools_menu,
        ready: terminal_tools_menu_ready,
    },
    Scenario {
        id: "terminal-overlay-busy",
        title: "终端 · 浮动控件边界",
        category: Category::Terminal,
        fixture: "one display-only integrated session with blocks, parked scrollback, new \
                  output and a hovered OSC 8 link in one frame",
        evidence: "shows the block panel, return-to-bottom pill and link target arranged by \
                   the shared overlay layout; all bytes and the hover are fixture state",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_overlay_busy,
        ready: terminal_overlay_busy_ready,
    },
    Scenario {
        id: "terminal-overlay-busy-compact",
        title: "终端 · 浮动控件边界 · 90%",
        category: Category::Terminal,
        fixture: "the terminal-overlay-busy fixture drawn at 90% text size",
        evidence: "shows the same floating controls at compact text; it is a layout boundary \
                   shot, not evidence of a user's chosen text size",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_overlay_busy,
        ready: terminal_overlay_busy_ready,
    },
    Scenario {
        id: "terminal-split-vertical",
        title: "终端 · 上下分屏",
        category: Category::Terminal,
        fixture: "one session split top and bottom, the second pane holding a second \
                  display-only session",
        evidence: "proves a vertical split marks and sizes its panes while their terminal \
                   chrome remains inside each pane; no process is behind either transcript",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_split_vertical,
        ready: split_ready,
    },
    Scenario {
        id: "terminal-broadcast",
        title: "终端 · 广播输入",
        category: Category::Terminal,
        fixture: "one tab of three display-only sessions split side by side and stacked, with \
                  broadcast input started over all three",
        evidence: "shows the broadcast marks on the pane heads, the count on the pane with the \
                   keys and the words beside each icon; no process is behind the panes, so \
                   what typing sends is proved by the GPUI tests, not by this shot",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_broadcast,
        ready: broadcast_ready,
    },
    Scenario {
        id: "terminal-broadcast-focus",
        title: "终端 · 广播输入 · 专注模式",
        category: Category::Terminal,
        fixture: "the terminal-broadcast fixture with the window in focus mode",
        evidence: "shows that every member keeps its broadcast mark, and the pane with the \
                   keys its count, over its corner while focus mode hides the pane heads",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_broadcast_focus,
        ready: broadcast_focus_ready,
    },
    Scenario {
        id: "terminal-broadcast-picker",
        title: "终端 · 选择广播窗格",
        category: Category::Terminal,
        fixture: "the terminal-broadcast fixture with its member picker open",
        evidence: "shows selected panes, unavailable targets and confirmation controls",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_broadcast_picker,
        ready: broadcast_picker_ready,
    },
    Scenario {
        id: "terminal-selection",
        title: "终端 · 半格选择",
        category: Category::Terminal,
        fixture: "one display-only session fed a fixed transcript, with a selection laid from the \
                  left half of the \"4\" in \"42 passed\" to the right half of the last wide \
                  character of \"部署完成\"",
        evidence: "shows how a selection is drawn: it takes the character whose left half it \
                   starts on, runs to the end of each line it crosses and covers both columns \
                   of a wide character; the selection is laid by the capture, so the shot proves \
                   nothing about the drag threshold, Shift, the window-wide capture or edge \
                   scrolling, which the GPUI tests cover",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_selection,
        ready: terminal_selection_ready,
    },
    Scenario {
        id: "terminal-selection-block",
        title: "终端 · Alt 块选",
        category: Category::Terminal,
        fixture: "one display-only session fed a fixed transcript, with a block selection laid \
                  from \"grid\" down to \"paste\" in the test list",
        evidence: "shows a block selection as the rectangle Alt/Option+drag keeps: the same \
                   columns on every line; laid by the capture, so the modifier itself is not \
                   part of it",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_block_selection,
        ready: terminal_block_selection_ready,
    },
    Scenario {
        id: "terminal-ligatures-on",
        title: "终端 · 字体连字开启",
        category: Category::Terminal,
        fixture: "one display-only session fed code with ->, !=, =>, === and a Chinese and \
                  English line, drawn in Cascadia Code (JetBrains Mono when it is missing) \
                  with ligatures on, the cursor on the middle = of === and a selection from \
                  the > of -> to the ! of !=",
        evidence: "shows how this machine's shaper joins the pairs when ligatures are on, \
                   and that the cursor's cell and the selection's edges break a ligature \
                   instead of being drawn across one; the face is the one installed here, \
                   so another machine's shaper or font version may draw other glyphs",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_ligatures_on,
        ready: terminal_ligatures_on_ready,
    },
    Scenario {
        id: "terminal-ligatures-off",
        title: "终端 · 字体连字关闭",
        category: Category::Terminal,
        fixture: "the terminal-ligatures-on fixture, face, cursor and selection with \
                  ligatures off",
        evidence: "shows the same pairs drawn one character per cell in a face whose \
                   defaults would join them, which is what writing liga, clig and calt \
                   off is for; it proves nothing about faces other than the one drawn",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_ligatures_off,
        ready: terminal_ligatures_off_ready,
    },
    Scenario {
        id: "connect-failed",
        title: "连接 · 认证失败",
        category: Category::Overlay,
        fixture: "a saved host whose connection dialog reports a refused sign-in; nothing was dialled",
        evidence: "shows the failure, its reason and the way back; no transport, DNS lookup or \
                   authentication is part of it",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_connection_failed,
        ready: connection_failed_ready,
    },
    Scenario {
        id: "confirm-delete-host",
        title: "确认 · 删除主机",
        category: Category::Home,
        fixture: "six saved hosts and the question shown before one of them is removed",
        evidence: "shows the destructive question, the host it names and the way out; nothing was \
                   deleted and no connection was made",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_delete_question,
        ready: delete_question_ready,
    },
    Scenario {
        id: "confirm-delete-selection",
        title: "确认 · 核对批量删除的连接",
        category: Category::Home,
        fixture: "250 selected entries in a group of the five thousand saved host sample",
        evidence: "the full selection can be reviewed before deletion. The fixture is not changed",
        start: || page(Destination::Hosts),
        prepare: seed_scaled_hosts,
        install: |view, window, cx| {
            show_selection(view, window, cx)?;
            view.ask_batch_delete_hosts(cx);
            Ok(())
        },
        ready: |view, cx| {
            selection_ready(view, cx)?;
            view.question_open()
                .then_some(())
                .ok_or_else(|| "no deletion review".to_owned())
        },
    },
    Scenario {
        id: "host-new",
        title: "对话框 · 新建主机",
        category: Category::Overlay,
        fixture: "six saved hosts and the empty form a new host starts from",
        evidence: "shows the shared dialog: header, scrolling form and the footer's action order; \
                   nothing was saved and no connection was made",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_new_host,
        ready: new_host_ready,
    },
    Scenario {
        id: "host-auth-password",
        title: "新建 SSH 主机 · 密码认证",
        category: Category::Overlay,
        fixture: "empty SSH form on the password tab, without credentials",
        evidence: "shows the password and storage choices without reading or saving a password",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, _, cx| {
            view.capture_host_auth_editor(shellune_core::AuthMethodKind::Password, cx);
            Ok(())
        },
        ready: new_host_ready,
    },
    Scenario {
        id: "host-auth-key",
        title: "新建 SSH 主机 · 本地密钥",
        category: Category::Overlay,
        fixture: "empty SSH form on the local key tab",
        evidence: "shows the key file controls without opening a file chooser or reading a key",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, _, cx| {
            view.capture_host_auth_editor(shellune_core::AuthMethodKind::KeyFile, cx);
            Ok(())
        },
        ready: new_host_ready,
    },
    Scenario {
        id: "host-new-jumps",
        title: "对话框 · 新建主机 · 跳板主机选择",
        category: Category::Overlay,
        fixture: "twenty-four saved hosts; the empty form for a new host with its advanced section \
                  open, two of them chosen as jump hosts and the picker open",
        evidence: "shows the ordered jump cards, the add button and the searchable picker with a \
                   bounded, scrolling list above the ProxyCommand field; nothing was saved and no \
                   connection was made",
        start: || page(Destination::Hosts),
        prepare: seed_jump_hosts,
        install: show_new_host_jumps,
        ready: new_host_jumps_ready,
    },
    Scenario {
        id: "connection-rdp-edit",
        title: "对话框 · 编辑 RDP 连接 · 剪贴板与映射文件夹",
        category: Category::Overlay,
        fixture: "one saved RDP connection that maps a local folder and one saved VNC connection, \
                  written before the view starts; the RDP connection's form is open",
        evidence: "shows the clipboard switch, the mapped-folder field with its browse button and its \
                   note in the RDP form; nothing was saved, dialled or mapped",
        start: || page(Destination::Hosts),
        prepare: seed_sharing_connections,
        install: show_rdp_editor,
        ready: rdp_editor_ready,
    },
    Scenario {
        id: "connection-vnc-edit",
        title: "对话框 · 编辑 VNC 连接 · 剪贴板开关",
        category: Category::Overlay,
        fixture: "one saved RDP connection and one saved VNC connection with its clipboard turned off, \
                  written before the view starts; the VNC connection's form is open",
        evidence: "shows the clipboard switch, off, in the VNC form and that the form has no folder \
                   field; nothing was saved or dialled",
        start: || page(Destination::Hosts),
        prepare: seed_sharing_connections,
        install: show_vnc_editor,
        ready: vnc_editor_ready,
    },
    Scenario {
        id: "close-question",
        title: "对话框 · 关闭前询问",
        category: Category::Overlay,
        fixture: "a remote session with one transfer the queue holds, and its tab's close asked for",
        evidence: "shows the question, the task it would stop and the way out; nothing was closed, \
                   cancelled or transferred",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_close_question,
        ready: close_question_ready,
    },
    Scenario {
        id: "app-close-review",
        title: "关闭窗口 · 未保存笔记、文件传输和转发",
        category: Category::Overlay,
        fixture: "a draft note, a simulated upload and a listening rule with no bound socket",
        evidence: "shows the affected work before closing a window. Nothing was discarded or stopped",
        start: || page(Destination::LocalShells),
        prepare: |root| {
            seed_hosts(root)?;
            seed_notes(root)
        },
        install: |view, window, cx| {
            show_running_transfer(view, window, cx)?;
            show_forwards_running(view, window, cx)?;
            show_notes_dirty(view, window, cx)?;
            // Exercise the real close guard, even where the last window normally hides.
            if view.on_window_should_close(Platform::Windows, cx) {
                return Err("the window did not protect its active work".to_owned());
            }
            Ok(())
        },
        ready: |view, _| {
            view.capture_close_review_ready()
                .then_some(())
                .ok_or_else(|| {
                    "the window review needs a draft, an upload and a listening rule".to_owned()
                })
        },
    },
    Scenario {
        id: "notification",
        title: "通知 · 保存成功",
        category: Category::Overlay,
        fixture: "the local terminal with one saved notification over it",
        evidence: "shows the notification stack and its wording; nothing was saved by the shot",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_notification,
        ready: notification_ready,
    },
    Scenario {
        id: "terminal-tabs",
        title: "终端 · 浏览器式标签与后台提醒",
        category: Category::Terminal,
        fixture: "two display-only shells and one saved host's terminal, the second tab \
                  carrying a background bell",
        evidence: "proves the strip of pills: the current tab is raised in the head's middle, \
                   each tab is a state dot, an icon, a cut title and a close button, and \
                   another tab's bell is marked while it is not the one on screen; no shell, \
                   SSH session or bell from a real program is part of it",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tabs,
        ready: tabs_ready,
    },
    Scenario {
        id: "tabs-overflow",
        title: "终端 · 标签溢出横向滚动",
        category: Category::Terminal,
        fixture: "fourteen display-only shells in one strip, a tab in the middle current, \
                  one of them with a long name",
        evidence: "proves a strip with more tabs than room scrolls instead of clipping: both ends \
                   fade and carry a scroll button, the current tab is in view, and the window \
                   buttons keep their place; no shell is running behind any tab",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_tabs_overflow,
        ready: tabs_overflow_ready,
    },
    Scenario {
        id: "tabs-program-title",
        title: "终端 · 程序设置的标签标题",
        category: Category::Terminal,
        fixture: "two display-only shells and one saved host's terminal; the current shell's \
                  program titled its window with OSC 0 and the remote program with OSC 2",
        evidence: "proves a tab shows the title its program set (OSC 0/2) in place of the \
                   automatic name, a tab without one keeps its own name, and the window is \
                   named after the current tab; no shell or SSH session is running behind it",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tabs_program_title,
        ready: tabs_program_title_ready,
    },
    Scenario {
        id: "tabs-connecting",
        title: "终端 · 标签连接中与长标题",
        category: Category::Terminal,
        fixture: "a display-only shell with a long name and a saved host's tab put back into \
                  connecting, the way a reconnect starts",
        evidence: "shows a connecting tab, its status indicator and a long title with reduced motion",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tabs_connecting,
        ready: tabs_connecting_ready,
    },
    Scenario {
        id: "tabs-notices",
        title: "终端 · 标题栏提示与当前标签",
        category: Category::Terminal,
        fixture: "the tabs-connecting fixture with a fixed newer release on offer and the \
                  last sync marked as failed; the window has no updater and is offline",
        evidence: "shows the active tab and notification controls together",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tabs_notices,
        ready: tabs_notices_ready,
    },
    Scenario {
        id: "terminal-split",
        title: "终端 · 左右分屏",
        category: Category::Terminal,
        fixture: "one session split left and right, the second pane holding a second \
                  display-only session",
        evidence: "proves a split marks its panes and its active pane without repeating the \
                   session, and that a pane of its own keeps search and its menu, with \
                   every terminal tool in that menu, inside the pane; the second pane has \
                   no process behind it",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_split,
        ready: split_ready,
    },
    Scenario {
        id: "terminal-disconnected",
        title: "终端 · 连接断开横幅",
        category: Category::Terminal,
        fixture: "a saved host's display-only terminal, ended the way a lost connection ends",
        evidence: "shows the session banner, its details or actions, and the terminal grid",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_disconnected,
        ready: disconnected_ready,
    },
    Scenario {
        id: "terminal-banner-failed",
        title: "终端 · 失败横幅（已有内容）",
        category: Category::Terminal,
        fixture: "a saved host's display-only terminal put back into connecting the way a \
                  reconnect starts, then refused with a timeout",
        evidence: "proves a failure after the terminal had shown output is a banner above \
                   the kept screen with its Reconnect, details and close; nothing was dialled",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_banner_failed,
        ready: banner_failed_ready,
    },
    Scenario {
        id: "terminal-banner-details",
        title: "终端 · 横幅展开诊断",
        category: Category::Terminal,
        fixture: "the terminal-disconnected fixture with the banner's details unfolded",
        evidence: "shows expanded diagnostic text and its copy action in the terminal pane",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_banner_details,
        ready: banner_details_ready,
    },
    Scenario {
        id: "terminal-banner-long",
        title: "终端 · 横幅长诊断",
        category: Category::Terminal,
        fixture: "a saved host's display-only terminal ended with a fixed six-line reason \
                  that quotes a hop, an error and a long path, its details unfolded",
        evidence: "shows how the terminal banner arranges long diagnostic text",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_banner_long,
        ready: banner_details_ready,
    },
    Scenario {
        id: "files-dual",
        title: "文件 · 远程目录与来源切换",
        category: Category::Terminal,
        fixture: "both file sources answered from fixture listings; nothing was read from disk or a server",
        evidence: "shows a remote folder in a dock beside the terminal with the file source controls",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_files,
        ready: files_ready,
    },
    Scenario {
        id: "files-question",
        title: "文件 · 栏内的上传问题",
        category: Category::Terminal,
        fixture: "both columns answered from fixture listings, with the server's column \
                  asking where an upload goes",
        evidence: "shows the inline form a file question is drawn in, its fields, its \
                   protocol switch and its answers, in the column it is about; nothing \
                   was uploaded and no server answered",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_files_question,
        ready: files_question_ready,
    },
    Scenario {
        id: "files-download",
        title: "文件 · 下载路径与目标确认",
        category: Category::Terminal,
        fixture: "scripted directory and server replies in an isolated session",
        evidence: "shows the open form only. No operations or transfers were submitted.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view
                .active_session()
                .ok_or_else(|| "no session".to_owned())?;
            view.capture_download_question(id, Some("发布 说明.md"), cx);
            Ok(())
        },
        ready: files_question_ready,
    },
    Scenario {
        id: "files-delete",
        title: "文件 · 批量删除确认",
        category: Category::Terminal,
        fixture: "scripted directory and server replies in an isolated session",
        evidence: "shows the open form only. No operations or transfers were submitted.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view
                .active_session()
                .ok_or_else(|| "no session".to_owned())?;
            view.capture_files_delete_question(id, cx);
            Ok(())
        },
        ready: files_question_ready,
    },
    Scenario {
        id: "files-scp",
        title: "文件 · 无 SFTP 时的手动下载",
        category: Category::Terminal,
        fixture: "scripted directory and server replies in an isolated session",
        evidence: "shows the open form only. No operations or transfers were submitted.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_isolated_failure(view, window, cx)?;
            let id = view
                .active_session()
                .ok_or_else(|| "no session".to_owned())?;
            view.capture_download_question(id, None, cx);
            Ok(())
        },
        ready: |view, cx| {
            isolated_failure_ready(view, cx)?;
            view.capture_files_question_open()
                .then_some(())
                .ok_or_else(|| "missing download question".to_string())
        },
    },
    Scenario {
        id: "files-marked",
        title: "文件 · 多选与批量动作",
        category: Category::Terminal,
        fixture: "both columns answered from fixture listings, with two rows of the server's \
                  column marked by the build itself",
        evidence: "shows the marks, the batch bar and what each action covers; nothing was \
                   transferred or deleted, and no server answered",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_marked_files,
        ready: marked_files_ready,
    },
    Scenario {
        id: "files-server-failed",
        title: "文件 · 远端失败只影响远端",
        category: Category::Terminal,
        fixture: "the server's column answered with a refusal and this computer's column with \
                  a listing, both from fixtures",
        evidence: "shows the reason and the recovery entries of the server's column beside \
                   this computer's unchanged list; no permission or disconnection was real",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_isolated_failure,
        ready: isolated_failure_ready,
    },
    Scenario {
        id: "files-split",
        title: "文件 · 同屏终端与文件",
        category: Category::Terminal,
        fixture: "a window wide enough to dock both, with the terminal's transcript and both \
                  fixture listings",
        evidence: "shows the terminal and the file view in one row, which is what a wide \
                   window draws; the transcript is a fixture, not a live shell",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_files,
        ready: files_ready,
    },
    Scenario {
        id: "files-empty",
        title: "文件 · 空目录",
        category: Category::Terminal,
        fixture: "a remote directory with no entries, answered from a fixture",
        evidence: "shows what an empty directory says and the actions still offered beside it; nothing \
                   was listed on a server",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_empty_files,
        ready: empty_files_ready,
    },
    Scenario {
        id: "files-filter",
        title: "文件 · 筛选与暂停跟随",
        category: Category::Terminal,
        fixture: "one simulated remote session answered from fixture listings, with a filter typed by the build",
        evidence: "shows an active filter, its count and the paused follow switch; no server was read",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view.active_session().ok_or("missing file session")?;
            view.capture_files_filter(id, "部署", cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "files-shared-dock",
        title: "文件 · 与 AI 共用停靠列",
        category: Category::Terminal,
        fixture: "one simulated remote session answered from fixture listings beside an idle AI panel",
        evidence: "shows the dock's tools inside the file toolbar; no server or model was contacted",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            view.capture_files_shared_dock(cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "files-drawer",
        title: "文件 · 底部目录",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Files, cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "drawer-tabs-busy",
        title: "工作区 · 抽屉页签带进行中的传输与转发",
        category: Category::Terminal,
        fixture: "one simulated remote session, a mixed queue of file transfers and two running \
                  tunnels",
        evidence: "shows the page names with their counts beside the commands of the Files page; \
                   nothing was sent and no port was bound",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_busy_drawer,
        ready: |view, _cx| {
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "drawer-tabs-busy-dock",
        title: "工作区 · 停靠面板旁的抽屉页签",
        category: Category::Terminal,
        fixture: "the drawer-tabs-busy fixture with an idle AI panel beside the terminal",
        evidence: "shows the narrow drawer's page icons with their counts beside the commands of \
                   the Files page; nothing was sent and no port was bound",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_busy_drawer(view, window, cx)?;
            view.open_ai_panel(cx);
            Ok(())
        },
        ready: |view, _cx| {
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "files-drawer-transfers",
        title: "文件 · 双栏目录与会话传输",
        category: Category::Terminal,
        fixture: "one simulated remote session and a mixed queue of file transfers",
        evidence: "shows browsing during a transfer without accessing a server or sending files",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view.active_session().ok_or("missing file session")?;
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Files, cx);
            view.capture_transfer_queue(id, false, cx);
            Ok(())
        },
        ready: |view, cx| {
            files_ready(view, cx)?;
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "files-drawer-upload",
        title: "文件 · 底部上传",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view.active_session().ok_or("missing file session")?;
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Files, cx);
            view.capture_files_question(id, cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "transfers-conflict",
        title: "传输 · 同名文件",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view.active_session().ok_or("missing file session")?;
            view.capture_transfer_queue(id, true, cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "transfers-center",
        title: "传输 · 底部队列",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            let host = saved_hosts()?.into_iter().next().ok_or("missing host")?;
            let id =
                view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
            view.capture_transfer_queue(id, false, cx);
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Transfers, cx);
            Ok(())
        },
        ready: |view, _cx| {
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "transfers-center-details",
        title: "传输 · 任务详情",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            let host = saved_hosts()?.into_iter().next().ok_or("missing host")?;
            let id =
                view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
            view.capture_transfer_queue(id, false, cx);
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Transfers, cx);
            if !view.capture_failed_transfer_details(id, window, cx) {
                return Err("failed transfer details did not open".into());
            }
            Ok(())
        },
        ready: |view, _cx| {
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "transfers-center-conflict",
        title: "传输 · 底部冲突处理",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the rendered workspace without accessing a server or transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            let host = saved_hosts()?.into_iter().next().ok_or("missing host")?;
            let id =
                view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
            view.capture_transfer_queue(id, true, cx);
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Transfers, cx);
            Ok(())
        },
        ready: |view, _cx| {
            (view.capture_transfer_count() == 27)
                .then_some(())
                .ok_or("missing conflict".into())
        },
    },
    Scenario {
        id: "transfers-filter",
        title: "传输 · 筛选菜单",
        category: Category::Terminal,
        fixture: "one simulated remote session with in-memory file or transfer events",
        evidence: "shows the filter menu over the queue without transferring any bytes",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            let host = saved_hosts()?.into_iter().next().ok_or("missing host")?;
            let id =
                view.attach_capture_remote_session(&host, TRANSCRIPT.as_bytes(), Some(window), cx);
            view.capture_transfer_queue(id, false, cx);
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Transfers, cx);
            view.capture_drawer_filter(window, cx);
            Ok(())
        },
        ready: |view, _cx| {
            (view.capture_transfer_count() == 26)
                .then_some(())
                .ok_or("missing transfers".into())
        },
    },
    Scenario {
        id: "transfers-running",
        title: "传输 · 进行中与速率",
        category: Category::Overlay,
        fixture: "one transfer in the strip, started and progressed through the queue's own events",
        evidence: "shows the share, the measured speed and the time left of a task this build holds; \
                   no byte was moved and no connection took part",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_running_transfer,
        ready: running_transfer_ready,
    },
    Scenario {
        id: "transfers-failed",
        title: "传输 · 失败与重试",
        category: Category::Overlay,
        fixture: "one transfer failed the way a lost connection stops it: it left a partial file",
        evidence: "shows the reason, the partial file and the retry actions of a task the queue really \
                   holds; no transfer was attempted",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_failed_transfer,
        ready: failed_transfer_ready,
    },
    Scenario {
        id: "transfers-failed-details",
        title: "传输 · 失败任务详情",
        category: Category::Overlay,
        fixture: "one disconnected transfer with a saved checkpoint and full paths",
        evidence: "shows the expanded failed task in the session strip",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_failed_transfer(view, window, cx)?;
            let id = view.active_session().ok_or("missing transfer session")?;
            if view.capture_failed_transfer_details(id, window, cx) {
                Ok(())
            } else {
                Err("failed transfer details did not open".into())
            }
        },
        ready: failed_transfer_ready,
    },
    Scenario {
        id: "forwards-empty",
        title: "转发 · 尚未保存规则",
        category: Category::Overlay,
        fixture: "one saved host and an empty rule book",
        evidence: "shows the empty forwarding page and how a tunnel is created; nothing was bound or \
                   dialled",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_forwards_empty,
        ready: forwards_empty_ready,
    },
    Scenario {
        id: "forwards-running",
        title: "转发 · 三种类型与运行状态",
        category: Category::Overlay,
        fixture: "three saved rules - local, remote and SOCKS - with the first marked as listening",
        evidence: "shows the kind, the host each rule goes through, which side each endpoint is on and \
                   the state of every row; no socket was bound and no connection exists",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_forwards_running,
        ready: forwards_running_ready,
    },
    Scenario {
        id: "forwards-list",
        title: "转发 · 多主机规则列表",
        category: Category::Overlay,
        fixture: "local, remote and dynamic forwarding rules from six simulated hosts",
        evidence: "shows the rendered rule list or confirmation without binding, connecting or deleting",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_forwards_running(view, window, cx)?;
            view.capture_rule_list(false, cx);
            Ok(())
        },
        ready: |view, _| {
            (view.capture_forward_counts().0 == 63)
                .then_some(())
                .ok_or("incomplete rule list".into())
        },
    },
    Scenario {
        id: "forwards-details",
        title: "转发 · 规则详情与菜单",
        category: Category::Overlay,
        fixture: "local, remote and dynamic forwarding rules from six simulated hosts",
        evidence: "shows the chosen rule's details and its menu without binding or connecting",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_forwards_running(view, window, cx)?;
            view.capture_rule_list(false, cx);
            view.capture_rule_details(window, cx);
            Ok(())
        },
        ready: |view, _| {
            (view.capture_forward_counts().0 == 63)
                .then_some(())
                .ok_or("incomplete rule list".into())
        },
    },
    Scenario {
        id: "forwards-delete",
        title: "转发 · 移除运行中的规则",
        category: Category::Overlay,
        fixture: "local, remote and dynamic forwarding rules from six simulated hosts",
        evidence: "shows the rendered rule list or confirmation without binding, connecting or deleting",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_forwards_running(view, window, cx)?;
            view.capture_rule_list(true, cx);
            Ok(())
        },
        ready: |view, _| {
            (view.capture_forward_counts().0 == 63)
                .then_some(())
                .ok_or("incomplete rule list".into())
        },
    },
    Scenario {
        id: "forwards-form",
        title: "转发 · 新建隧道表单",
        category: Category::Overlay,
        fixture: "one saved host and an empty rule book, with the form of a new tunnel \
                  opened from that host",
        evidence: "shows the inline form a tunnel is made in: its kind, the host it goes \
                   through, its two labelled endpoints and the sentence it will do; \
                   nothing was saved, bound or dialled",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_forward_form,
        ready: forward_form_ready,
    },
    Scenario {
        id: "forwards-preview",
        title: "转发 · 预览本机转发路径",
        category: Category::Overlay,
        fixture: "a draft of a local tunnel with a simulated destination",
        evidence: "shows the route or validation in the form without saving a rule or opening any sockets",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_forward_form(view, window, cx)?;
            view.capture_forward_draft(false, cx);
            Ok(())
        },
        ready: forward_form_ready,
    },
    Scenario {
        id: "forwards-invalid",
        title: "转发 · 监听端口无效",
        category: Category::Overlay,
        fixture: "a draft of a local tunnel with a simulated destination",
        evidence: "shows the route or validation in the form without saving a rule or opening any sockets",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_forward_form(view, window, cx)?;
            view.capture_forward_draft(true, cx);
            Ok(())
        },
        ready: forward_form_ready,
    },
    Scenario {
        id: "forwards-host-picker",
        title: "转发 · 隧道表单的主机选择器",
        category: Category::Overlay,
        fixture: "the saved hosts and an empty rule book, with the form of a new tunnel and \
                  its through-host picker unfolded",
        evidence: "shows the searchable list a tunnel's host is chosen from, the chosen host \
                   marked and the search holding the keyboard; nothing was saved, bound or \
                   dialled",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_forward_host_picker,
        ready: forward_host_picker_ready,
    },
    Scenario {
        id: "ai-empty",
        title: "AI · 全屏空对话",
        category: Category::Overlay,
        fixture: "two static provider records and no conversation history in the full-screen Chat workspace (Destination::Ai); no model or network client is started",
        evidence: "shows the full-screen Chat workspace with the conversations in the one sidebar beside the chat, the empty state with its cards of suggestions, and a composer in the same centered column with attach, mode toggle, searchable model drop-down and send control; no API keys are stored and no request was sent",
        start: || page(Destination::Hosts),
        prepare: seed_ai_providers,
        install: show_ai_empty,
        ready: |view, cx| view.capture_ai_ready(Some(0), cx),
    },
    Scenario {
        id: "ai-empty-terminal",
        title: "AI · 终端旁空对话的上下文建议",
        category: Category::Terminal,
        fixture: "two static provider records and one display-only integrated session fed \
                  three OSC 133 command blocks (one passed, one failed with exit 1, one \
                  still running), with the docked AI side panel open on an empty conversation",
        evidence: "shows the empty page's contextual suggestions beside the terminal: the \
                   failed-command card and the recent-output card above the generic \
                   examples; nothing was attached or sent, and no PTY, model or request ran",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_providers,
        install: show_ai_empty_terminal,
        ready: |view, cx| view.capture_ai_suggestions_ready(cx),
    },
    Scenario {
        id: "ai-page-review-notices",
        title: "AI · 全屏待审批与三条提示",
        category: Category::Overlay,
        fixture: "the fixed conversation with one command waiting for an answer and three fixed \
                  messages",
        evidence: "shows the messages on lines of their own, off the request and its buttons; \
                   nothing was sent, run or decided",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_history,
        install: |view, window, cx| {
            for host in saved_hosts()?.iter().take(1) {
                view.attach_capture_remote_session(host, TRANSCRIPT.as_bytes(), Some(window), cx);
            }
            view.capture_ai_page_review(window, cx)
        },
        ready: |view, _cx| view.capture_ai_page_review_ready(),
    },
    Scenario {
        id: "ai-history",
        title: "AI · 全屏历史对话与 Markdown",
        category: Category::Overlay,
        fixture: "a fixed user question and assistant Markdown reply loaded from isolated ai_history.json in the full-screen Chat workspace",
        evidence: "shows the full-screen Chat transcript, the last reply's action row (copy, regenerate, save to note) and code blocks with icon buttons using static text; it is not evidence of a model response, streaming or command execution",
        start: || page(Destination::Hosts),
        prepare: seed_ai_history,
        install: show_ai_empty,
        ready: |view, cx| view.capture_ai_ready(Some(2), cx),
    },
    Scenario {
        id: "ai-history-grouped",
        title: "AI · 全屏会话列表按日期分组",
        category: Category::Overlay,
        fixture: "the fixed two-turn global conversation plus four static conversations in \
                  isolated ai_history.json, last updated yesterday, three days, five days and \
                  forty days before the capture's own clock, in the full-screen Chat workspace",
        evidence: "shows the conversation list newest first under Today, Yesterday, Previous 7 \
                   days and Earlier headings beside the scope filters; static text only, no \
                   model produced it and no request was sent",
        start: || page(Destination::Hosts),
        prepare: seed_ai_history_grouped,
        install: show_ai_empty,
        ready: |view, cx| view.capture_ai_history_grouped_ready(2, cx),
    },
    Scenario {
        id: "ai-history-search",
        title: "AI · 跨会话查找正文",
        category: Category::Overlay,
        fixture: "the local history searched for text in stored replies",
        evidence: "the sidebar shows matching message locations beside the active conversation",
        start: || page(Destination::Hosts),
        prepare: seed_ai_history_grouped,
        install: |view, _, cx| {
            view.open_ai_panel(cx);
            view.capture_history_results("process", cx)
        },
        ready: |view, cx| view.capture_ai_history_grouped_ready(2, cx),
    },
    Scenario {
        id: "ai-provider",
        title: "AI · 提供商配置",
        category: Category::Settings,
        fixture: "two static provider records with the default provider open in the existing editor; no secret is stored",
        evidence: "shows provider list and edit form; the documentation-only endpoints were never resolved or contacted",
        start: || page(Destination::Settings),
        prepare: seed_ai_providers,
        install: show_ai_provider,
        ready: |view, cx| view.capture_ai_ready(None, cx),
    },
    Scenario {
        id: "ai-providers-list",
        title: "AI · 提供商列表",
        category: Category::Settings,
        fixture: "two static provider records, none contacted and no secret stored",
        evidence: "shows the module switches and the providers, each group as the rows of one card; the endpoints were never resolved or contacted",
        start: || page(Destination::Settings),
        prepare: seed_ai_providers,
        install: show_ai_providers_list,
        ready: settings_ai_providers_ready,
    },
    Scenario {
        id: "ai-tool-permissions",
        title: "AI · 操作权限",
        category: Category::Settings,
        fixture: "default preferences; the tool policy nothing has changed",
        evidence: "shows the capability grants and the two command lists as the default policy holds them",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_ai_tool_permissions,
        ready: settings_ai_tool_permissions_ready,
    },
    Scenario {
        id: "ai-rules",
        title: "AI · 规则与快捷指令",
        category: Category::Settings,
        fixture: "default preferences; no rule and no slash command is saved",
        evidence: "shows the rules and slash command sections as an empty book draws them",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_ai_rules,
        ready: settings_ai_rules_ready,
    },
    Scenario {
        id: "ai-terminal-linkage",
        title: "AI · 终端联动",
        category: Category::Settings,
        fixture: "default preferences; the two linkage switches nothing has changed",
        evidence: "shows the failure hint and redaction switches as this build's defaults",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_ai_terminal_linkage,
        ready: settings_ai_terminal_linkage_ready,
    },
    external_mcp!("empty", "空列表", "empty"),
    external_mcp!("list", "服务列表", "list"),
    external_mcp!("tools", "工具权限", "tools"),
    external_mcp!("edit", "编辑服务", "edit"),
    external_mcp!("add", "添加服务", "add"),
    external_mcp!("remove", "移除确认", "remove"),
    Scenario {
        id: "mcp-audit",
        title: "MCP · 清空筛选后的记录",
        category: Category::Settings,
        fixture: "four synthetic records with one filtered out",
        evidence: "checks confirmation of audit log clearing. No live server or disk writes",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, _, cx| {
            view.capture_mcp_audit(cx);
            Ok(())
        },
        ready: |view, _| view.capture_mcp_audit_ready(),
    },
    Scenario {
        id: "mcp-preview",
        title: "MCP · 连接信息",
        category: Category::Settings,
        fixture: "local connection instructions with fixture-only metadata",
        evidence: "verifies static connection guidance without starting a server",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, _, cx| {
            view.capture_mcp_preview(cx);
            Ok(())
        },
        ready: |view, _| view.capture_mcp_preview_ready(),
    },
    Scenario {
        id: "mcp-configuration",
        title: "MCP · 停止态配置与工具",
        category: Category::Settings,
        fixture: "default-disabled MCP settings with fixture-only masked token metadata, the stopped HTTP preview asked open and (since T6) the advanced port and token section unfolded",
        evidence: "shows configuration controls and tool approval labels without a listener; no endpoint is claimed and no external MCP client ran",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_mcp_settings,
        ready: |view, _cx| view.capture_mcp_ready(false, false),
    },
    Scenario {
        id: "mcp-approval",
        title: "MCP · 单次命令审批",
        category: Category::Overlay,
        fixture: "one live in-process pending approval with fixed caller, target and command text; countdown frozen at 90 seconds",
        evidence: "shows the existing approval banner; no external client, terminal or listener exists and the command is never executed or decided",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: show_mcp_approval,
        ready: |view, _cx| view.capture_mcp_ready(true, false),
    },
    Scenario {
        id: "mcp-error",
        title: "MCP · 启动错误",
        category: Category::Settings,
        fixture: "stopped MCP settings with a fixed port-in-use diagnostic and fixture-only masked token metadata",
        evidence: "shows the existing error presentation; the diagnostic is fixture state, not evidence of a bind attempt or operating-system failure",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_mcp_error,
        ready: |view, _cx| view.capture_mcp_ready(false, true),
    },
    Scenario {
        id: "notes-empty",
        title: "Runbook · 全屏空笔记库",
        category: Category::Overlay,
        fixture: "an empty isolated notes.json in the full-screen 3-pane Runbook workspace (Destination::Notes)",
        evidence: "shows the folded sidebar beside the page with the empty library in its middle and the new-note, template and Markdown import actions; no note was created",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: show_notes_empty,
        ready: |view, cx| view.capture_notes_ready(crate::app::notes::NotesCaptureState::Empty, cx),
    },
    Scenario {
        id: "notes-master-detail",
        title: "Runbook · 全屏三栏与 Markdown",
        category: Category::Overlay,
        fixture: "four fixed notes with stable content and timestamps, loaded in the full-screen 3-pane Runbook workspace",
        evidence: "shows the filters in the one sidebar, the searchable note list and the selected Markdown canvas; timestamps are fixtures and no note was edited or command run",
        start: || page(Destination::Hosts),
        prepare: seed_notes,
        install: show_notes_browse,
        ready: |view, cx| {
            view.capture_notes_ready(crate::app::notes::NotesCaptureState::Browse, cx)
        },
    },
    Scenario {
        id: "notes-table-reader",
        title: "笔记 · 资产清单与固定表头",
        category: Category::Overlay,
        fixture: "a static release inventory note with 36 sample rows and eight columns",
        evidence: "shows the expanded note table, aligned numbers and independent scrolling over the notes workspace",
        start: || page(Destination::Hosts),
        prepare: seed_inventory_note,
        install: |view, window, cx| {
            show_notes_browse(view, window, cx)?;
            view.capture_table_reader(&inventory_note(), window, cx)
        },
        ready: |view, _| {
            (view.capture_overlay() == Some("table-reader"))
                .then_some(())
                .ok_or("no expanded inventory table".to_owned())
        },
    },
    Scenario {
        id: "notes-edit",
        title: "Runbook · 全屏原地编辑",
        category: Category::Overlay,
        fixture: "the fixed note library with the first note open unchanged in the full-screen in-place editor",
        evidence: "shows the views, the formatting commands and the search in one line, the title with its scope and tags in the next, and the text under them; no save was attempted",
        start: || page(Destination::Hosts),
        prepare: seed_notes,
        install: show_notes_edit,
        ready: |view, cx| view.capture_notes_ready(crate::app::notes::NotesCaptureState::Edit, cx),
    },
    Scenario {
        id: "notes-dirty",
        title: "Runbook · 未保存修改离开确认",
        category: Category::Overlay,
        fixture: "the full-screen note editor plus one in-memory unsaved paragraph and its real leave guard",
        evidence: "shows the dirty draft and discard/keep question; the addition was not persisted and no product guard was bypassed",
        start: || page(Destination::Hosts),
        prepare: seed_notes,
        install: show_notes_dirty,
        ready: |view, cx| view.capture_notes_ready(crate::app::notes::NotesCaptureState::Dirty, cx),
    },
    Scenario {
        id: "notes-dangling",
        title: "Runbook · 悬挂作用域",
        category: Category::Overlay,
        fixture: "one fixed note bound to an absent documentation host, selected by the dangling filter in the full-screen workspace",
        evidence: "shows the dangling notice and explicit rebinding controls; no host or group was created and the note was not rebound",
        start: || page(Destination::Hosts),
        prepare: seed_notes,
        install: show_notes_dangling,
        ready: |view, cx| {
            view.capture_notes_ready(crate::app::notes::NotesCaptureState::Dangling, cx)
        },
    },
    Scenario {
        id: "ai-long-reply",
        title: "AI · 长回复与代码块",
        category: Category::Overlay,
        fixture: "the fixed first turn plus a second question and a long static Markdown answer with an unbroken code line, loaded from isolated ai_history.json",
        evidence: "shows how a long reply wraps and scrolls inside the transcript, and that its unbroken code line scrolls sideways inside its block instead of being cut; static text, not a model response or a stream",
        start: || page(Destination::Hosts),
        prepare: seed_ai_long,
        install: show_ai_conversation,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Conversation, false, 4)
        },
    },
    Scenario {
        id: "ai-scrolled-up",
        title: "AI · 上翻阅读与新内容提示",
        category: Category::Overlay,
        fixture: "the long conversation read from its top while a frozen in-memory partial reply sits at its end, marked unseen; no request or network task exists behind it",
        evidence: "shows the held reading position and the way back down with its new-text mark; it is not evidence of streaming behaviour or timing",
        start: || page(Destination::Hosts),
        prepare: seed_ai_long,
        install: show_ai_scrolled_up,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::ScrolledUp, false, 4)
        },
    },
    Scenario {
        id: "ai-failure",
        title: "AI · 请求失败与重试",
        category: Category::Overlay,
        fixture: "the fixed first turn plus a question whose turn is marked failed in memory with a fixture HTTP 503 reason",
        evidence: "shows the failure notice and Retry of the conversation that asked; nothing was sent and no provider answered",
        start: || page(Destination::Hosts),
        prepare: seed_ai_failure,
        install: show_ai_failure,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Failure, false, 3)
        },
    },
    Scenario {
        id: "mcp-approval-long",
        title: "MCP · 长笔记审批（展开）",
        category: Category::Overlay,
        fixture: "one live in-process pending create-note approval with a 120-line body, unfolded; countdown frozen at 90 seconds",
        evidence: "shows the scrolling details and the decision footer of the banner; no client, listener or note write exists and nothing is decided",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: show_mcp_approval_long,
        ready: |view, _cx| view.capture_mcp_ready(true, false),
    },
    Scenario {
        id: "notes-long-edit",
        title: "Runbook · 长正文编辑",
        category: Category::Overlay,
        fixture: "the fixed notes plus an 80-step runbook open unchanged in the dialog's editor",
        evidence: "shows the body filling the editor with Save and Cancel outside its scroll; no save was attempted",
        start: || page(Destination::Hosts),
        prepare: seed_notes_long,
        install: show_notes_long_edit,
        ready: |view, cx| {
            view.capture_notes_ready(crate::app::notes::NotesCaptureState::LongEdit, cx)
        },
    },
    Scenario {
        id: "ai-side",
        title: "AI · 会话侧栏停靠态",
        category: Category::Terminal,
        fixture: "one display-only terminal session with the docked AI side panel holding the long conversation copied in memory at the regular window size",
        evidence: "shows the docked AI side panel beside the terminal with its Expand-to-Fullscreen control, thread menu, transcript and composer; no PTY, model or request ran",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_long,
        install: show_ai_side,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Conversation, true, 4)
        },
    },
    Scenario {
        id: "notes-side",
        title: "Runbook · 会话侧栏停靠态",
        category: Category::Terminal,
        fixture: "one display-only terminal session with the long note open unchanged in the docked Runbook side panel at the regular window size",
        evidence: "shows the docked Runbook side panel beside the terminal with its Expand-to-Fullscreen control and editor footer; no PTY ran and no save was attempted",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_long_and_notes_long,
        install: show_notes_side_long_edit,
        ready: |view, cx| {
            view.capture_notes_ready(crate::app::notes::NotesCaptureState::SideLongEdit, cx)
        },
    },
    Scenario {
        id: "monitor-side",
        title: "监控 · 终端侧栏（资源）",
        category: Category::Terminal,
        fixture: "one display-only local terminal with the Monitor docked beside it holding a minute of fixed resource samples; polling frozen",
        evidence: "shows the title, the last sample's age and the controls in one row, the tabs in the next, and four resource cards with value, key figure and trend in view; nothing of this machine was sampled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_monitor_side,
        ready: |view, _cx| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, false)
        },
    },
    Scenario {
        id: "monitor-local",
        title: "监控 · 本机进程",
        category: Category::Terminal,
        fixture: "one display-only local terminal with this machine's Monitor on Processes holding a fixed list with one row open; polling frozen",
        evidence: "shows the sortable process table in its card, shares over their bars, and the chosen row with its details and commands on one fill; no process was signalled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_monitor_local,
        ready: |view, _cx| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Processes, false)
        },
    },
    monitor_list!("ports", "端口", Ports, true),
    monitor_list!("ports-side", "侧栏端口", Ports, false),
    monitor_list!("services", "系统服务", Services, true),
    monitor_list!("services-side", "侧栏系统服务", Services, false),
    monitor_list!("containers", "容器", Containers, true),
    monitor_list!("containers-side", "侧栏容器", Containers, false),
    Scenario {
        id: "monitor-trends-side",
        title: "监控 · 侧栏详情",
        category: Category::Terminal,
        fixture: "the monitor-side fixture with the processor's and the disk's cards open",
        evidence: "shows the whole charts with their scale, every core, the mount picker and the disk's reads and writes; polling frozen",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal(view, window, cx)?;
            view.capture_monitor_trends(crate::app::monitor::MonitorTab::Resources, false, cx)
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, false)
        },
    },
    Scenario {
        id: "monitor-trends-fullscreen",
        title: "监控 · 全屏详情",
        category: Category::Terminal,
        fixture: "the monitor-fullscreen fixture with the processor's and the disk's cards open",
        evidence: "shows the whole charts with their scale, every core, the mount picker and the disk's reads and writes; polling frozen",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal(view, window, cx)?;
            view.capture_monitor_trends(crate::app::monitor::MonitorTab::Resources, true, cx)
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, true)
        },
    },
    Scenario {
        id: "monitor-first-sample",
        title: "监控 · 首次采样",
        category: Category::Terminal,
        fixture: "the monitor-fullscreen fixture with a single sample",
        evidence: "shows what stands in for a trend until there are two samples, in cards of the same height; polling frozen",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal(view, window, cx)?;
            view.capture_monitor_first_sample(true, cx)
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, true)
        },
    },
    Scenario {
        id: "monitor-paused",
        title: "监控 · 已暂停",
        category: Category::Terminal,
        fixture: "the monitor-side fixture with sampling paused by hand",
        evidence: "shows how the paused state is named and resumed; nothing was sampled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_monitor_side(view, window, cx)?;
            view.capture_monitor_stopped(true, cx);
            Ok(())
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, false)
        },
    },
    Scenario {
        id: "monitor-failed",
        title: "监控 · 采样失败",
        category: Category::Terminal,
        fixture: "the monitor-side fixture after repeated failed samples",
        evidence: "shows the failure over the last values and the way to try again; nothing was sampled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_monitor_side(view, window, cx)?;
            view.capture_monitor_stopped(false, cx);
            Ok(())
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, false)
        },
    },
    Scenario {
        id: "monitor-disconnected",
        title: "监控 · 连接已断开",
        category: Category::Terminal,
        fixture: "a saved host's terminal whose connection was lost, with the last sample beside it",
        evidence: "shows that the values are from before the loss; no host was contacted",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_disconnected(view, window, cx)?;
            view.capture_monitor_state(crate::app::monitor::MonitorTab::Resources, false, cx)?;
            view.capture_monitor_disconnected(cx);
            Ok(())
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, false)
        },
    },
    Scenario {
        id: "monitor-fullscreen",
        title: "监控 · 全屏（资源）",
        category: Category::Terminal,
        fixture: "the monitor-side fixture expanded to the whole window; polling frozen",
        evidence: "shows the four resource cards in two columns with their trends filling the height, the host's facts side by side and the dock-back control; nothing of this machine was sampled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_monitor_fullscreen,
        ready: |view, _cx| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, true)
        },
    },
    Scenario {
        id: "monitor-fullscreen-1080p",
        title: "监控 · 全屏资源（1920×1080）",
        category: Category::Terminal,
        fixture: "the monitor-fullscreen fixture at 1920x1080; polling frozen",
        evidence: "shows the trends taking the height a large window has left; nothing of this machine was sampled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_monitor_fullscreen,
        ready: |view, _cx| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Resources, true)
        },
    },
    Scenario {
        id: "monitor-fullscreen-processes",
        title: "监控 · 全屏（进程）",
        category: Category::Terminal,
        fixture: "the monitor-local fixture expanded to the whole window; polling frozen",
        evidence: "shows the process table in its card with the command line, state and run time columns, and one line of controls; no process was signalled",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_monitor_fullscreen_processes,
        ready: |view, _cx| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Processes, true)
        },
    },
    Scenario {
        id: "settings",
        title: "设置 · 一级分类导航与外观",
        category: Category::Settings,
        fixture: "default preferences; nothing is saved",
        evidence: "shows the redesigned single-level grouped category rail, pinned global search and focused Appearance canvas; the values \
                   are this build's defaults and no preference was written",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: no_state,
        ready: settings_ready,
    },
    Scenario {
        id: "settings-terminal-fonts",
        title: "设置 · 终端已安装字体搜索下拉与预览",
        category: Category::Settings,
        fixture: "Terminal settings with the pinned live typography preview and the Primary monospace installed-font combobox open",
        evidence: "shows the live terminal preview (ASCII, ligatures, CJK) pinned above the searchable installed-font dropdown and quick presets",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_terminal_fonts,
        ready: settings_terminal_fonts_ready,
    },
    Scenario {
        id: "settings-item-search",
        title: "设置 · 跨分类查找字号",
        category: Category::Settings,
        fixture: "a font query in the current interface language",
        evidence: "shows both interface and terminal font settings in the live results",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| {
            view.capture_settings_item_search(window, cx);
            Ok(())
        },
        ready: |view, cx| {
            if view.capture_settings_font_results_ready(cx) {
                Ok(())
            } else {
                Err("the search has not returned both font settings".into())
            }
        },
    },
    Scenario {
        id: "settings-typography-ligatures",
        title: "设置 · 字体与排版的连字开关",
        category: Category::Settings,
        fixture: "the terminal font set to Cascadia Code (JetBrains Mono when it is missing) \
                  and ligatures switched on through the same setters the card uses, written \
                  only to the run's temporary preferences",
        evidence: "shows the pinned live terminal preview with its ligature sample above the \
                   installed-font pickers and the decoupled Font Ligatures switch row in its \
                   on state; the switch was set by the capture, so keyboard and pointer use \
                   of it are proved by the GPUI tests, not by this frame",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_typography_ligatures,
        ready: settings_typography_ligatures_ready,
    },
    Scenario {
        id: "settings-monitor",
        title: "设置 · 监控采集与显示",
        category: Category::Settings,
        fixture: "default monitor preferences, no live samples",
        evidence: "checks the monitor settings page under connection options",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| show_settings_item(view, window, cx, Item::Monitor),
        ready: |view, _| settings_page_is_on(view, ("connection", "monitor")),
    },
    Scenario {
        id: "settings-notices",
        title: "设置 · 提醒",
        category: Category::Settings,
        fixture: "default preferences",
        evidence: "shows the notices of background sessions and of the desktop; none was sent",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| show_settings_item(view, window, cx, Item::BellNotice),
        ready: |view, _cx| settings_page_is_on(view, ("appearance", "bell-notice")),
    },
    Scenario {
        id: "settings-data",
        title: "设置 · 数据",
        category: Category::Settings,
        fixture: "default preferences in an isolated profile",
        evidence: "shows where the records are, import and backup; no file was read or written",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| show_settings_item(view, window, cx, Item::HostsFile),
        ready: |view, _cx| settings_page_is_on(view, ("data", "hosts-file")),
    },
    Scenario {
        id: "settings-connection",
        title: "设置 · 连接分类的保活与超时",
        category: Category::Settings,
        fixture: "default preferences; the keepalive and timeout numbers nothing has changed",
        evidence: "shows the switch, the three numbers and the sentence saying how long a silent \
                   link takes to be noticed; nothing was dialled and the numbers are this build's \
                   defaults",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_connection,
        ready: settings_connection_ready,
    },
    Scenario {
        id: "settings-workspace",
        title: "设置 · 工作区模块、AI 提供方与 MCP",
        category: Category::Settings,
        fixture: "default preferences; nothing is saved and no MCP listener runs",
        evidence: "shows the module switches as the rows of one titled card, then the card of the \
                   AI providers, which is empty",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_workspace,
        ready: settings_workspace_ready,
    },
    Scenario {
        id: "settings-connection-custom",
        title: "设置 · 保存过的保活默认值",
        category: Category::Settings,
        fixture: "a preferences file that already holds 60 s, 5 probes and a 45 s timeout",
        evidence: "shows the page as a restart reads it back from the file; the numbers were \
                   written before the window started, so the shot proves the file reaches the \
                   fields, not that a keystroke did",
        start: || page(Destination::Settings),
        prepare: seed_connection_defaults,
        install: show_settings_connection,
        ready: settings_connection_custom_ready,
    },
    vault("vault-empty", "密码库 · 初次使用", |view, _, cx| {
        show_vault(view, cx, 0, 0);
        Ok(())
    }),
    vault(
        "vault-new-menu",
        "密码库 · 新建菜单",
        |view, window, cx| {
            show_vault(view, cx, 2, 4);
            view.capture_vault_new(window, cx);
            Ok(())
        },
    ),
    vault(
        "vault-populated",
        "密码库 · 密钥与凭据",
        |view, _, cx| {
            show_vault(view, cx, 2, 4);
            Ok(())
        },
    ),
    vault("vault-key", "密码库 · 密钥详情", |view, _, cx| {
        vault_key(view, cx)?;
        view.capture_vault_detail(false, cx)
    }),
    vault(
        "vault-password",
        "密码库 · 密码详情",
        |view, _, cx| {
            show_vault(view, cx, 2, 7);
            view.capture_vault_detail(true, cx)
        },
    ),
    vault("vault-many", "密码库 · 大量记录", |view, _, cx| {
        show_vault(view, cx, 140, 160);
        Ok(())
    }),
    vault(
        "vault-import",
        "密码库 · 导入密钥",
        |view, _, cx| {
            show_vault(view, cx, 2, 2);
            view.security_start(SecurityAction::Import, cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    vault(
        "vault-generate",
        "密码库 · 生成密钥",
        |view, _, cx| {
            show_vault(view, cx, 2, 2);
            view.security_start(SecurityAction::Generate, cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    vault(
        "vault-new-password",
        "密码库 · 新建密码",
        |view, _, cx| {
            show_vault(view, cx, 2, 2);
            view.security_start(SecurityAction::NewCredential, cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    vault(
        "vault-export",
        "密码库 · 导出密钥",
        |view, _, cx| {
            let id = vault_key(view, cx)?;
            view.security_start(SecurityAction::ExportKey(id), cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    vault(
        "vault-rotate",
        "密码库 · 轮换密钥",
        |view, _, cx| {
            let id = vault_key(view, cx)?;
            view.security_start(SecurityAction::RotateKey(id), cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    vault(
        "vault-delete",
        "密码库 · 删除密钥",
        |view, _, cx| {
            let id = vault_key(view, cx)?;
            view.security_start(SecurityAction::DeleteKey(id), cx);
            view.security_dialog_open()
                .then_some(())
                .ok_or("vault dialog not opened".into())
        },
    ),
    Scenario {
        id: "settings-security-trust",
        title: "设置 · 安全：主机信任",
        category: Category::Settings,
        fixture: "no vault file; the page's in-memory vault holds three fixture accepted \
                  identities, public fingerprints only, nothing on disk",
        evidence: "shows the search and the rows with server, source, algorithm, fingerprint and \
                   acceptance time; the fixture identities never existed on disk, no server was \
                   asked about, and the copy and removal are proved by the GPUI tests, not by \
                   this frame",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_trust,
        ready: settings_trust_ready,
    },
    trust_preview(
        "settings-security-trust-details",
        "设置 · 主机信任 · 指纹对照",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_review("details", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-conflict",
        "设置 · 主机信任 · 双来源移除",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_review("conflict", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-batch",
        "设置 · 主机信任 · 批量复核",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_review("batch", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-filtered",
        "设置 · 主机信任 · 跨筛选选择",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_review("filtered", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-import-new",
        "设置 · 导入主机密钥 · 新增",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_import("new", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-import-conflict",
        "设置 · 导入主机密钥 · 冲突",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_import("conflict", cx)
        },
    ),
    trust_preview(
        "settings-security-trust-import-skipped",
        "设置 · 导入主机密钥 · 跳过项",
        |view, window, cx| {
            show_settings_item(view, window, cx, Item::HostTrust)?;
            view.capture_trust_import("skipped", cx)
        },
    ),
    Scenario {
        id: "settings-security-lock",
        title: "设置 · 安全：锁定与生物识别",
        category: Category::Settings,
        fixture: "no vault file and no lock settings on disk; the page shows the protection \
                  turned on in memory only",
        evidence: "shows the vault's state, the biometric switch, the two protection modes and \
                   the idle setting as this device's own choices; no system verification is \
                   raised by a capture, and the unlock, the idle lock and the enrollment change \
                   are proved by the GPUI tests, not by this frame",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_lock,
        ready: settings_lock_ready,
    },
    Scenario {
        id: "settings-keys",
        title: "设置 · 快捷键子页",
        category: Category::Settings,
        fixture: "default preferences; every action at its default binding",
        evidence: "shows the search, the scope filter and the bindings in force on the shortcut \
                   page alone; pressing a control is not part of the shot",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_keys,
        ready: settings_keys_ready,
    },
    Scenario {
        id: "settings-keys-search",
        title: "设置 · 快捷键按组合键筛选",
        category: Category::Settings,
        fixture: "default preferences, with ctrl in the shortcut search",
        evidence: "shows the shortcut page narrowed to the actions whose keys contain the query, \
                   in both languages; the query was typed, no binding was changed",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_settings_keys_search,
        ready: settings_keys_search_ready,
    },
    Scenario {
        id: "settings-keys-conflict",
        title: "设置 · 快捷键冲突说明",
        category: Category::Settings,
        fixture: "a saved key map that binds two actions to one combination",
        evidence: "shows the shortcut page naming the two actions that collide and that the \
                   defaults are in force instead; no binding was changed by the shot",
        start: || page(Destination::Settings),
        prepare: seed_conflicting_keymap,
        install: show_settings_keys,
        ready: settings_keys_conflict_ready,
    },
    Scenario {
        id: "settings-keys-capture",
        title: "设置 · 快捷键 · 录入组合键时发生冲突",
        category: Category::Settings,
        fixture: "An isolated in-memory shortcut map with a conflicting key",
        evidence: "Shows the capture dialog without saving any preference.",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| {
            show_settings_keys(view, window, cx)?;
            view.capture_shortcut_review(true, cx)
        },
        ready: settings_keys_ready,
    },
    Scenario {
        id: "settings-keys-reset",
        title: "设置 · 快捷键 · 恢复默认前核对改动",
        category: Category::Settings,
        fixture: "An isolated in-memory shortcut map with three changed bindings",
        evidence: "Shows the reset dialog without saving any preference.",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: |view, window, cx| {
            show_settings_keys(view, window, cx)?;
            view.capture_shortcut_review(false, cx)
        },
        ready: settings_keys_ready,
    },
    Scenario {
        id: "settings-backup-export",
        title: "设置 · 数据：导出备份（含密码与口令）",
        category: Category::Settings,
        fixture: "default data; the export dialog opened with the passwords ticked and one \
                  passphrase typed into both fields",
        evidence: "shows the scope choice, two masked passphrase fields and the export button \
                   this build draws; nothing was exported, and the passphrase checks and the \
                   file written are proved by the GPUI tests, not by this frame",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: show_backup_export,
        ready: backup_export_ready,
    },
    Scenario {
        id: "settings-backup-import-preview",
        title: "设置 · 数据：导入备份的预览",
        category: Category::Settings,
        fixture: "six saved hosts, and a backup made on macOS holding two of them (one \
                  changed), two new hosts in a group of their own and a private key path \
                  that is not on this machine",
        evidence: "shows the counts, the source line, the missing key and the merge/replace \
                   choice of a real plan against the hosts on disk; nothing was applied, and \
                   applying, replacing and refusing are proved by the GPUI tests",
        start: || page(Destination::Settings),
        prepare: seed_backup_import,
        install: show_backup_import_preview,
        ready: backup_import_ready,
    },
    Scenario {
        id: "settings-backup-replace",
        title: "设置 · 数据 · 覆盖本机数据前的核对",
        category: Category::Settings,
        fixture: "The import preview in Replace mode, with missing key paths and removed hosts",
        evidence: "Shows the fixed warning and second confirmation. The fixture does not apply the backup.",
        start: || page(Destination::Settings),
        prepare: seed_backup_import,
        install: show_backup_replace,
        ready: backup_import_ready,
    },
    Scenario {
        id: "settings-triggers",
        title: "设置 · 自动化触发器",
        category: Category::Settings,
        fixture: "three global triggers in the book, one of them off",
        evidence: "shows the list, its actions and the add button; no session runs, so no trigger fires",
        start: || page(Destination::Settings),
        prepare: seed_triggers,
        install: |view, _, cx| {
            view.capture_triggers(cx);
            Ok(())
        },
        ready: |view, _cx| settings_page_is_on(view, ("connection", "triggers")),
    },
    Scenario {
        id: "settings-trigger-edit",
        title: "设置 · 编辑触发器",
        category: Category::Settings,
        fixture: "the settings-triggers list with the first one open in the editor",
        evidence: "shows the editor beside the list it belongs to; nothing was saved",
        start: || page(Destination::Settings),
        prepare: seed_triggers,
        install: show_trigger_editor,
        ready: |view, _cx| settings_page_is_on(view, ("connection", "triggers")),
    },
    Scenario {
        id: "session-logs",
        title: "会话日志 · 列表",
        category: Category::Terminal,
        fixture: "four recordings: saved, partial, unfinished and failed",
        evidence: "shows the list and its actions; the files are fixtures, no session was recorded",
        start: || page(Destination::Hosts),
        prepare: seed_session_logs,
        install: show_session_logs,
        ready: session_logs_ready,
    },
    Scenario {
        id: "session-log-preview",
        title: "会话日志 · 查看",
        category: Category::Terminal,
        fixture: "the first recording of session-logs open in the viewer",
        evidence: "shows the viewer, its facts and the actions of one log; nothing was opened outside",
        start: || page(Destination::Hosts),
        prepare: seed_session_logs,
        install: show_session_log_preview,
        ready: session_logs_ready,
    },
    Scenario {
        id: "settings-sync",
        title: "设置 · 同步（WebDAV）",
        category: Category::Settings,
        fixture: "six saved hosts, sync settings for a server that is never reached and a \
                  state file saying the last sync uploaded at a fixed time",
        evidence: "shows the server fields, the automatic and password switches, the actions \
                   and the status line this build draws; the window is offline, so nothing \
                   was sent, and saving, testing, uploading and pulling are proved by the \
                   GPUI tests against the in-process WebDAV server",
        start: || page(Destination::Settings),
        prepare: seed_sync,
        install: show_sync_settings,
        ready: sync_settings_ready,
    },
    Scenario {
        id: "sync-conflict",
        title: "浮层 · 同步冲突",
        category: Category::Overlay,
        fixture: "the sync fixture with a state file saying a conflict waits, and a fixed \
                  report of a cloud file written on macOS",
        evidence: "shows the conflict question, where the cloud data came from and the \
                   three answers, plus the conflict marker in the top bar; nothing was \
                   resolved, and each answer is proved by the GPUI tests",
        start: || page(Destination::Settings),
        prepare: seed_sync_conflict,
        install: show_sync_conflict,
        ready: sync_conflict_ready,
    },
    Scenario {
        id: "settings-update-available",
        title: "设置 · 关于与更新（发现新版本）",
        category: Category::Settings,
        fixture: "a fixed release one minor version above this build, with four lines of \
                  notes and a signed portable file listed; the window has no updater",
        evidence: "shows the automatic-check switch, the check button and the card of a \
                   release on offer: version, date, notes, download and release page, plus \
                   the new-version chip in the top bar; nothing was sent, and checking, \
                   downloading, verifying and installing are proved by the GPUI tests \
                   against a loopback release server",
        start: || page(Destination::Settings),
        prepare: seed_hosts,
        install: show_update_available,
        ready: update_available_ready,
    },
    Scenario {
        id: "update-confirm-sessions",
        title: "浮层 · 安装更新前确认活动会话",
        category: Category::Overlay,
        fixture: "two local shells and a saved host on display-only panes, and the release \
                  fixture of settings-update-available",
        evidence: "shows the question asked before an install while sessions run and the \
                   counts it lists; no process, connection or device is behind the panes, \
                   nothing is installed, and both answers are proved by the GPUI tests",
        start: || page(Destination::Settings),
        prepare: seed_hosts,
        install: show_update_confirm,
        ready: update_confirm_ready,
    },
    Scenario {
        id: "overlay-palette",
        title: "浮层 · 命令面板",
        category: Category::Overlay,
        fixture: "six saved hosts; the palette opened over the hosts page",
        evidence: "shows the palette over a populated list; selecting an entry is not part of \
                   the shot",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_palette,
        ready: palette_ready,
    },
    Scenario {
        id: "overlay-palette-hosts",
        title: "命令面板 · 主机搜索",
        category: Category::Overlay,
        fixture: "120 deterministic records matching a scoped host search",
        evidence: "checks truncation, match count and keyboard hints in a large result set",
        start: || page(Destination::Hosts),
        prepare: |root| write_hosts(root, scale_hosts(120)?),
        install: |v, w, cx| show_palette_query(v, w, cx, "@ node"),
        ready: palette_ready,
    },
    Scenario {
        id: "overlay-palette-library",
        title: "命令面板 · 搜索片段",
        category: Category::Overlay,
        fixture: "three snippets, two matching a command body",
        evidence: "shows how inserting a snippet differs from explicitly running it",
        start: || page(Destination::LocalShells),
        prepare: seed_snippets,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            show_palette_query(v, w, cx, "# cargo")
        },
        ready: palette_ready,
    },
    Scenario {
        id: "overlay-palette-empty",
        title: "命令面板 · 当前分类没有结果",
        category: Category::Overlay,
        fixture: "a known host searched from the commands scope",
        evidence: "shows the path back to a wider search without losing the query",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |v, w, cx| show_palette_query(v, w, cx, "> build-01"),
        ready: palette_ready,
    },
    Scenario {
        id: "overlay-snippets",
        title: "浮层 · 快捷命令",
        category: Category::Overlay,
        fixture: "three saved commands, one of them a block, and one display-only session \
                  under the manager",
        evidence: "shows the manager, its fill-in and run actions and the line count of a \
                   block; pressing either action is not part of the shot",
        start: || page(Destination::LocalShells),
        prepare: seed_snippets,
        install: show_snippets,
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-snippets-template",
        title: "快捷命令 · 多行模板与广播",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_terminal_broadcast(v, w, cx)?;
            v.open_snippets(false, cx);
            Ok(())
        },
        ready: |v, cx| {
            if v.capture_overlay() != Some("snippets") {
                return Err("no commands".into());
            }
            broadcast_ready(v, cx)
        },
    },
    Scenario {
        id: "overlay-snippets-labels",
        title: "快捷命令 · 多标签与长脚本",
        category: Category::Overlay,
        fixture: "One script with a long folder and sixteen tags",
        evidence: "The labels and the preview scroll separately above the actions.",
        start: || page(Destination::LocalShells),
        prepare: |root| {
            let mut book = SnippetBook::new();
            let id = book
                .create("Release preparation", "echo {{service}}\n".repeat(20))
                .map_err(|e| e.to_string())?;
            book.set_labels(
                id, (0..16).map(|i| format!("工作空间服务诊断工具与执行记录验证检查-{i:02}")),
                Some(shellune_core::GroupPath::parse("Engineering/Service operations/Production environment/Applications/Deployment").map_err(|e|e.to_string())?)
            ).map_err(|e| e.to_string())?;
            SnippetStore::at(root)
                .save(&book)
                .map_err(|e| e.to_string())
        },
        install: show_snippets,
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-snippets-editor",
        title: "快捷命令 · 编辑模板与发送策略",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_snippets(v, w, cx)?;
            v.capture_edit_command(false, cx)?;
            Ok(())
        },
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-snippets-delete",
        title: "快捷命令 · 删除确认",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_snippets(v, w, cx)?;
            v.capture_edit_command(true, cx)?;
            Ok(())
        },
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-snippets-fill",
        title: "快捷命令 · 参数和预览",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_snippets(v, w, cx)?;
            capture_fill(v, false, cx)?;
            Ok(())
        },
        ready: snippet_fill_ready,
    },
    Scenario {
        id: "overlay-snippets-fill-many",
        title: "快捷命令 · 填写多项参数",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            capture_fill(v, true, cx)?;
            Ok(())
        },
        ready: snippet_fill_ready,
    },
    Scenario {
        id: "overlay-snippets-picker",
        title: "快捷命令 · 快捷选择",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.open_snippet_picker(cx);
            Ok(())
        },
        ready: |v, cx| {
            if v.capture_overlay() != Some("snippet-picker") {
                return Err("no picker".into());
            }
            terminal_ready(v, cx)
        },
    },
    Scenario {
        id: "overlay-snippets-picker-filter",
        title: "快捷命令 · 搜索命中行",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.open_snippet_picker(cx);
            v.snippet_picker_search()
                .ok_or_else(|| "missing command query".to_owned())?
                .update(cx, |field, cx| field.set_text("journalctl", cx));
            Ok(())
        },
        ready: |v, cx| {
            if v.capture_overlay() != Some("snippet-picker") {
                return Err("no picker".into());
            }
            terminal_ready(v, cx)
        },
    },
    Scenario {
        id: "overlay-snippets-picker-none",
        title: "快捷命令 · 搜索无结果",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.open_snippet_picker(cx);
            v.snippet_picker_search()
                .ok_or_else(|| "missing command query".to_owned())?
                .update(cx, |field, cx| field.set_text("unsupported service", cx));
            Ok(())
        },
        ready: |v, cx| {
            if v.capture_overlay() != Some("snippet-picker") {
                return Err("no picker".into());
            }
            terminal_ready(v, cx)
        },
    },
    Scenario {
        id: "overlay-snippets-picker-empty",
        title: "快捷命令 · 空库新建",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.open_snippet_picker(cx);
            Ok(())
        },
        ready: |v, cx| {
            if v.capture_overlay() != Some("snippet-picker") {
                return Err("no picker".into());
            }
            terminal_ready(v, cx)
        },
    },
    Scenario {
        id: "overlay-snippets-empty",
        title: "快捷命令 · 开始保存命令",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| {
            show_snippets(v, w, cx)?;
            Ok(())
        },
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-snippets-offline",
        title: "快捷命令 · 没有可用终端",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: seed_command_library,
        install: |v, _, cx| {
            v.open_snippets(false, cx);
            Ok(())
        },
        ready: |v, _| {
            (v.capture_overlay() == Some("snippets"))
                .then_some(())
                .ok_or_else(|| "no commands".into())
        },
    },
    Scenario {
        id: "overlay-snippets-unreadable",
        title: "快捷命令 · 读取失败",
        category: Category::Overlay,
        fixture: "Isolated saved commands and display-only terminals",
        evidence: "Command library state and active controls. No command is sent.",
        start: || page(Destination::LocalShells),
        prepare: |root| {
            std::fs::write(SnippetStore::at(root).path(), "{").map_err(|e| e.to_string())
        },
        install: |v, w, cx| {
            show_snippets(v, w, cx)?;
            Ok(())
        },
        ready: snippets_ready,
    },
    Scenario {
        id: "overlay-quick",
        title: "快速连接 · 临时 SSH",
        category: Category::Overlay,
        fixture: "Temporary SSH target in the quick connect form",
        evidence: "Form fields and validation only, no network or shell process.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.capture_quick_connect(MethodChoice::Password, false, w, cx);
            Ok(())
        },
        ready: quick_ready,
    },
    Scenario {
        id: "overlay-quick-key",
        title: "快速连接 · 带口令的私钥",
        category: Category::Overlay,
        fixture: "Temporary SSH target in the quick connect form",
        evidence: "Form fields and validation only, no network or shell process.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.capture_quick_connect(MethodChoice::EncryptedKeyFile, false, w, cx);
            Ok(())
        },
        ready: quick_ready,
    },
    Scenario {
        id: "overlay-quick-error",
        title: "快速连接 · 修正端口",
        category: Category::Overlay,
        fixture: "Temporary SSH target in the quick connect form",
        evidence: "Form fields and validation only, no network or shell process.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| {
            show_terminal(v, w, cx)?;
            v.capture_quick_connect(MethodChoice::Password, true, w, cx);
            Ok(())
        },
        ready: quick_ready,
    },
    Scenario {
        id: "overlay-connect-start",
        title: "SSH · 连接开始时的快速反馈",
        category: Category::Overlay,
        fixture: "First frame before the detailed progress panel",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_connection,
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect",
        title: "SSH · 连接中的目标与阶段",
        category: Category::Overlay,
        fixture: "Detailed progress after the initial delay",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| show_connection_stage(v, w, cx, |_| RemoteStatus::Connecting),
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-form",
        title: "SSH · 选择登录方式",
        category: Category::Overlay,
        fixture: "SSH authentication method and credentials",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| show_connection_stage(v, w, cx, |_| RemoteStatus::Idle),
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-trust",
        title: "SSH · 核对主机身份",
        category: Category::Overlay,
        fixture: "First connection with a synthetic server identity",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_connection_stage(v, w, cx, |host| {
                RemoteStatus::VerifyingHost(shellune_ssh::HostKeyPrompt {
                    host: host.address().to_owned(),
                    port: host.port().get(),
                    presented: example_host_key(),
                })
            })
        },
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-changed",
        title: "SSH · 主机身份发生变化",
        category: Category::Overlay,
        fixture: "Stored and presented fingerprints differ",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| show_connection_stage(v, w, cx, identity_changed),
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-review",
        title: "SSH · 核对移除的密钥范围",
        category: Category::Overlay,
        fixture: "Second confirmation with the original key retained",
        evidence: "Shows the review state. No connection or change to the trust store.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_connection_stage(v, w, cx, identity_changed)?;
            v.capture_identity_review(cx);
            Ok(())
        },
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-challenge",
        title: "SSH · 交互认证",
        category: Category::Overlay,
        fixture: "A server challenge with two masked, empty fields",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_connection_stage(v, w, cx, |host| RemoteStatus::ChallengingAuth {
                host_id: Some(host.id()),
                label: Some(host.name().to_owned()),
                challenge: shellune_ssh::AuthChallenge {
                    name: "Two-factor authentication".into(),
                    instructions:
                        "Enter your password and the current code from your authenticator.".into(),
                    prompts: ["Password", "Verification code"]
                        .map(|label| shellune_ssh::AuthChallengePrompt {
                            prompt: label.into(),
                            echo: false,
                        })
                        .into(),
                },
            })
        },
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-proxy",
        title: "SSH · 代理命令确认",
        category: Category::Overlay,
        fixture: "Review of a saved proxy command",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_connection_stage(v, w, cx, |host| RemoteStatus::ConfirmingProxy {
                host_id: host.id(),
                label: host.name().to_owned(),
                command: "ssh -W %h:%p gateway.example.com".into(),
            })
        },
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-connect-x11",
        title: "SSH · 转发信任确认",
        category: Category::Overlay,
        fixture: "Question for trusted X11 forwarding",
        evidence: "Shows the display-only state. No connection, trust change or command execution takes place.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_connection_stage(v, w, cx, |_| RemoteStatus::ConfirmingX11 {
                mode: shellune_core::X11Forwarding::Trusted,
            })
        },
        ready: connection_ready,
    },
    Scenario {
        id: "overlay-paste",
        title: "浮层 · 多行粘贴确认",
        category: Category::Overlay,
        fixture: "one display-only session with a five-line block held by the paste dialog",
        evidence: "shows the modal confirmation, its target, its line count and the scrolled \
                   preview; nothing was pasted into a process, because there is none",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::Text),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-paste-run",
        title: "浮层 · 逐行执行片段",
        category: Category::Overlay,
        fixture: "Paste review for a staged script with a per-line delay",
        evidence: "Staged on display-only terminals. No command is run or sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::LineByLine),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-paste-long",
        title: "浮层 · 百行预览",
        category: Category::Overlay,
        fixture: "Paste review for a long editable block with a trailing break",
        evidence: "Staged on display-only terminals. No command is run or sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::Long),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-paste-controls",
        title: "浮层 · 移除隐藏控制字符",
        category: Category::Overlay,
        fixture: "Paste review for a block with a bell character",
        evidence: "Staged on display-only terminals. No command is run or sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::Controls),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-paste-broadcast",
        title: "浮层 · 广播粘贴",
        category: Category::Overlay,
        fixture: "Paste review for a group of three panes",
        evidence: "Staged on display-only terminals. No command is run or sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::Group),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-paste-bracketed",
        title: "浮层 · 括号粘贴",
        category: Category::Overlay,
        fixture: "Paste review for a program with bracketed paste enabled",
        evidence: "Staged on display-only terminals. No command is run or sent.",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |v, w, cx| show_paste(v, w, cx, PasteFixture::Bracketed),
        ready: paste_ready,
    },
    Scenario {
        id: "overlay-tabs",
        title: "浮层 · 全部标签",
        category: Category::Overlay,
        fixture: "three tabs, one of them carrying a background bell, listed over the terminal",
        evidence: "shows every tab with its target, its state and the shortcut that reaches \
                   it; no shell ran and the bell is a fixture mark",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tab_list,
        ready: tab_list_ready,
    },
    Scenario {
        id: "overlay-tabs-many",
        title: "浮层 · 切换多个标签",
        category: Category::Overlay,
        fixture: "Display-only sessions with local and saved targets",
        evidence: "Tab management and keyboard focus. No terminals are started.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_tabs_overflow(v, w, cx)?;
            let shell = LocalShell::new("fish", "fish");
            v.capture_split_with_session(
                SplitAxis::LeftRight,
                shell,
                SPLIT_TRANSCRIPT.as_bytes(),
                w,
                cx,
            )
            .ok_or_else(|| "no active split".to_owned())?;
            v.capture_open_tab_list(w, cx);
            Ok(())
        },
        ready: tab_list_ready,
    },
    Scenario {
        id: "overlay-tabs-empty",
        title: "浮层 · 搜索无结果",
        category: Category::Overlay,
        fixture: "Display-only sessions with local and saved targets",
        evidence: "Tab management and keyboard focus. No terminals are started.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_tab_list(v, w, cx)?;
            v.capture_tab_filter("missing.example", cx);
            Ok(())
        },
        ready: tab_list_ready,
    },
    Scenario {
        id: "overlay-tabs-filter",
        title: "浮层 · 按服务器地址定位",
        category: Category::Overlay,
        fixture: "Display-only sessions with local and saved targets",
        evidence: "Tab management and keyboard focus. No terminals are started.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_tab_list(v, w, cx)?;
            v.capture_tab_filter("build", cx);
            Ok(())
        },
        ready: tab_list_ready,
    },
    Scenario {
        id: "overlay-tab-rename",
        title: "浮层 · 命名与区分标签",
        category: Category::Overlay,
        fixture: "Display-only sessions with local and saved targets",
        evidence: "Tab management and keyboard focus. No terminals are started.",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |v, w, cx| {
            show_tabs(v, w, cx)?;
            let id = v
                .workspace()
                .tab_anchors()
                .last()
                .copied()
                .ok_or_else(|| "no active tab".to_owned())?;
            v.activate(id, cx);
            v.capture_name_tab(id, "Build pipeline");
            v.capture_rename_active(w, cx);
            Ok(())
        },
        ready: |view, _| {
            view.tab_rename_open()
                .then_some(())
                .ok_or_else(|| "the rename panel did not open".to_owned())
        },
    },
    Scenario {
        id: "batch-preview",
        title: "批量任务 · 确认前的目标与命令",
        category: Category::Overlay,
        fixture: "six saved hosts with four selected, two ordered commands, concurrency 4 and \
                  the skip-host policy",
        evidence: "shows the preview this build draws before anything is confirmed: the count of \
                   targets, their addresses, the commands and the limits. No session was opened and \
                   no command was sent, which is what the shot cannot show but the model proves",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_preview,
        ready: batch_preview_ready,
    },
    Scenario {
        id: "batch-running",
        title: "批量任务 · 运行中的逐机逐步状态",
        category: Category::Overlay,
        fixture: "the real batch runner over four hosts and two commands, two hosts finished and \
                  two held inside the second command by the fixture gate",
        evidence: "shows the states, exit results, output and timeline the runner reported; the \
                   transport is a fixture, so this is not evidence about any SSH server",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_running,
        ready: batch_running_ready,
    },
    Scenario {
        id: "batch-failed",
        title: "批量任务 · 失败的主机与重试",
        category: Category::Overlay,
        fixture: "the same runner over four hosts, where one command exits 3 on one host and \
                  the other hosts succeed",
        evidence: "shows the failed host, its exit status and reason, the untouched hosts and the \
                   retry action; no rollback is claimed, because none happens",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_failed,
        ready: batch_failed_ready,
    },
    Scenario {
        id: "batch-paused",
        title: "批量任务 · 暂停只停止调度",
        category: Category::Overlay,
        fixture: "the runner holding every host inside its command, then paused",
        evidence: "shows that a pause starts no new step while the commands already running stay \
                   connected; nothing was stopped by it",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_paused,
        ready: batch_paused_ready,
    },
    Scenario {
        id: "batch-library",
        title: "批量任务 · 任务库里的可复用定义",
        category: Category::Overlay,
        fixture: "three saved definitions on disk, one of them without a name and one with \
                  three steps; nothing on screen was written by this shot",
        evidence: "shows the library this build draws: the switch to the run and the history, the \
                   targets and steps of each definition, and the edit and delete actions. Opening \
                   the library reads the file and starts nothing",
        start: || page(Destination::Hosts),
        prepare: seed_batch_library,
        install: show_batch_library,
        ready: batch_library_ready,
    },
    Scenario {
        id: "batch-history",
        title: "批量任务 · 历史运行的逐机结果与时间线",
        category: Category::Overlay,
        fixture: "two stored runs written as the runner would have written them: one completed and \
                  one finished with a failure, with its log lines",
        evidence: "shows the detail of one stored run: the state of every host, the exit status of \
                   every step, the output rebuilt from the log and the offsets taken from it. The \
                   records are fixtures, so this is not evidence about any SSH server",
        start: || page(Destination::Hosts),
        prepare: seed_batch_history,
        install: show_batch_history,
        ready: batch_history_ready,
    },
    Scenario {
        id: "batch-history-list",
        title: "批量任务 · 历史运行列表",
        category: Category::Overlay,
        fixture: "the two stored runs of batch-history, neither of them opened",
        evidence: "shows the list of stored runs: only the run that failed carries a state, and only \
                   the states a stored run ended in are offered as filters",
        start: || page(Destination::Hosts),
        prepare: seed_batch_history,
        install: show_batch_history_list,
        ready: batch_history_list_ready,
    },
    Scenario {
        id: "batch-review",
        title: "批量任务 · 核对维护任务",
        category: Category::Overlay,
        fixture: "a system update with a reboot on four saved hosts, asked to run",
        evidence: "shows what is confirmed before maintenance starts; nothing was run",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, _window, cx| {
            use shellune_core::MaintenanceStep as Op;
            view.capture_batch_select(BATCH_TARGETS.len(), cx);
            view.capture_batch_preview(cx);
            let steps = [Op::Inspect, Op::Upgrade, Op::Reboot, Op::Verify];
            view.capture_batch_maintenance(&steps, cx);
            Ok(())
        },
        ready: |view, _cx| {
            view.batch_panel()
                .review
                .is_some()
                .then_some(())
                .ok_or_else(|| "the maintenance is not under review".to_owned())
        },
    },
    Scenario {
        id: "batch-templates",
        title: "批量任务 · 模板",
        category: Category::Overlay,
        fixture: "the built-in templates over the preview of four hosts",
        evidence: "shows the list of templates, its search and its commands; none was used",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: |view, window, cx| {
            open_batch(view, &["uptime"], cx)?;
            view.capture_batch_templates(window, cx);
            Ok(())
        },
        ready: |view, _cx| on_page(view, Destination::Batch, SectionState::Populated),
    },
    Scenario {
        id: "batch-key-changed",
        title: "批量任务 · 重启后指纹变化",
        category: Category::Overlay,
        fixture: "a scripted reboot of build-01 that answers with another host key",
        evidence: "shows both fingerprints and the two answers; nothing was dialled or trusted",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_key_changed,
        ready: |view, _cx| {
            asks_about_a_key(view)
                .then_some(())
                .ok_or_else(|| "no host asks about its key".to_owned())
        },
    },
    Scenario {
        id: "batch-interrupted",
        title: "批量任务 · 重启后中断的运行",
        category: Category::Overlay,
        fixture: "a run the last session left unfinished: started, one host done, the rest waiting",
        evidence: "shows the history after a start: the run is marked interrupted, what it had \
                   finished is still readable, and nothing was replayed to find that out",
        start: || page(Destination::Hosts),
        prepare: seed_batch_interrupted,
        install: show_batch_history,
        ready: batch_interrupted_ready,
    },
    Scenario {
        id: "batch-background",
        title: "批量任务 · 转入后台后的顶栏指示",
        category: Category::Overlay,
        fixture: "the real batch runner over four hosts, left in the background while the host \
                  page is on screen",
        evidence: "shows the run still going with the page it was left from: the top bar carries \
                   the run and its progress, and choosing it returns to the same page. The \
                   transport is a fixture, so this is not evidence about any SSH server",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_background,
        ready: batch_background_ready,
    },
    Scenario {
        id: "batch-cancelling",
        title: "批量任务 · 取消中等待远端退出",
        category: Category::Overlay,
        fixture: "the runner with a cancel requested while every command is still running",
        evidence: "shows cancelling rather than cancelled: the page says the request was made and \
                   that the remote command has not ended, which is the state the run model waits in",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_batch_cancelling,
        ready: batch_cancelling_ready,
    },
    Scenario {
        id: "menu-tab",
        title: "菜单 · 标签右键菜单",
        category: Category::Overlay,
        fixture: "a saved host's display-only terminal ended the way a lost connection ends, \
                  with its tab's right-click menu opened by the build",
        evidence: "shows the shared menu card: the reconnect entry first, the commands with \
                   their icons and shortcuts, the colour row and the disabled moves; no entry \
                   was pressed and no connection was made",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_tab_menu,
        ready: tab_menu_ready,
    },
    Scenario {
        id: "menu-host",
        title: "菜单 · 主机右键菜单",
        category: Category::Overlay,
        fixture: "six saved hosts, with the first one's right-click menu opened by the build",
        evidence: "shows the shared menu card over the hosts page and its danger entry; \
                   nothing was connected, copied or deleted",
        start: || page(Destination::Hosts),
        prepare: seed_hosts,
        install: show_host_menu,
        ready: host_menu_ready,
    },
    Scenario {
        id: "menu-files-more",
        title: "菜单 · 文件工具栏更多",
        category: Category::Overlay,
        fixture: "one simulated remote session answered from fixture listings, with the toolbar menu opened by the build",
        evidence: "shows the commands the two rows above the list leave to the menu; none of them ran",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            let id = view.active_session().ok_or("missing file session")?;
            view.capture_open_files_more(
                id,
                gpui::point(gpui::px(FILES_MENU_AT.0), gpui::px(FILES_MENU_AT.1)),
                cx,
            );
            Ok(())
        },
        ready: files_menu_ready,
    },
    Scenario {
        id: "menu-files",
        title: "菜单 · 文件右键菜单",
        category: Category::Overlay,
        fixture: "both file columns answered from fixture listings, with the menu of one \
                  server file opened by the build",
        evidence: "shows the shared menu card over the file view and its danger entry; \
                   nothing was transferred, renamed or deleted",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: show_files_menu,
        ready: files_menu_ready,
    },
    Scenario {
        id: "menu-terminal",
        title: "菜单 · 终端右键菜单",
        category: Category::Overlay,
        fixture: "the local terminal fed with the transcript fixture, with its right-click \
                  menu opened by the build",
        evidence: "shows the shared menu card over the grid with the shortcuts in force and \
                   copy unavailable while nothing is selected; nothing was copied or pasted",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_menu,
        ready: terminal_menu_ready,
    },
    Scenario {
        id: "terminal-sixel-image",
        title: "终端 · Sixel 内联图像",
        category: Category::Overlay,
        fixture: "the local terminal fed with the transcript fixture and a 160 x 96 Sixel \
                  image in eight colour bands, followed by a prompt",
        evidence: "shows the image placed at the cursor with the prompt below it; the \
                   image is drawn by the terminal itself, not by a real program",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_image,
        ready: terminal_image_ready,
    },
    Scenario {
        id: "terminal-kitty-image",
        title: "终端 · Kitty 图形协议图像",
        category: Category::Overlay,
        fixture: "the local terminal fed with the transcript fixture, a 160 x 96 RGBA \
                  image sent with the Kitty graphics protocol, and a colour strip placed \
                  under a line of text with z < 0, followed by a prompt",
        evidence: "shows the image placed at the cursor with the prompt below it and the \
                   strip behind the letters of its line; the images are drawn by the \
                   terminal itself, not by a real program",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_kitty_image,
        ready: terminal_kitty_image_ready,
    },
    Scenario {
        id: "terminal-osc8-link",
        title: "终端 · OSC 8 超链接悬停",
        category: Category::Overlay,
        fixture: "the local terminal fed with the transcript fixture and one line whose \
                  `run #4821` is an OSC 8 link, hovered by the build",
        evidence: "shows the hovered link underlined and its target in the corner hint; \
                   nothing was opened, and Ctrl/Cmd-click behaviour is covered by tests",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_terminal_link,
        ready: terminal_link_ready,
    },
    Scenario {
        id: "menu-shell",
        title: "菜单 · 新建标签下拉菜单",
        category: Category::Overlay,
        fixture: "the local terminal with the header's shell menu opened by the build; the \
                  shells listed are the ones this machine reports",
        evidence: "shows the shared menu card hanging from its control, its headings and the \
                   current shell's check; no shell was started",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_shell_menu,
        ready: shell_menu_ready,
    },
    Scenario {
        id: "menu-session-more",
        title: "菜单 · 会话更多菜单（分层）",
        category: Category::Overlay,
        fixture: "local transcript and the session menu at the bottom of the workspace",
        evidence: "shows the snippets, session log, transfers and display submenus with \
                   command history, batch tasks and focus mode between them, then the font \
                   size and Close session. No submenu is open",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: show_session_more,
        ready: session_more_ready,
    },
    Scenario {
        id: "menu-session-more-paste",
        title: "菜单 · 右键粘贴时的会话更多菜单",
        category: Category::Overlay,
        fixture: "local transcript, the right button set to paste, and the session menu open",
        evidence: "shows Find and Split, which are otherwise in the right-click menu",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            view.set_terminal_right_click(crate::app::terminal::TerminalRightClick::Paste, cx);
            show_session_more(view, window, cx)
        },
        ready: session_more_ready,
    },
    Scenario {
        id: "monitor-row-menu",
        title: "监控 · 容器行右键菜单",
        category: Category::Overlay,
        fixture: "the docked monitor's container fixture with the menu of its first row open",
        evidence: "shows the commands of a row over its open details. No container was asked",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal(view, window, cx)?;
            view.capture_monitor_state(crate::app::monitor::MonitorTab::Containers, false, cx)?;
            view.capture_monitor_row_menu(window, cx);
            Ok(())
        },
        ready: |view, _| {
            view.capture_monitor_ready(crate::app::monitor::MonitorTab::Containers, false)
        },
    },
    Scenario {
        id: "ai-shared-dock",
        title: "AI · 与文件共用停靠列",
        category: Category::Terminal,
        fixture: "one simulated remote session with its files behind an idle AI panel",
        evidence: "shows the tools' icons and the conversation's title in one header row",
        start: || page(Destination::LocalShells),
        prepare: seed_hosts,
        install: |view, window, cx| {
            show_files(view, window, cx)?;
            view.capture_ai_shared_dock(cx);
            Ok(())
        },
        ready: files_ready,
    },
    Scenario {
        id: "menu-session-split",
        title: "菜单 · 远程桌面的拆分子菜单",
        category: Category::Overlay,
        fixture: "a display-only RDP surface with the split commands of its session menu open; \
                  no server was dialled",
        evidence: "shows the session identity and the split submenu beside its parent, which only \
                   a remote desktop has: a terminal splits from its right-click menu",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_desktop_toolbar_cursor(view, window, cx)?;
            view.capture_open_session_more(true, window, cx)
        },
        ready: |view, cx| {
            desktop_live_ready(view, cx)?;
            if !view.session_more_open() {
                return Err("waiting for the session menu".to_owned());
            }
            Ok(())
        },
    },
    Scenario {
        id: "drawer-blocks",
        title: "工作区 · 命令块与执行结果",
        category: Category::Terminal,
        fixture: "a display-only transcript with seven complete commands and a multi-line failure",
        evidence: "shows the selected failure, filters and command actions without starting any processes",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            let mut content = Vec::new();
            for (command, output) in [
                ("git status --short", " M Cargo.toml"),
                ("git diff --stat", "1 file changed"),
                ("cargo fmt --check", ""),
                ("cargo check --locked", "Finished in 3.6s"),
                ("cargo build --locked", "Finished in 10.3s"),
                ("cargo test -p shellune-core", "test result: ok. 84 passed"),
            ] {
                content.extend(capture_block_bytes(command, output, "133;D;0"));
            }
            content.extend(capture_block_bytes("cargo test --workspace --all-features",
                "running 7 tests\r\ntest display::time ... ok\r\ntest display::column ... FAILED\r\n\r\n  left: 8\r\n right: 10\r\n\r\ntest result: FAILED. 6 passed; 1 failed", "133;D;1"));
            add_session(view, window, cx, SHOT_SHELL, &content)?;
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Blocks, cx);
            Ok(())
        },
        ready: |view, cx| {
            capture_terminal_present(view, cx)?;
            if view
                .pane()
                .is_some_and(|pane| pane.read(cx).recent_command_blocks(7).0 >= 7)
            {
                Ok(())
            } else {
                Err("waiting for the seven command blocks".to_owned())
            }
        },
    },
    Scenario {
        id: "drawer-blocks-empty",
        title: "工作区 · 未报告命令块",
        category: Category::Terminal,
        fixture: "a terminal transcript with no shell integration markers",
        evidence: "shows how to recognize a session without a command report",
        start: || page(Destination::LocalShells),
        prepare: nothing,
        install: |view, window, cx| {
            show_terminal(view, window, cx)?;
            view.capture_open_bottom_drawer(crate::app::workbench::BottomDrawerTab::Blocks, cx);
            Ok(())
        },
        ready: terminal_ready,
    },
    Scenario {
        id: "command-history",
        title: "工作区 · 命令历史",
        category: Category::Overlay,
        fixture: "the local terminal under the command history, five commands written to an \
                  isolated command-history.json with fixed results and ages",
        evidence: "shows each command with its host and age, a selected failure, the \
                   preview and the destination of a possible insert. No command ran",
        start: || page(Destination::LocalShells),
        prepare: seed_command_history,
        install: show_command_history,
        ready: |view, cx| dialog_rows_ready(view, cx, 5),
    },
    Scenario {
        id: "command-history-empty",
        title: "工作区 · 命令历史无匹配",
        category: Category::Overlay,
        fixture: "isolated history with a filter that excludes all five commands",
        evidence: "shows the empty list and the action that resets search and both filters",
        start: || page(Destination::LocalShells),
        prepare: seed_command_history,
        install: |view, window, cx| {
            show_command_history(view, window, cx)?;
            view.capture_history_filter("no matching host", false, cx);
            Ok(())
        },
        ready: |view, cx| dialog_rows_ready(view, cx, 0),
    },
    Scenario {
        id: "command-history-clear",
        title: "工作区 · 确认清空全部历史",
        category: Category::Overlay,
        fixture: "five commands in an isolated store with only one matching the active query",
        evidence: "shows the scope of clearing and the default cancel action. No deletion occurred",
        start: || page(Destination::LocalShells),
        prepare: seed_command_history,
        install: |view, window, cx| {
            show_command_history(view, window, cx)?;
            view.capture_history_filter("restart", true, cx);
            Ok(())
        },
        ready: |view, cx| dialog_rows_ready(view, cx, 1),
    },
    Scenario {
        id: "keyword-highlights",
        title: "弹窗 · 关键词高亮列表",
        category: Category::Overlay,
        fixture: "the local terminal under the keyword highlights, four rules written to \
                  isolated preferences, one of them off",
        evidence: "shows each rule in the colour the terminal draws it in, with its switch",
        start: || page(Destination::LocalShells),
        prepare: seed_highlights,
        install: show_highlights,
        ready: |view, cx| dialog_rows_ready(view, cx, 4),
    },
    Scenario {
        id: "keyword-highlight-edit",
        title: "弹窗 · 编辑关键词高亮",
        category: Category::Overlay,
        fixture: "the keyword-highlights rules with the first one open in the editor",
        evidence: "shows the match, its preview, the named colours and the folded Advanced \
                   part; nothing was saved",
        start: || page(Destination::LocalShells),
        prepare: seed_highlights,
        install: show_highlight_editor,
        ready: |view, cx| dialog_rows_ready(view, cx, 4),
    },
    Scenario {
        id: "ai-diagnostics",
        title: "AI · 长表格与结语",
        category: Category::Overlay,
        fixture: "a static diagnostic reply with code, a table and two wrapped conclusions",
        evidence: "checks the final lines and the gap above the composer at laptop width",
        start: || page(Destination::Hosts),
        prepare: |root| seed_diagnostics(root, false),
        install: show_ai_conversation,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Conversation, false, 2)
        },
    },
    chat_overlay!("models", "模型列表", Models, false),
    chat_overlay!("models-manage", "从聊天管理模型", Providers, false),
    chat_overlay!("models-add", "从聊天添加提供商", AddProvider, false),
    chat_overlay!("models-catalog", "检索提供商模型", ProviderCatalog, false),
    chat_overlay!("models-leave", "未保存的提供商", LeaveProvider, false),
    chat_overlay!("models-failure", "测试连接失败", ProbeFailed, false),
    chat_overlay!("attach", "添加上下文", Attach, false),
    chat_overlay!("attach-side", "终端附加上下文", Attach, true),
    chat_overlay!("preview", "发送前预览", Preview, false),
    chat_overlay!("preview-file", "远程文件发送前预览", PreviewFile, true),
    chat_overlay!("preview-loading", "多附件与读取中", Loading, false),
    chat_overlay!("slash", "斜杠命令", Slash, false),
    chat_overlay!("mention", "引用上下文", Mention, false),
    chat_overlay!("mention-side", "终端引用上下文", Mention, true),
    chat_overlay!("monitor-samples", "选择监控快照", MonitorSamples, true),
    chat_overlay!("reply-menu", "回复操作", Reply, false),
    chat_overlay!("question-menu", "问题操作", Question, false),
    chat_overlay!("code-menu", "代码操作", Code, false),
    chat_overlay!("delete", "删除对话", Delete, false),
    chat_overlay!("regenerate", "重试较早回复", Regenerate, false),
    chat_overlay!("review-command", "终端命令审批", Command, true),
    chat_overlay!("review-danger", "高危命令审批", Danger, true),
    chat_overlay!("review-file", "单个文件审批", File, true),
    chat_overlay!("review-files", "多文件审批", Files, true),
    chat_overlay!("review-sessions", "跨会话写入审批", Sessions, true),
    ai_diagnostics!("tools", "追问与工具记录", Conversation, 4),
    ai_diagnostics!("expanded", "展开工具记录", Activity, 4),
    ai_diagnostics!("live", "生成时继续输入", Drafting, 3),
    ai_diagnostics!("usage", "上下文与用量", Usage, 4),
    ai_diagnostics!("mcp", "对话可用的外部工具", ExternalMcp, 4),
    Scenario {
        id: "ai-table",
        title: "AI · 中文表格回复（3 列与 4 列）",
        category: Category::Overlay,
        fixture: "the fixed first turn plus a static answer holding a three-column and a \
                  four-column table of 10-30 character Chinese cells, from isolated \
                  ai_history.json",
        evidence: "shows each column kept at its content's least width and the table \
                   scrolling sideways instead of stacking characters; static text, not a \
                   model response",
        start: || page(Destination::Hosts),
        prepare: seed_ai_table,
        install: show_ai_conversation,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Conversation, false, 4)
        },
    },
    Scenario {
        id: "ai-table-reader",
        title: "AI · 放大查看回复中的表格",
        category: Category::Overlay,
        fixture: "the last table from the static AI reply in the side panel",
        evidence: "shows an expanded four-column table over the terminal and the original conversation",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_table,
        install: |view, window, cx| {
            show_ai_side(view, window, cx)?;
            view.capture_table_reader(AI_TABLE_REPLY, window, cx)
        },
        ready: |view, _| {
            (view.capture_overlay() == Some("table-reader"))
                .then_some(())
                .ok_or("no expanded table".to_owned())
        },
    },
    Scenario {
        id: "ai-table-side",
        title: "AI · 侧栏中的中文表格",
        category: Category::Terminal,
        fixture: "one display-only terminal session with the docked AI side panel holding the \
                  ai-table conversation at the regular window size",
        evidence: "shows the same tables at the docked panel's width, where they scroll \
                   sideways; no PTY, model or request ran",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_table,
        install: show_ai_side,
        ready: |view, _cx| {
            view.capture_ai_state_ready(crate::app::ai::AiCaptureState::Conversation, true, 4)
        },
    },
    Scenario {
        id: "startup-settings",
        title: "启动 · 阶段 1 设置与主题",
        category: Category::Startup,
        fixture: "an empty data directory; the window built and then held on its start with \
                  no stage behind it, the brand drawn in its final place",
        evidence: "shows the start page while stage 1 (settings and theme) runs: the live \
                   caption, the logo and name, an empty bar and the stage's caption; the \
                   entrance, the easing of the bar and the fade into the page are motion a \
                   still frame cannot show",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: hold_startup_settings,
        ready: splash_ready,
    },
    Scenario {
        id: "startup-hosts",
        title: "启动 · 阶段 2 主机簿与已知主机",
        category: Category::Startup,
        fixture: "an empty data directory; the window held on its start with stage 1 behind it",
        evidence: "shows the bar at a quarter and stage 2's caption (hosts and known servers)",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: hold_startup_hosts,
        ready: splash_ready,
    },
    Scenario {
        id: "startup-workspace",
        title: "启动 · 阶段 3 转发、分组与工作区",
        category: Category::Startup,
        fixture: "an empty data directory; the window held on its start with stages 1 and 2 \
                  behind it",
        evidence: "shows the bar at half and stage 3's caption (forwards, groups and workspace)",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: hold_startup_workspace,
        ready: splash_ready,
    },
    Scenario {
        id: "startup-interface",
        title: "启动 · 阶段 4 准备界面",
        category: Category::Startup,
        fixture: "an empty data directory; the window held on its start with stages 1 to 3 \
                  behind it",
        evidence: "shows the current startup stage and the actions available in that state",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: hold_startup_interface,
        ready: splash_ready,
    },
    Scenario {
        id: "startup-failed",
        title: "启动 · 阶段失败",
        category: Category::Startup,
        fixture: "an empty data directory; the window held on its start, stopped on stage 2 \
                  with a fixed reason naming hosts.json (nothing was really read)",
        evidence: "shows the current startup stage and the actions available in that state",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: hold_startup_failed,
        ready: splash_ready,
    },
    Scenario {
        id: "design-catalog",
        title: "设计 · 组件清单",
        category: Category::Design,
        fixture: "no data; the window draws the component catalogue (src/app/catalog.rs) \
                  instead of a page, with fixed English sample words",
        evidence: "shows every shared component in its states on the token v2 palette, in one \
                   tall window: buttons, fields, search, choices, labels, banners, progress, \
                   skeleton, sidebar, list rows, menu, toast and status card, then the page \
                   ground with its cards, tabs, table, figures and chart colours; hover is \
                   drawn from the hovered face rather than a pointer, the indeterminate bar \
                   is the still form a capture's reduced motion draws, and nothing on the \
                   page is wired to an action",
        start: || page(Destination::Hosts),
        prepare: nothing,
        install: show_catalog,
        ready: catalog_ready,
    },
    // Multi-density IDE workbench verification matrix (R1-R10).
    Scenario {
        id: "workbench-home-1080p",
        title: "工作台 · 首页（1920×1080 @ 100%）",
        category: Category::Home,
        fixture: "24 saved hosts in nested groups at 1920x1080 with Auto density and unified left sidebar",
        evidence: "shows single-sidebar Home layout with zero double-sidebar stacking at 1080p; no host was dialled",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: no_state,
        ready: home_hosts_ready,
    },
    Scenario {
        id: "workbench-home-compact-1080p",
        title: "工作台 · 首页紧凑密度（1920×1080 @ 100% 字号）",
        category: Category::Home,
        fixture: "24 saved hosts at 1920x1080 with explicit Compact UI density and 100% text scale",
        evidence: "shows tightened chrome/rows with unchanged body text size (R1); no host was dialled",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: no_state,
        ready: home_hosts_ready,
    },
    Scenario {
        id: "workbench-home-1536",
        title: "工作台 · 首页（1536×864 模拟 1080p@125%）",
        category: Category::Home,
        fixture: "24 saved hosts at 1536x864 logical resolution (1080p @ 125% scale) with Auto density",
        evidence: "shows adaptive density Home layout with unified sidebar and host list inside 1536x864",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: no_state,
        ready: home_hosts_ready,
    },
    Scenario {
        id: "workbench-home-2560",
        title: "工作台 · 首页（2560×1440 宽屏）",
        category: Category::Home,
        fixture: "24 saved hosts at 2560x1440 logical resolution with Auto density",
        evidence: "shows wide-screen Home layout utilizing horizontal space cleanly without awkward gutters",
        start: || page(Destination::Hosts),
        prepare: seed_home,
        install: no_state,
        ready: home_hosts_ready,
    },
    Scenario {
        id: "workbench-terminal-1080p",
        title: "工作台 · 终端多面板并存与底部抽屉（1920×1080）",
        category: Category::Terminal,
        fixture: "display-only terminal with concurrent Monitor + AI right dock (SideBySide) and Blocks bottom drawer at 1920x1080; polling frozen",
        evidence: "shows concurrent multi-panel right dock, non-blocking bottom drawer, and unified bottom status bar at 1080p; no PTY or network ran",
        start: || page(Destination::LocalShells),
        prepare: seed_ai_history,
        install: show_workbench_terminal_1080p,
        ready: |view, cx| {
            terminal_ready(view, cx)?;
            view.capture_workbench_ready(None, 2, true)
        },
    },
    Scenario {
        id: "workbench-terminal-1536",
        title: "工作台 · 终端快速主机树与监控（1536×864）",
        category: Category::Terminal,
        fixture: "display-only terminal with Quick Host Tree expanded and Monitor docked beside it at 1536x864; polling frozen",
        evidence: "shows terminal Quick Host Tree beside Monitor and unified bottom bar at 1080p@125% logical viewport",
        start: || page(Destination::LocalShells),
        prepare: seed_home,
        install: show_workbench_terminal_1536,
        ready: |view, cx| {
            terminal_ready(view, cx)?;
            view.capture_workbench_ready(
                Some(crate::app::workbench::WorkbenchLeftMode::Expanded),
                1,
                false,
            )
        },
    },
    Scenario {
        id: "workbench-terminal-2560",
        title: "工作台 · 终端全开工作台（2560×1440）",
        category: Category::Terminal,
        fixture: "display-only terminal with Quick Host Tree, concurrent Monitor + AI right dock, and Blocks bottom drawer at 2560x1440; polling frozen",
        evidence: "shows full IDE workbench layout at 2560x1440 with zero overlap or clipping; no PTY or network ran",
        start: || page(Destination::LocalShells),
        prepare: |root| {
            seed_home(root)?;
            seed_ai_history(root)
        },
        install: show_workbench_terminal_2560,
        ready: |view, cx| {
            terminal_ready(view, cx)?;
            view.capture_workbench_ready(
                Some(crate::app::workbench::WorkbenchLeftMode::Expanded),
                2,
                true,
            )
        },
    },
    Scenario {
        id: "workbench-settings-1536",
        title: "工作台 · 设置外观与密度（1536×864）",
        category: Category::Settings,
        fixture: "default preferences on Settings Appearance at 1536x864 with unified left sidebar",
        evidence: "shows unified Settings sidebar and independent Interface Density + Text Size controls at 1080p@125%",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: no_state,
        ready: settings_ready,
    },
    Scenario {
        id: "workbench-settings-2560",
        title: "工作台 · 设置宽屏容器（2560×1440）",
        category: Category::Settings,
        fixture: "default preferences on Settings Appearance at 2560x1440 with expanded wide-screen canvas",
        evidence: "shows Settings canvas expanding cleanly on 2560x1440 without wasted gutters",
        start: || page(Destination::Settings),
        prepare: nothing,
        install: no_state,
        ready: settings_ready,
    },
];

/// Applies a shot's palette, language, adaptive density, text size and motion, then the
/// scenario's own state, in that order: a scenario that opens a tool has to open it with
/// the language the shot is drawn in.
pub fn install(
    scenario: &Scenario,
    variant: Variant,
    view: &mut ShelluneView,
    window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.set_capture_theme(variant.theme, cx);
    view.set_capture_locale(variant.locale, cx);
    view.set_capture_density(variant.density, cx);
    view.set_capture_zoom(variant.zoom, cx);
    view.set_capture_motion(Motion::Reduced, cx);
    if let Some(preset) = more::preset_of(scenario.id) {
        view.capture_theme_preset(preset, cx);
    }
    (scenario.install)(view, window, cx)?;
    view.capture_session_metrics();
    Ok(())
}

// ---------------------------------------------------------------------------
// Batch tasks (R19, R21)
// ---------------------------------------------------------------------------

/// The gate of the run a batch scenario started, kept alive for the shot.
///
/// It lives beside the scenarios because the capture takes its frame after install has
/// returned: a gate dropped at the end of install would let every held command end before
/// the shot, and the page would show a finished run where a running one belongs.
static BATCH_GATE: std::sync::Mutex<Option<BatchGate>> = std::sync::Mutex::new(None);

type BatchGate = crate::app::view::batch::fixture::Gate;

/// The four hosts a batch shot runs on: the first four the fixture writes.
const BATCH_TARGETS: [&str; 4] = ["build-01", "api-02", "edge-03", "stage-01"];

/// Selects those hosts and opens the preview, with the commands a person would type.
fn open_batch(
    view: &mut ShelluneView,
    commands: &[&str],
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_batch_select(BATCH_TARGETS.len(), cx);
    view.capture_batch_preview(cx);
    view.capture_batch_commands(commands, cx)
}

/// Starts a run whose commands the fixture scripts, and keeps its gate for the shot.
fn start_batch(
    view: &mut ShelluneView,
    plan: crate::app::view::batch::fixture::Plan,
    cx: &mut Context<ShelluneView>,
) {
    let (_, gate) = view.capture_batch_start(plan, cx);
    let mut slot = match BATCH_GATE.lock() {
        Ok(slot) => slot,
        Err(poisoned) => poisoned.into_inner(),
    };
    *slot = Some(gate);
}

/// The gate of the run on screen, when the caller has to let a command end.
fn batch_gate() -> Option<BatchGate> {
    let mut slot = match BATCH_GATE.lock() {
        Ok(slot) => slot,
        Err(poisoned) => poisoned.into_inner(),
    };
    slot.take()
}

fn show_batch_preview(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    open_batch(view, &["uptime", "df -h /"], cx)
}

fn batch_preview_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Batch, SectionState::Populated)?;
    if view.capture_overlay() != Some("batch-preview") {
        return Err(format!(
            "the batch preview is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    if panel.target_count() != BATCH_TARGETS.len() {
        return Err(format!(
            "the preview covers {} host(s), not the {} the shot names",
            panel.target_count(),
            BATCH_TARGETS.len()
        ));
    }
    if panel.steps().len() != 2 {
        return Err(format!(
            "the preview holds {} step(s), not the two commands the shot writes",
            panel.steps().len()
        ));
    }
    Ok(())
}

fn show_batch_running(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    open_batch(view, &["uptime", "journalctl -u shellune -n 40"], cx)?;
    let finished = HostScript::new(vec![
        StepScript::ok(" 09:20:11 up 12 days,  load average: 0.08, 0.11, 0.09\n"),
        StepScript::ok("-- Journal begins --\nNov 12 09:14:03 shellune[418]: listening\n"),
    ]);
    let held = HostScript::new(vec![
        StepScript::ok(" 09:20:14 up 12 days,  load average: 0.12, 0.10, 0.09\n"),
        StepScript::holding("-- Journal begins --\nNov 12 09:15:41 shellune[421]: syncing\n"),
    ]);
    start_batch(
        view,
        Plan::new()
            .host(BATCH_TARGETS[0], finished.clone())
            .host(BATCH_TARGETS[1], finished)
            .host(BATCH_TARGETS[2], held.clone())
            .host(BATCH_TARGETS[3], held),
        cx,
    );
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel().run().is_some_and(|page| {
            page.run()
                .hosts()
                .iter()
                .filter(|host| host.state() == shellune_core::HostState::Succeeded)
                .count()
                >= 2
                && page.running_hosts() >= 2
        })
    });
    if !ready {
        return Err("the run never reached two finished hosts and two running ones".to_owned());
    }
    Ok(())
}

fn batch_running_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("batch-run") {
        return Err(format!(
            "the batch run page is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    let page = panel
        .run()
        .ok_or_else(|| "the batch run page is not on screen".to_owned())?;
    if page.state() != shellune_core::RunState::Running {
        return Err(format!("the run is {:?}, not running", page.state()));
    }
    if page.finished_hosts() < 2 || page.running_hosts() < 2 {
        return Err(format!(
            "the run reports {} finished and {} running host(s)",
            page.finished_hosts(),
            page.running_hosts()
        ));
    }
    Ok(())
}

fn show_batch_failed(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    open_batch(view, &["uptime", "deploy --check"], cx)?;
    let good = HostScript::new(vec![
        StepScript::ok(" 09:20:11 up 12 days\n"),
        StepScript::ok("release 0.4.0 is deployed\n"),
    ]);
    let failing = HostScript::new(vec![
        StepScript::ok(" 09:20:14 up 12 days\n"),
        StepScript::failing(3, "deploy: no such release: 0.4.1\n"),
    ]);
    start_batch(
        view,
        Plan::new()
            .host(BATCH_TARGETS[0], good.clone())
            .host(BATCH_TARGETS[1], failing)
            .host(BATCH_TARGETS[2], good.clone())
            .host(BATCH_TARGETS[3], good),
        cx,
    );
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel()
            .run()
            .is_some_and(crate::app::batch::BatchRunPage::is_finished)
    });
    if !ready {
        return Err("the run never finished".to_owned());
    }
    // This run is over, so its gate has nothing left to hold.
    let _ = batch_gate();
    Ok(())
}

fn batch_failed_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("batch-run") {
        return Err(format!(
            "the batch run page is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    let page = panel
        .run()
        .ok_or_else(|| "the batch run page is not on screen".to_owned())?;
    if !page.is_finished() {
        return Err("the run page still reports the run as going".to_owned());
    }
    if page.state() != shellune_core::RunState::Failed {
        return Err(format!("the run ended {:?}, not failed", page.state()));
    }
    if !page
        .selected()
        .and_then(|id| page.run().host(id))
        .is_some_and(|host| host.state() == shellune_core::HostState::Failed)
    {
        return Err("the result must open on a failed host".to_owned());
    }
    if !page.can_retry() {
        return Err("the page offers no retry for a run with a failure".to_owned());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The task centre (R11, R12, R13)
// ---------------------------------------------------------------------------

/// Builds one batch definition over the named saved hosts of the fixture.
fn batch_task(
    root: &Path,
    commands: &[&str],
    hosts: &[&str],
    name: Option<&str>,
) -> Result<shellune_core::BatchTask, String> {
    let book = HostStore::at(root)
        .load()
        .map_err(|error| format!("the host fixture could not be read: {error}"))?;
    let defaults = shellune_core::ConnectionDefaults::default();
    let mut targets = Vec::new();
    for wanted in hosts {
        let host = book
            .hosts()
            .iter()
            .find(|host| host.name() == *wanted)
            .ok_or_else(|| format!("the host fixture has no host {wanted}"))?;
        targets.push(
            shellune_core::BatchTarget::snapshot(host, defaults)
                .map_err(|error| format!("the target {wanted} is not valid: {error}"))?,
        );
    }
    let steps = shellune_core::BatchTask::steps_from_commands(
        commands.iter().map(|line| (*line).to_owned()),
    )
    .map_err(|error| format!("the commands are not valid steps: {error}"))?;
    let mut task = shellune_core::BatchTask::new(steps, targets, 2)
        .map_err(|error| format!("the task is not valid: {error}"))?;
    if let Some(name) = name {
        task.set_name(Some(name.to_owned()));
    }
    Ok(task)
}

/// Writes definitions as an earlier session would have left them.
fn seed_batch_library(root: &Path) -> Result<(), String> {
    seed_hosts(root)?;
    let store = shellune_storage::BatchStore::at(root);
    let mut book = store
        .load_tasks_upgrading()
        .map_err(|error| format!("the tasks file could not be read: {error}"))?;
    for (commands, hosts, name) in [
        (
            &["uptime", "df -h /"][..],
            &["build-01", "api-02", "edge-03", "stage-01"][..],
            Some("Nightly check"),
        ),
        (
            &["journalctl -u shellune -n 40 --no-pager"][..],
            &["stage-02", "lab-07"][..],
            Some("Tailing the journal"),
        ),
        (
            &["git fetch --all", "git status --short", "make check"][..],
            &["build-01"][..],
            None,
        ),
    ] {
        book.insert(batch_task(root, commands, hosts, name)?);
    }
    store
        .save_tasks(&book)
        .map_err(|error| format!("the tasks fixture could not be written: {error}"))
}

/// Appends one event to a run's log and folds it into the same run.
fn append_run_event(
    store: &shellune_storage::BatchStore,
    run: &mut shellune_core::BatchRun,
    seq: &mut u64,
    kind: shellune_core::BatchEventKind,
    at: u64,
) -> Result<(), String> {
    *seq += 1;
    store
        .append(run.id(), kind.clone(), at)
        .map_err(|error| format!("the run log could not be written: {error}"))?;
    run.apply(&shellune_core::BatchEvent::new(*seq, at, kind))
        .map_err(|error| format!("the run refused its own history: {error}"))
}

/// Writes stored runs: one that completed, one that ended with a failure and its log.
fn seed_batch_history(root: &Path) -> Result<(), String> {
    seed_hosts(root)?;
    let store = shellune_storage::BatchStore::at(root);
    for (commands, hosts, failed) in [
        (
            &["uptime", "df -h /"][..],
            &["build-01", "api-02"][..],
            false,
        ),
        (
            &["uptime", "deploy --check"][..],
            &["stage-01", "stage-02", "lab-07"][..],
            true,
        ),
    ] {
        let task = batch_task(root, commands, hosts, Some("Nightly check"))?;
        let confirmed = task
            .confirm(1_700_000_000)
            .map_err(|error| format!("the run fixture is not confirmable: {error}"))?;
        let mut run = shellune_core::BatchRun::planned(
            &confirmed,
            shellune_core::BatchRunId::new(),
            1_700_000_000,
        );
        let mut seq = 0u64;
        let host_ids: Vec<shellune_core::HostId> = run
            .hosts()
            .iter()
            .map(|host| host.target().host_id())
            .collect();
        append_run_event(
            &store,
            &mut run,
            &mut seq,
            shellune_core::BatchEventKind::RunStarted {
                hosts: host_ids.len(),
                steps: commands.len(),
                concurrency: 2,
            },
            1_700_000_000,
        )?;
        for (index, id) in host_ids.iter().copied().enumerate() {
            let at = 1_700_000_010 + index as u64 * 4;
            append_run_event(
                &store,
                &mut run,
                &mut seq,
                shellune_core::BatchEventKind::HostState {
                    host: id,
                    state: shellune_core::HostState::Running,
                },
                at,
            )?;
            for (step, command) in commands.iter().enumerate() {
                let step_at = at + step as u64;
                append_run_event(
                    &store,
                    &mut run,
                    &mut seq,
                    shellune_core::BatchEventKind::StepStarted {
                        host: id,
                        step: step as u32,
                    },
                    step_at,
                )?;
                let failure = failed && index == 1 && step == 1;
                append_run_event(
                    &store,
                    &mut run,
                    &mut seq,
                    shellune_core::BatchEventKind::Output {
                        host: id,
                        step: step as u32,
                        stream: if failure {
                            shellune_core::OutputStream::Stderr
                        } else {
                            shellune_core::OutputStream::Stdout
                        },
                        chunk: match (*command, failure) {
                            ("uptime", _) => {
                                " 09:20:11 up 12 days,  load average: 0.08\n".to_owned()
                            }
                            ("df -h /", _) => {
                                "/dev/nvme0n1p2  476G   98G  354G  22% /\n".to_owned()
                            }
                            (_, true) => "deploy: no such release: 0.4.1\n".to_owned(),
                            _ => "release 0.4.0 is deployed\n".to_owned(),
                        },
                    },
                    step_at + 1,
                )?;
                append_run_event(
                    &store,
                    &mut run,
                    &mut seq,
                    shellune_core::BatchEventKind::StepFinished {
                        host: id,
                        step: step as u32,
                        state: if failure {
                            shellune_core::StepState::Failed
                        } else {
                            shellune_core::StepState::Succeeded
                        },
                        exit: Some(if failure { 3 } else { 0 }),
                        detail: failure.then(|| "the command exited with status 3".to_owned()),
                    },
                    step_at + 2,
                )?;
            }
            let host_failed = failed && index == 1;
            append_run_event(
                &store,
                &mut run,
                &mut seq,
                shellune_core::BatchEventKind::HostFinished {
                    host: id,
                    state: if host_failed {
                        shellune_core::HostState::Failed
                    } else {
                        shellune_core::HostState::Succeeded
                    },
                    detail: host_failed.then(|| "the command exited with status 3".to_owned()),
                },
                at + 5,
            )?;
        }
        append_run_event(
            &store,
            &mut run,
            &mut seq,
            shellune_core::BatchEventKind::RunState {
                state: if failed {
                    shellune_core::RunState::Failed
                } else {
                    shellune_core::RunState::Completed
                },
            },
            1_700_000_100,
        )?;
        store
            .save_run(&run)
            .map_err(|error| format!("the run summary could not be written: {error}"))?;
    }
    Ok(())
}

/// Writes one run the last session left unfinished.
fn seed_batch_interrupted(root: &Path) -> Result<(), String> {
    seed_hosts(root)?;
    let store = shellune_storage::BatchStore::at(root);
    let task = batch_task(
        root,
        &["uptime", "df -h /"],
        &["build-01", "api-02", "edge-03"],
        Some("Nightly check"),
    )?;
    let confirmed = task
        .confirm(1_700_000_000)
        .map_err(|error| format!("the run fixture is not confirmable: {error}"))?;
    let mut run = shellune_core::BatchRun::planned(
        &confirmed,
        shellune_core::BatchRunId::new(),
        1_700_000_000,
    );
    let first = run.hosts()[0].target().host_id();
    let mut seq = 0u64;
    for (kind, at) in [
        (
            shellune_core::BatchEventKind::RunStarted {
                hosts: 3,
                steps: 2,
                concurrency: 2,
            },
            1_700_000_000,
        ),
        (
            shellune_core::BatchEventKind::HostState {
                host: first,
                state: shellune_core::HostState::Running,
            },
            1_700_000_004,
        ),
        (
            shellune_core::BatchEventKind::StepStarted {
                host: first,
                step: 0,
            },
            1_700_000_005,
        ),
        (
            shellune_core::BatchEventKind::Output {
                host: first,
                step: 0,
                stream: shellune_core::OutputStream::Stdout,
                chunk: " 09:20:11 up 12 days,  load average: 0.08\n".to_owned(),
            },
            1_700_000_006,
        ),
        (
            shellune_core::BatchEventKind::StepFinished {
                host: first,
                step: 0,
                state: shellune_core::StepState::Succeeded,
                exit: Some(0),
                detail: None,
            },
            1_700_000_007,
        ),
        (
            shellune_core::BatchEventKind::HostFinished {
                host: first,
                state: shellune_core::HostState::Failed,
                detail: Some("the connection was closed".to_owned()),
            },
            1_700_000_008,
        ),
    ] {
        append_run_event(&store, &mut run, &mut seq, kind, at)?;
    }
    store
        .save_run(&run)
        .map_err(|error| format!("the run summary could not be written: {error}"))
}

fn show_batch_library(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_batch_library(cx);
    Ok(())
}

fn batch_library_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Batch, SectionState::Populated)?;
    if view.capture_overlay() != Some("batch-library") {
        return Err(format!(
            "the saved tasks are not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let count = view.batch_panel().library().tasks().len();
    if count != 3 {
        return Err(format!(
            "the library lists {count} task(s), not the three saved"
        ));
    }
    Ok(())
}

fn show_batch_history(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_batch_history(cx);
    // The shot is about the run that carries a failure, which is the one with the exit
    // status, the reason and the output worth reading. The two fixtures are written in
    // the same second, so the order they are listed in is the store's, not the shot's:
    // every entry is tried and the first failed one is the one that is opened.
    let mut opened = false;
    for index in 0..8 {
        if !view.capture_batch_stored(index, cx) {
            break;
        }
        opened = true;
        let failed = view
            .batch_panel()
            .stored_summary()
            .is_some_and(|run| run.state() == shellune_core::RunState::Failed);
        if failed {
            break;
        }
    }
    if !opened {
        return Err("no stored run could be opened".to_owned());
    }
    Ok(())
}

fn show_batch_history_list(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    view.capture_batch_history(cx);
    Ok(())
}

fn batch_history_list_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Batch, SectionState::Populated)?;
    let panel = view.batch_panel();
    let listed = panel.history().entries().len();
    if panel.stored_summary().is_some() || listed != 2 {
        return Err(format!("the list of two runs is not shown: {listed}"));
    }
    Ok(())
}

fn batch_history_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    on_page(view, Destination::Batch, SectionState::Populated)?;
    if view.capture_overlay() != Some("batch-history") {
        return Err(format!(
            "the history is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    let run = panel
        .stored_summary()
        .ok_or_else(|| "no stored run is open".to_owned())?;
    if run.state() != shellune_core::RunState::Failed {
        return Err(format!("the open run ended {:?}, not failed", run.state()));
    }
    if run.hosts().len() != 3 {
        return Err(format!(
            "the open run has {} host(s), not the three the fixture wrote",
            run.hosts().len()
        ));
    }
    if panel.stored_detail_open().is_none() {
        return Err("the output of the chosen host was not read from the log".to_owned());
    }
    Ok(())
}

fn batch_interrupted_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("batch-history") {
        return Err(format!(
            "the history is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    let state = panel
        .stored_summary()
        .map(shellune_core::BatchRun::state)
        .ok_or_else(|| "no stored run is open".to_owned())?;
    if state != shellune_core::RunState::Interrupted {
        return Err(format!("the stored run is {state:?}, not interrupted"));
    }
    if panel.has_active_run() {
        return Err("a restart must not start a runner".to_owned());
    }
    Ok(())
}

fn asks_about_a_key(view: &ShelluneView) -> bool {
    view.batch_panel().run().is_some_and(|page| {
        let mut hosts = page.run().hosts().iter();
        hosts.any(|host| page.question(host.target().host_id()).is_some())
    })
}

/// Runs a reboot on a scripted host that comes back with another key.
fn show_batch_key_changed(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    view.capture_batch_select(1, cx);
    view.capture_batch_preview(cx);
    view.capture_batch_maintenance(&[shellune_core::MaintenanceStep::Reboot], cx);
    let boot = "7f3a1c52-0d4e-4b7a-9a63-2f1f6c0e8d11\n";
    let mut script = HostScript::new(vec![StepScript::ok(boot), StepScript::ok("")]);
    script.changed_key = true;
    start_batch(view, Plan::new().host(BATCH_TARGETS[0], script), cx);
    let ready = view.capture_batch_wait(cx, asks_about_a_key);
    if ready {
        Ok(())
    } else {
        let state = view.batch_panel().run().map(|page| page.state());
        Err(format!("the host never asked about its key: {state:?}"))
    }
}

fn show_batch_background(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    open_batch(view, &["journalctl -u shellune -f"], cx)?;
    let held = HostScript::new(vec![StepScript::holding(
        "Nov 12 09:15:41 shellune[421]: tailing the journal\n",
    )]);
    start_batch(view, Plan::new().every(&BATCH_TARGETS, held), cx);
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.running_hosts() == BATCH_TARGETS.len())
    });
    if !ready {
        return Err("the run never had every host inside its command".to_owned());
    }
    view.capture_batch_background(cx);
    Ok(())
}

fn batch_background_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay().is_some() {
        return Err(format!(
            "a background run must leave the page free: {:?}",
            view.capture_overlay()
        ));
    }
    let panel = view.batch_panel();
    if !panel.is_watching() {
        return Err("the run stopped when the page was left".to_owned());
    }
    let page = panel
        .run()
        .ok_or_else(|| "the run page was dropped by leaving".to_owned())?;
    if page.running_hosts() != BATCH_TARGETS.len() {
        return Err(format!(
            "{} host(s) are still running, not the four the shot names",
            page.running_hosts()
        ));
    }
    Ok(())
}

/// Starts a run every host is held inside, and leaves it there.
fn hold_every_host(view: &mut ShelluneView, cx: &mut Context<ShelluneView>) -> Result<(), String> {
    use crate::app::view::batch::fixture::{HostScript, Plan, StepScript};
    open_batch(view, &["journalctl -u shellune -f"], cx)?;
    let held = HostScript::new(vec![StepScript::holding(
        "Nov 12 09:15:41 shellune[421]: tailing the journal\n",
    )]);
    start_batch(view, Plan::new().every(&BATCH_TARGETS, held), cx);
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.running_hosts() == BATCH_TARGETS.len())
    });
    if !ready {
        return Err("the run never had every host inside its command".to_owned());
    }
    Ok(())
}

fn show_batch_paused(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    hold_every_host(view, cx)?;
    view.capture_batch_pause(cx);
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.state() == shellune_core::RunState::Paused)
    });
    if !ready {
        return Err("the run never reported the pause".to_owned());
    }
    Ok(())
}

fn batch_paused_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("batch-run") {
        return Err(format!(
            "the batch run page is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let page = view
        .batch_panel()
        .run()
        .ok_or_else(|| "the batch run page is not on screen".to_owned())?;
    if page.state() != shellune_core::RunState::Paused {
        return Err(format!("the run is {:?}, not paused", page.state()));
    }
    if page.running_hosts() != BATCH_TARGETS.len() {
        return Err("a pause must leave the commands that are running where they are".to_owned());
    }
    Ok(())
}

fn show_batch_cancelling(
    view: &mut ShelluneView,
    _window: &mut Window,
    cx: &mut Context<ShelluneView>,
) -> Result<(), String> {
    hold_every_host(view, cx)?;
    view.capture_batch_cancel(cx);
    let ready = view.capture_batch_wait(cx, |view| {
        view.batch_panel()
            .run()
            .is_some_and(|page| page.state() == shellune_core::RunState::Cancelling)
    });
    if !ready {
        return Err("the run never reported the cancel request".to_owned());
    }
    Ok(())
}

fn batch_cancelling_ready(view: &ShelluneView, _cx: &App) -> Result<(), String> {
    if view.capture_overlay() != Some("batch-run") {
        return Err(format!(
            "the batch run page is not the surface on screen: {:?}",
            view.capture_overlay()
        ));
    }
    let page = view
        .batch_panel()
        .run()
        .ok_or_else(|| "the batch run page is not on screen".to_owned())?;
    if page.state() != shellune_core::RunState::Cancelling {
        return Err(format!("the run is {:?}, not cancelling", page.state()));
    }
    if page.is_finished() {
        return Err("a cancelling run is not a finished one".to_owned());
    }
    Ok(())
}
