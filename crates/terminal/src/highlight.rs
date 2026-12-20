//! Colours for the parts of plain output a reader looks for.
//!
//! A server's banner, a log tail, `systemctl status`, `ip addr`, `docker ps` or a `ping`
//! says where something is, when it happened, and whether it went right or wrong in plain
//! text. Other SSH clients and log highlighters colour those tokens automatically; a
//! terminal that draws them in the same ink as everything else makes the reader scan
//! every character manually.
//!
//! Only text the program left in the default foreground is touched: a program that
//! coloured its own output keeps its colours, and the alternate screen (an editor, a
//! pager, `htop`) is never recoloured - its layout is the program's. Every highlight maps
//! to a slot in the ANSI palette so both dark and light terminal themes preserve contrast.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use alacritty_terminal::vte::ansi::Rgb;
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use shellune_core::{
    CustomHighlightRule, HighlightColorSlot, HighlightRuleId, HighlightRuleProblem, HighlightScope,
    MAX_CUSTOM_HIGHLIGHT_RULES, check_custom_highlight_rules,
};

use crate::palette::ANSI;

/// What a highlighted span is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An IPv4, IPv6 or MAC address, with an optional `:port` or `/prefix`.
    Address,
    /// An `http`, `https`, `ws`, `wss`, `ssh`, `ftp` or `sftp` link.
    Link,
    /// An ISO-8601, syslog, common-log or `HH:MM:SS` timestamp.
    Timestamp,
    /// A Unix or Windows filesystem path.
    Path,
    /// A UUID, hex memory pointer (`0x...`) or Git/Docker hex hash.
    Identifier,
    /// A word or HTTP 5xx code that says something failed.
    Failure,
    /// A word or HTTP 4xx code that says something needs attention or is degraded.
    Warning,
    /// A word or HTTP 2xx code that says something succeeded or is healthy.
    Success,
    /// A structured log level (`INFO`/`DEBUG`/`TRACE`), HTTP verb or HTTP 3xx code.
    Info,
    /// A size, latency, transfer rate or percentage metric.
    Metric,
}

impl Kind {
    /// The palette slot the span is drawn in.
    #[must_use]
    pub fn colour(self) -> Rgb {
        match self {
            Self::Address => ANSI[6],
            Self::Link => ANSI[4],
            Self::Timestamp => ANSI[8],
            Self::Path => ANSI[14],
            Self::Identifier => ANSI[5],
            Self::Failure => ANSI[1],
            Self::Warning => ANSI[3],
            Self::Success => ANSI[2],
            Self::Info => ANSI[12],
            Self::Metric => ANSI[11],
        }
    }
}

#[derive(Clone, Copy)]
enum MatchMode {
    /// Highlight the full regex match.
    Full,
    /// Highlight only a specific capture group (e.g. HTTP status code without its prefix).
    Capture(usize),
    /// Filesystem path: verify leading boundary and trim trailing sentence punctuation.
    PathToken,
    /// Long lowercase hex hash: require at least one digit and one hex letter `a-f`.
    HexHash,
}

struct Rule {
    kind: Kind,
    pattern: &'static str,
    regex: OnceLock<Regex>,
    mode: MatchMode,
}

struct Matcher {
    /// Single-pass DFA pre-filter over all rules so non-matching lines exit immediately
    /// and matching lines only invoke `find_iter`/`captures_iter` for triggered rules.
    set: RegexSet,
    rules: Vec<Rule>,
}

static MATCHER: LazyLock<Matcher> = LazyLock::new(|| {
    let specs: &[(Kind, MatchMode, &str)] = &[
        (
            Kind::Link,
            MatchMode::Full,
            r#"\b(?:https?|wss?|s?ftp|ssh)://[^\s<>"'`]+[^\s<>"'`.,;:!?)\]}]"#,
        ),
        (
            Kind::Address,
            MatchMode::Full,
            concat!(
                // IPv4, each octet 0-255, with an optional :port or /prefix.
                r"\b(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)",
                r"(?::\d{1,5}|/\d{1,2})?\b",
                // Bracketed IPv6 with port, e.g. [::1]:8080 or [fe80::1]:443.
                r"|\[(?:[0-9A-Fa-f]{0,4}:){2,7}[0-9A-Fa-f]{0,4}\]:\d{1,5}",
                // IPv6 written in full or with "::" - never a clock: a time has at
                // most two colons and no hex letters.
                r"|(?:\b[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){7}(?:/\d{1,3})?\b)",
                r"|(?:\b(?:[0-9A-Fa-f]{1,4}:){1,7}:(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6})?(?:/\d{1,3})?)",
                r"|(?:::(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6})(?:/\d{1,3})?\b)",
                // MAC addresses (colon or hyphen separated).
                r"|(?:\b(?:[0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}\b)",
                r"|(?:\b(?:[0-9A-Fa-f]{2}-){5}[0-9A-Fa-f]{2}\b)",
            ),
        ),
        (
            Kind::Timestamp,
            MatchMode::Full,
            concat!(
                // ISO-8601 date with optional time, fractional seconds and timezone.
                r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})?)?\b",
                // Nginx / Apache common log timestamp: 06/Dec/2026:05:00:04 +0000.
                r"|\b\d{2}/(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)/\d{4}:\d{2}:\d{2}:\d{2}(?: [+-]\d{4})?\b",
                // Syslog / journalctl / SSH login banner: Sun Nov 22 12:32:11 2026 or Dec  6 05:00:04.
                r"|\b(?:(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)\s+)?(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}(?:\s+\d{4})?\b",
                // Standalone 24-hour clock HH:MM:SS(.frac).
                r"|\b(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:[.,]\d{1,6})?\b",
            ),
        ),
        // A Python traceback names its file in quotes followed by the line:
        // `File "app/main.py", line 12`. Only the quoted path is the span.
        (
            Kind::Path,
            MatchMode::Capture(1),
            r#"\bFile "([^"<>\r\n]+)", line \d+"#,
        ),
        (
            Kind::Path,
            MatchMode::PathToken,
            concat!(
                r"(?:",
                // Unix absolute paths with at least two segments (/etc/hosts, /var/log/syslog).
                r"/(?:[A-Za-z0-9._~+-]+/)+[A-Za-z0-9._~+-]*",
                // Home or explicit relative Unix paths (~/.ssh/config, ./deploy.sh, ../env).
                r"|(?:\.{1,2}|~)/[A-Za-z0-9._~+/-]+",
                // Windows drive paths (C:\Users\admin\app.log).
                r#"|[A-Za-z]:\\(?:[^\s<>"'`|?*]+\\)*[^\s<>"'`|?*]+"#,
                // Bare relative paths (src/main.rs) whose last segment has a file
                // extension, so prose such as `read/write` or `10/20` is left alone.
                r"|[A-Za-z0-9_][A-Za-z0-9._-]*(?:/[A-Za-z0-9._~+-]+)*/[A-Za-z0-9._~+-]*\.[A-Za-z][A-Za-z0-9]{0,9}",
                // A bare file name only with a location (main.c:10:5); accepted
                // further only in compiler or stack-trace shapes, see `refine_path_span`.
                r"|[A-Za-z0-9_][A-Za-z0-9_.-]*\.[A-Za-z][A-Za-z0-9]{0,9}:\d+(?::\d+)?",
                r")",
                // An optional `:line` or `:line:col` location.
                r"(?::\d+(?::\d+)?)?",
            ),
        ),
        (
            Kind::Identifier,
            MatchMode::Full,
            r"\b(?:[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}|0[xX][0-9A-Fa-f]{4,16})\b",
        ),
        (Kind::Identifier, MatchMode::HexHash, r"\b[0-9a-f]{12,64}\b"),
        (
            Kind::Failure,
            MatchMode::Full,
            r"(?i)\b(?:error|errors|err|failed|failure|fail|fatal|critical|crit|emerg|emergency|alert|panic|exception|traceback|denied|refused|unreachable|timeout|timedout|oom|oomkilled|killed|segfault|corrupt|corrupted|unauthorized|forbidden|crash|crashed|crashloopbackoff|imagepullbackoff|errimagepull|evicted|aborted|dead|broken|invalid)\b",
        ),
        (
            Kind::Failure,
            MatchMode::Capture(1),
            r#"(?i)(?:HTTP/\d(?:\.\d)?["']?\s+|\b(?:status|code|http_status)\s*[=:]\s*)(5\d{2})\b"#,
        ),
        (
            Kind::Warning,
            MatchMode::Full,
            r"(?i)\b(?:warning|warnings|warn|deprecated|caution|retry|retrying|pending|degraded|skipped|inactive|disabled|stopped|offline|disconnected|unhealthy|terminating|containercreating|slow|false)\b",
        ),
        (
            Kind::Warning,
            MatchMode::Capture(1),
            r#"(?i)(?:HTTP/\d(?:\.\d)?["']?\s+|\b(?:status|code|http_status)\s*[=:]\s*)(4\d{2})\b"#,
        ),
        (
            Kind::Success,
            MatchMode::Full,
            r"(?i)\b(?:ok|success|succeeded|successful|passed|active|running|enabled|healthy|ready|connected|established|listening|accepted|allowed|online|completed|synced|true)\b",
        ),
        (
            Kind::Success,
            MatchMode::Capture(1),
            r#"(?i)(?:HTTP/\d(?:\.\d)?["']?\s+|\b(?:status|code|http_status)\s*[=:]\s*)(2\d{2})\b"#,
        ),
        (
            Kind::Info,
            MatchMode::Full,
            r"\b(?:INFO|NOTICE|GET|POST|PUT|DELETE|PATCH|HEAD|OPTIONS|(?i:debug|trace))\b",
        ),
        (
            Kind::Info,
            MatchMode::Capture(1),
            r#"(?i)(?:HTTP/\d(?:\.\d)?["']?\s+|\b(?:status|code|http_status)\s*[=:]\s*)(3\d{2})\b"#,
        ),
        (
            Kind::Metric,
            MatchMode::Full,
            r"\b\d+(?:\.\d+)?(?:%|\s?(?:[KMGTPE]i?B|kB|[KMGTPE]i|B/s|[KMGTPE]i?B/s|[KMGTPE]bps|Mbps|Gbps|Kbps|ms|us|µs|μs|ns)\b)",
        ),
    ];

    let set = RegexSet::new(specs.iter().map(|(_, _, pattern)| *pattern))
        .expect("valid highlight pattern set");
    let rules = specs
        .iter()
        .map(|(kind, mode, pattern)| Rule {
            kind: *kind,
            pattern,
            regex: OnceLock::new(),
            mode: *mode,
        })
        .collect();
    Matcher { set, rules }
});

/// Why an OSC 8 target is not opened (R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkRefusal {
    /// The target names a scheme outside http, https, mailto and file.
    Scheme(String),
    /// The target has no scheme, is empty, or holds whitespace or control characters.
    Malformed,
    /// A `file://` target names another computer; opening it would reach a network
    /// share or let the system run whatever it finds there.
    RemoteFile(String),
}

/// Decides whether an OSC 8 target may be opened (R1).
///
/// A program chooses these targets freely, and a link's text need not resemble it,
/// so only schemes whose handlers merely show something are allowed: web pages,
/// a mail draft, a file on this computer (`file:///path` or `file://localhost/path`).
/// A `file://` target naming another host is refused. Everything else - `javascript:`, a custom protocol
/// handler, a target without a scheme - is refused and named, never opened.
///
/// # Errors
///
/// Returns why the target is refused.
pub fn osc8_target_allowed(uri: &str) -> Result<(), LinkRefusal> {
    if uri.is_empty() || uri.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(LinkRefusal::Malformed);
    }
    let Some((scheme, rest)) = uri.split_once(':') else {
        return Err(LinkRefusal::Malformed);
    };
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'));
    if !valid_scheme {
        return Err(LinkRefusal::Malformed);
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" if is_openable_http_url(uri) => Ok(()),
        "http" | "https" => Err(LinkRefusal::Malformed),
        "mailto" if !rest.is_empty() => Ok(()),
        "file" => match rest.strip_prefix("//") {
            Some(authority_and_path) => {
                let host = authority_and_path
                    .split_once('/')
                    .map_or(authority_and_path, |(host, _)| host);
                if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
                    Ok(())
                } else {
                    Err(LinkRefusal::RemoteFile(host.to_owned()))
                }
            }
            None => Err(LinkRefusal::Malformed),
        },
        "mailto" => Err(LinkRefusal::Malformed),
        other => Err(LinkRefusal::Scheme(other.to_owned())),
    }
}

/// Whether `url` is an external web link safe to hand to the operating system (`http://` or `https://`).
///
/// Other schemes (`ssh://`, `ftp://`, `file://`, custom handlers) are deliberately refused so
/// terminal output can never trigger arbitrary local commands or protocol handlers.
#[must_use]
pub fn is_openable_http_url(url: &str) -> bool {
    let rest = if url
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        &url[7..]
    } else if url
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &url[8..]
    } else {
        return false;
    };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..host_end];
    !authority.is_empty()
        && authority.chars().any(|ch| ch.is_ascii_alphanumeric())
        && !url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Refines a candidate filesystem path token: verifies its leading delimiter boundary
/// and trims trailing sentence punctuation so paths inside prose or parentheses stay crisp.
fn refine_path_span(line: &str, range: Range<usize>) -> Option<Range<usize>> {
    let bytes = line.as_bytes();
    if range.start > 0 {
        let prev = bytes[range.start - 1];
        // `file:///home/me/app.js:3:7`, as Node prints ES module frames.
        let file_url = prev == b'/' && line[..range.start].ends_with("file://");
        if !file_url
            && !matches!(
                prev,
                b' ' | b'\t'
                    | b'('
                    | b'['
                    | b'{'
                    | b'"'
                    | b'\''
                    | b'='
                    | b':'
                    | b','
                    | b';'
                    | b'`'
                    | b'<'
            )
        {
            return None;
        }
    }
    let mut end = range.end;
    while end > range.start {
        if matches!(
            bytes[end - 1],
            b'.' | b','
                | b';'
                | b':'
                | b'!'
                | b'?'
                | b')'
                | b']'
                | b'}'
                | b'"'
                | b'\''
                | b'>'
                | b'`'
        ) {
            end -= 1;
        } else {
            break;
        }
    }
    let trimmed = &line[range.start..end];
    if trimmed.len() < 3 || !trimmed.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    if is_bare_file_name(trimmed) {
        // `example.com:8080` has the same shape as `main.c:10`, so a bare name
        // counts only with a column (`main.c:10:5`), a compiler's trailing colon
        // (`main_test.go:12: ...`) or inside a Java frame (`(Main.java:42)`).
        let (_, location) = split_location(trimmed);
        let (_, col) = location?;
        let followed_by_colon = bytes.get(end) == Some(&b':');
        let in_frame = range.start > 0 && bytes[range.start - 1] == b'(';
        if col.is_none() && !followed_by_colon && !in_frame {
            return None;
        }
    }
    Some(range.start..end)
}

/// Whether a path token is a plain file name, with no directory part.
fn is_bare_file_name(token: &str) -> bool {
    !token.contains(['/', '\\']) && !token.starts_with('~')
}

/// Splits a trailing `:line` or `:line:col` off a path token.
fn split_location(token: &str) -> (&str, Option<(u32, Option<u32>)>) {
    fn trailing_number(text: &str) -> Option<(&str, u32)> {
        let digits = text.len() - text.trim_end_matches(|ch: char| ch.is_ascii_digit()).len();
        if digits == 0 {
            return None;
        }
        let rest = text[..text.len() - digits].strip_suffix(':')?;
        let number = text[text.len() - digits..].parse().ok()?;
        Some((rest, number))
    }
    let Some((rest, last)) = trailing_number(token) else {
        return (token, None);
    };
    match trailing_number(rest) {
        Some((path, line)) if !path.is_empty() && !path.ends_with(':') => {
            (path, Some((line, Some(last))))
        }
        _ if !rest.is_empty() => (rest, Some((last, None))),
        _ => (token, None),
    }
}

/// A file path recognized in a line of output, with where in the file it points (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMatch {
    /// Bytes of the line the path and any `:line[:col]` cover: what a pointer hovers.
    pub range: Range<usize>,
    /// The path as written, without the location.
    pub path: String,
    /// The 1-based line the output points at, if any.
    pub line: Option<u32>,
    /// The 1-based column the output points at, if any.
    pub col: Option<u32>,
}

/// The file path covering byte `at` of `line`, if one was recognized there (R6).
///
/// The same recognition that colours paths is used, so a path is clickable exactly
/// where it is drawn as one; a link (`https://...`) is never a path. Whether the
/// path exists is for the caller to decide.
#[must_use]
pub fn path_at(line: &str, at: usize) -> Option<PathMatch> {
    let (range, kind) = spans(line)
        .into_iter()
        .find(|(range, _)| range.contains(&at))?;
    if kind != Kind::Path {
        return None;
    }
    path_match(line, range)
}

/// Every file path recognized in `line`, left to right (R6).
#[must_use]
pub fn paths(line: &str) -> Vec<PathMatch> {
    spans(line)
        .into_iter()
        .filter(|(_, kind)| *kind == Kind::Path)
        .filter_map(|(range, _)| path_match(line, range))
        .collect()
}

fn path_match(line: &str, range: Range<usize>) -> Option<PathMatch> {
    let token = &line[range.clone()];
    // Python: `File "x.py", line 12` - the location follows the quoted path.
    let python_line = line[range.end..]
        .strip_prefix("\", line ")
        .and_then(|rest| {
            let digits = rest.len()
                - rest
                    .trim_start_matches(|ch: char| ch.is_ascii_digit())
                    .len();
            rest[..digits].parse::<u32>().ok()
        })
        .filter(|_| line[..range.start].ends_with("File \""));
    let (path, location) = match python_line {
        Some(number) => (token, Some((number, None))),
        None => split_location(token),
    };
    if path.is_empty() {
        return None;
    }
    let (line_number, col) = match location {
        Some((line_number, col)) => (Some(line_number), col),
        None => (None, None),
    };
    Some(PathMatch {
        range,
        path: path.to_owned(),
        line: line_number,
        col,
    })
}

/// Whether `token` looks like a genuine Git/Docker hex hash rather than a pure decimal
/// number (e.g. file byte size) or pure word.
fn is_mixed_hex_hash(token: &str) -> bool {
    let mut has_digit = false;
    let mut has_hex_alpha = false;
    for byte in token.bytes() {
        if byte.is_ascii_digit() {
            has_digit = true;
        } else if matches!(byte, b'a'..=b'f') {
            has_hex_alpha = true;
        }
        if has_digit && has_hex_alpha {
            return true;
        }
    }
    false
}

/// The palette slot a trigger colour paints with (R3).
///
/// Taken from the ANSI palette, like the built-in highlights, so a light theme maps
/// it the same way and the match stays readable.
#[must_use]
pub fn trigger_colour(color: shellune_core::TriggerColor) -> Rgb {
    use shellune_core::TriggerColor;
    match color {
        TriggerColor::Red => ANSI[1],
        TriggerColor::Yellow => ANSI[3],
        TriggerColor::Green => ANSI[2],
        TriggerColor::Blue => ANSI[4],
        TriggerColor::Magenta => ANSI[5],
        TriggerColor::Cyan => ANSI[6],
    }
}

/// A highlight the user asked for with a trigger (R3).
///
/// It is drawn in the snapshot together with the built-in highlights and wins over
/// them where both match. Unlike those it does not depend on the "highlight
/// output" switch and paints text a program coloured itself too — the user named
/// this pattern on purpose. Like them, it never touches the alternate screen.
#[derive(Clone, Debug)]
pub struct UserHighlight {
    regex: Regex,
    colour: Rgb,
}

/// The longest compiled size a trigger pattern may have, so one rule cannot make
/// every frame slow.
const USER_PATTERN_SIZE_LIMIT: usize = 1 << 20;

impl UserHighlight {
    /// A highlight of `pattern` in `color`.
    ///
    /// # Errors
    ///
    /// Returns the regex error, for the trigger editor to show next to the pattern.
    pub fn new(pattern: &str, color: shellune_core::TriggerColor) -> Result<Self, regex::Error> {
        let regex = regex::RegexBuilder::new(pattern)
            .size_limit(USER_PATTERN_SIZE_LIMIT)
            .build()?;
        Ok(Self {
            regex,
            colour: trigger_colour(color),
        })
    }

    /// The highlights among `triggers`: enabled ones whose action is to highlight,
    /// in list order. A pattern that does not compile is skipped and returned with
    /// its trigger, so the list can mark it.
    pub fn from_triggers<'a>(
        triggers: impl IntoIterator<Item = &'a shellune_core::Trigger>,
    ) -> (Vec<Self>, Vec<(shellune_core::TriggerId, regex::Error)>) {
        let mut highlights = Vec::new();
        let mut failed = Vec::new();
        for trigger in triggers {
            let shellune_core::TriggerAction::Highlight { color } = trigger.action() else {
                continue;
            };
            if !trigger.enabled() {
                continue;
            }
            match Self::new(trigger.pattern(), *color) {
                Ok(highlight) => highlights.push(highlight),
                Err(error) => failed.push((trigger.id(), error)),
            }
        }
        (highlights, failed)
    }

    /// The colour the match is drawn in.
    #[must_use]
    pub fn colour(&self) -> Rgb {
        self.colour
    }

    /// The byte ranges of `line` this highlight paints, in order.
    pub fn matches<'a>(&'a self, line: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.regex
            .find_iter(line)
            .map(|hit| hit.range())
            .filter(|range| !range.is_empty())
    }
}

/// Maximum compiled size (in bytes) of a single custom highlight regex (R5).
pub const CUSTOM_HIGHLIGHT_REGEX_SIZE_LIMIT: usize = 256 * 1024;

/// Maximum compiled size (in bytes) of the combined custom highlight `RegexSet` (R5).
pub const CUSTOM_HIGHLIGHT_SET_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// The ANSI palette slot a [`HighlightColorSlot`] paints with (R5).
///
/// Mapped from the ANSI palette just like built-in and trigger highlights so dark
/// and light terminal themes preserve contrast.
#[must_use]
pub fn custom_highlight_colour(slot: HighlightColorSlot) -> Rgb {
    match slot {
        HighlightColorSlot::Red => ANSI[1],
        HighlightColorSlot::Yellow => ANSI[3],
        HighlightColorSlot::Green => ANSI[2],
        HighlightColorSlot::Blue => ANSI[4],
        HighlightColorSlot::Magenta => ANSI[5],
        HighlightColorSlot::Cyan => ANSI[6],
    }
}

/// Why a custom highlight rule or rule list failed save-time compilation (R5).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CustomHighlightCompileError {
    /// Domain metadata validation failed (empty name/pattern, too long, duplicate id, etc.).
    #[error("{0}")]
    Rule(#[from] HighlightRuleProblem),
    /// Regular expression syntax error.
    #[error("invalid regular expression: {reason}")]
    InvalidRegex {
        /// Offending rule identifier, when attributable to one rule.
        rule_id: Option<HighlightRuleId>,
        /// Concise one-line regex syntax error message.
        reason: String,
    },
    /// Compiled pattern or combined `RegexSet` exceeded the size limit.
    #[error("regular expression exceeds compiled size limit ({limit} bytes)")]
    PatternTooLarge {
        /// Offending rule identifier, when attributable to one rule.
        rule_id: Option<HighlightRuleId>,
        /// Enforced compiled size limit in bytes.
        limit: usize,
    },
}

fn one_line_regex_error(error: &regex::Error) -> String {
    let text = error.to_string();
    text.lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map_or_else(
            || text.clone(),
            |line| line.strip_prefix("error: ").unwrap_or(line).to_owned(),
        )
}

fn map_regex_error(
    rule_id: Option<HighlightRuleId>,
    error: &regex::Error,
) -> CustomHighlightCompileError {
    match error {
        regex::Error::CompiledTooBig(limit) => CustomHighlightCompileError::PatternTooLarge {
            rule_id,
            limit: *limit,
        },
        _ => CustomHighlightCompileError::InvalidRegex {
            rule_id,
            reason: one_line_regex_error(error),
        },
    }
}

fn compile_single_custom_rule(
    rule: &CustomHighlightRule,
) -> Result<(Regex, String), CustomHighlightCompileError> {
    rule.validate()?;
    let source = if rule.is_regex {
        rule.pattern.clone()
    } else {
        regex::escape(&rule.pattern)
    };
    let regex = RegexBuilder::new(&source)
        .case_insensitive(!rule.case_sensitive)
        .size_limit(CUSTOM_HIGHLIGHT_REGEX_SIZE_LIMIT)
        .dfa_size_limit(CUSTOM_HIGHLIGHT_REGEX_SIZE_LIMIT)
        .build()
        .map_err(|error| map_regex_error(Some(rule.id), &error))?;
    Ok((regex, source))
}

/// Validates and compile-checks one [`CustomHighlightRule`] before saving (R5).
///
/// Rejects metadata violations, invalid regular expressions, and patterns whose
/// compiled form exceeds [`CUSTOM_HIGHLIGHT_REGEX_SIZE_LIMIT`].
///
/// # Errors
///
/// Returns [`CustomHighlightCompileError`] describing why the rule cannot be saved.
pub fn validate_custom_highlight_rule(
    rule: &CustomHighlightRule,
) -> Result<(), CustomHighlightCompileError> {
    compile_single_custom_rule(rule).map(|_| ())
}

const _: () = assert!(
    MAX_CUSTOM_HIGHLIGHT_RULES <= u64::BITS as usize,
    "CompiledCustomRules bitmask assumes MAX_CUSTOM_HIGHLIGHT_RULES <= 64"
);

#[derive(Clone, Debug)]
struct CompiledCustomRule {
    id: HighlightRuleId,
    scope: HighlightScope,
    regex: Regex,
    colour: Rgb,
}

#[derive(Clone, Debug)]
struct PreparedCustomRule {
    compiled: CompiledCustomRule,
    source: String,
    case_sensitive: bool,
}

#[derive(Clone, Debug)]
struct CompiledRuleSet {
    set: RegexSet,
    /// Maps each pattern index in `set` back to its paint-order index in
    /// [`CompiledCustomRules::rules`].
    rule_indices: Vec<usize>,
}

fn build_custom_rule_set(
    patterns: &[&str],
    rule_indices: Vec<usize>,
    case_insensitive: bool,
) -> Result<Option<CompiledRuleSet>, CustomHighlightCompileError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let set = RegexSetBuilder::new(patterns)
        .case_insensitive(case_insensitive)
        .size_limit(CUSTOM_HIGHLIGHT_SET_SIZE_LIMIT)
        .dfa_size_limit(CUSTOM_HIGHLIGHT_SET_SIZE_LIMIT)
        .build()
        .map_err(|error| map_regex_error(None, &error))?;
    Ok(Some(CompiledRuleSet { set, rule_indices }))
}

/// Precompiled custom keyword / regex highlight rules (R5).
///
/// Both the [`RegexSet`] pre-filters (split by case sensitivity so patterns are
/// never rewritten with `(?i:...)` wrappers) and every active rule's [`Regex`]
/// are compiled eagerly with explicit size limits at construction time so the
/// terminal render path performs zero regex compilation.
///
/// Global rules are ordered ahead of session-scoped rules so session overrides
/// naturally take priority when both scopes are compiled together.
#[derive(Clone, Debug, Default)]
pub struct CompiledCustomRules {
    case_insensitive: Option<CompiledRuleSet>,
    case_sensitive: Option<CompiledRuleSet>,
    rules: Vec<CompiledCustomRule>,
}

impl CompiledCustomRules {
    /// An empty rule set that matches nothing.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Validates and precompiles all rules in `rules`, returning an error on the
    /// first invalid, duplicated, or oversized pattern.
    ///
    /// Disabled rules are still validated and compile-checked so invalid regexes
    /// cannot slip past save-time checks, but only enabled rules are included in
    /// the compiled [`RegexSet`] and active match list.
    ///
    /// # Errors
    ///
    /// Returns [`CustomHighlightCompileError`] if rule limits are exceeded, an
    /// identifier is duplicated, or any pattern fails regex compilation or
    /// exceeds the compiled size limit.
    pub fn compile(rules: &[CustomHighlightRule]) -> Result<Self, CustomHighlightCompileError> {
        check_custom_highlight_rules(rules)?;
        let mut global_enabled = Vec::new();
        let mut session_enabled = Vec::new();
        for rule in rules {
            let (regex, source) = compile_single_custom_rule(rule)?;
            if !rule.enabled {
                continue;
            }
            let entry = PreparedCustomRule {
                compiled: CompiledCustomRule {
                    id: rule.id,
                    scope: rule.scope,
                    regex,
                    colour: custom_highlight_colour(rule.color_slot),
                },
                source,
                case_sensitive: rule.case_sensitive,
            };
            match rule.scope {
                HighlightScope::Global => global_enabled.push(entry),
                HighlightScope::Session => session_enabled.push(entry),
            }
        }
        let mut ordered = global_enabled;
        ordered.extend(session_enabled);
        Self::from_ordered(ordered)
    }

    /// Validates and precompiles only the rules matching `scope`.
    ///
    /// # Errors
    ///
    /// Returns [`CustomHighlightCompileError`] if any rule in `scope` is invalid,
    /// duplicated, or exceeds compiled size limits.
    pub fn compile_for_scope(
        rules: &[CustomHighlightRule],
        scope: HighlightScope,
    ) -> Result<Self, CustomHighlightCompileError> {
        let scoped: Vec<CustomHighlightRule> = rules
            .iter()
            .filter(|rule| rule.scope == scope)
            .cloned()
            .collect();
        Self::compile(&scoped)
    }

    /// Compiles every valid rule from `rules`, skipping and reporting any invalid,
    /// duplicate, or oversized entries so one corrupted persisted rule cannot
    /// disable the remaining valid rules.
    #[must_use]
    pub fn compile_lossy(
        rules: &[CustomHighlightRule],
    ) -> (Self, Vec<(HighlightRuleId, CustomHighlightCompileError)>) {
        let mut seen = HashSet::with_capacity(rules.len().min(MAX_CUSTOM_HIGHLIGHT_RULES));
        let mut global_enabled = Vec::new();
        let mut session_enabled = Vec::new();
        let mut failed = Vec::new();
        let mut accepted = 0usize;

        for rule in rules {
            if accepted >= MAX_CUSTOM_HIGHLIGHT_RULES {
                failed.push((
                    rule.id,
                    CustomHighlightCompileError::Rule(HighlightRuleProblem::TooManyRules {
                        max: MAX_CUSTOM_HIGHLIGHT_RULES,
                    }),
                ));
                continue;
            }
            if !seen.insert(rule.id) {
                failed.push((
                    rule.id,
                    CustomHighlightCompileError::Rule(HighlightRuleProblem::DuplicateId {
                        id: rule.id,
                    }),
                ));
                continue;
            }
            match compile_single_custom_rule(rule) {
                Ok((regex, source)) => {
                    accepted += 1;
                    if !rule.enabled {
                        continue;
                    }
                    let entry = PreparedCustomRule {
                        compiled: CompiledCustomRule {
                            id: rule.id,
                            scope: rule.scope,
                            regex,
                            colour: custom_highlight_colour(rule.color_slot),
                        },
                        source,
                        case_sensitive: rule.case_sensitive,
                    };
                    match rule.scope {
                        HighlightScope::Global => global_enabled.push(entry),
                        HighlightScope::Session => session_enabled.push(entry),
                    }
                }
                Err(error) => failed.push((rule.id, error)),
            }
        }

        let mut ordered = global_enabled;
        ordered.extend(session_enabled);
        match Self::from_ordered(ordered.clone()) {
            Ok(compiled) => (compiled, failed),
            Err(_) => {
                // Combined set exceeded size limit: add rules greedily while keeping the
                // set under the limit and report each skipped rule.
                let mut kept: Vec<PreparedCustomRule> = Vec::new();
                let mut compiled = Self::empty();
                for candidate in ordered {
                    let rule_id = candidate.compiled.id;
                    kept.push(candidate);
                    match Self::from_ordered(kept.clone()) {
                        Ok(next) => compiled = next,
                        Err(error) => {
                            kept.pop();
                            failed.push((rule_id, error));
                        }
                    }
                }
                (compiled, failed)
            }
        }
    }

    fn from_ordered(ordered: Vec<PreparedCustomRule>) -> Result<Self, CustomHighlightCompileError> {
        if ordered.is_empty() {
            return Ok(Self::empty());
        }
        debug_assert!(ordered.len() <= MAX_CUSTOM_HIGHLIGHT_RULES);
        let mut ci_patterns: Vec<&str> = Vec::new();
        let mut ci_indices: Vec<usize> = Vec::new();
        let mut cs_patterns: Vec<&str> = Vec::new();
        let mut cs_indices: Vec<usize> = Vec::new();
        for (index, entry) in ordered.iter().enumerate() {
            if entry.case_sensitive {
                cs_patterns.push(entry.source.as_str());
                cs_indices.push(index);
            } else {
                ci_patterns.push(entry.source.as_str());
                ci_indices.push(index);
            }
        }
        let case_insensitive = build_custom_rule_set(&ci_patterns, ci_indices, true)?;
        let case_sensitive = build_custom_rule_set(&cs_patterns, cs_indices, false)?;
        let rules = ordered.into_iter().map(|entry| entry.compiled).collect();
        Ok(Self {
            case_insensitive,
            case_sensitive,
            rules,
        })
    }

    /// Whether no active custom rules are compiled.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Number of active compiled rules.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether at least one active rule belongs to `scope`.
    #[must_use]
    pub fn has_scope(&self, scope: HighlightScope) -> bool {
        self.rules.iter().any(|rule| rule.scope == scope)
    }

    /// Identifiers of active compiled rules in paint order (global before session).
    #[must_use]
    pub fn rule_ids(&self) -> Vec<HighlightRuleId> {
        self.rules.iter().map(|rule| rule.id).collect()
    }

    /// Visits every non-empty match across all triggered rules in paint order
    /// (global rules first, session rules second) without allocating.
    pub fn for_each_match(&self, line: &str, mut visit: impl FnMut(Range<usize>, Rgb)) {
        self.for_each_rule_match(line, |colour, regex| {
            for hit in regex.find_iter(line) {
                let range = hit.range();
                if !range.is_empty() {
                    visit(range, colour);
                }
            }
        });
    }

    /// All non-empty matches in `line`, in paint order (global before session).
    #[must_use]
    pub fn matches_line(&self, line: &str) -> Vec<(Range<usize>, Rgb)> {
        let mut found = Vec::new();
        self.for_each_match(line, |range, colour| found.push((range, colour)));
        found
    }

    /// Calls `visit` once per matched rule (in paint order) using the precompiled
    /// `RegexSet` pre-filters and precompiled per-rule `Regex`.
    pub(crate) fn for_each_rule_match(&self, line: &str, mut visit: impl FnMut(Rgb, &Regex)) {
        if self.rules.is_empty() || line.is_empty() {
            return;
        }
        let mut matched_mask: u64 = 0;
        if let Some(ci) = self.case_insensitive.as_ref() {
            let matched = ci.set.matches(line);
            if matched.matched_any() {
                for set_index in matched.iter() {
                    matched_mask |= 1u64 << ci.rule_indices[set_index];
                }
            }
        }
        if let Some(cs) = self.case_sensitive.as_ref() {
            let matched = cs.set.matches(line);
            if matched.matched_any() {
                for set_index in matched.iter() {
                    matched_mask |= 1u64 << cs.rule_indices[set_index];
                }
            }
        }
        while matched_mask != 0 {
            let index = matched_mask.trailing_zeros() as usize;
            matched_mask &= matched_mask - 1;
            let rule = &self.rules[index];
            visit(rule.colour, &rule.regex);
        }
    }
}

/// The highlighted spans of one line, as byte ranges, in order and without overlap.
///
/// Higher-priority categories win over inner tokens: a link wins over its host address
/// and path, a filesystem path wins over words or hashes inside it, and an address wins
/// over clock-like substrings inside IPv6/MAC notation.
#[must_use]
pub fn spans(line: &str) -> Vec<(Range<usize>, Kind)> {
    let mut found = Vec::new();
    spans_into(line, &mut found);
    found
}

pub(crate) fn spans_into(line: &str, found: &mut Vec<(Range<usize>, Kind)>) {
    found.clear();
    if line.is_empty() || line.bytes().all(|b| b.is_ascii_whitespace()) {
        return;
    }
    let matcher = &*MATCHER;
    let matched = matcher.set.matches(line);
    if !matched.matched_any() {
        return;
    }
    for rule_index in matched.iter() {
        let rule = &matcher.rules[rule_index];
        let regex = rule
            .regex
            .get_or_init(|| Regex::new(rule.pattern).expect("a valid highlight pattern"));
        // Regex iterators already yield disjoint matches within a rule.
        let prior = found.len();
        let mut push_non_overlapping = |range: Range<usize>, kind: Kind| {
            if !range.is_empty()
                && !found[..prior]
                    .iter()
                    .any(|(taken, _)| taken.start < range.end && range.start < taken.end)
            {
                found.push((range, kind));
            }
        };
        match rule.mode {
            MatchMode::Full => {
                for hit in regex.find_iter(line) {
                    push_non_overlapping(hit.range(), rule.kind);
                }
            }
            MatchMode::Capture(group) => {
                for captures in regex.captures_iter(line) {
                    if let Some(hit) = captures.get(group) {
                        push_non_overlapping(hit.range(), rule.kind);
                    }
                }
            }
            MatchMode::PathToken => {
                for hit in regex.find_iter(line) {
                    if let Some(range) = refine_path_span(line, hit.range()) {
                        push_non_overlapping(range, rule.kind);
                    }
                }
            }
            MatchMode::HexHash => {
                for hit in regex.find_iter(line) {
                    if is_mixed_hex_hash(hit.as_str()) {
                        push_non_overlapping(hit.range(), rule.kind);
                    }
                }
            }
        }
    }
    found.sort_unstable_by_key(|(range, _)| range.start);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(line: &str) -> Vec<(&str, Kind)> {
        spans(line)
            .into_iter()
            .map(|(range, kind)| (&line[range], kind))
            .collect()
    }

    #[test]
    fn an_address_and_timestamp_in_a_login_banner_are_found() {
        assert_eq!(
            kinds("Last login: Sun Nov 22 12:32:11 2026 from 103.100.176.124"),
            [
                ("Sun Nov 22 12:32:11 2026", Kind::Timestamp),
                ("103.100.176.124", Kind::Address),
            ],
            "the clock is a timestamp, never an address"
        );
    }

    #[test]
    fn ports_prefixes_ipv6_and_mac_belong_to_address() {
        assert_eq!(
            kinds("listen 0.0.0.0:22 and 10.0.0.0/8"),
            [("0.0.0.0:22", Kind::Address), ("10.0.0.0/8", Kind::Address)]
        );
        assert_eq!(
            kinds("inet6 fe80::1c2b:3aff:fe4d:5e6f/64 scope link"),
            [("fe80::1c2b:3aff:fe4d:5e6f/64", Kind::Address)]
        );
        assert_eq!(
            kinds("bind [::1]:8080 and ::1"),
            [("[::1]:8080", Kind::Address), ("::1", Kind::Address)]
        );
        assert_eq!(
            kinds("link/ether 00:1a:2b:3c:4d:5e brd AA-BB-CC-DD-EE-FF"),
            [
                ("00:1a:2b:3c:4d:5e", Kind::Address),
                ("AA-BB-CC-DD-EE-FF", Kind::Address),
            ]
        );
    }

    #[test]
    fn a_version_or_an_out_of_range_octet_is_not_an_address() {
        assert!(kinds("kernel 6.12.74 build 1.2.3").is_empty());
        assert!(kinds("999.1.1.1").is_empty());
    }

    #[test]
    fn a_link_keeps_its_address_and_path_and_drops_trailing_punctuation() {
        assert_eq!(
            kinds("see https://10.0.0.5:8443/var/status. and wss://ws.example.com/live"),
            [
                ("https://10.0.0.5:8443/var/status", Kind::Link),
                ("wss://ws.example.com/live", Kind::Link),
            ]
        );
    }

    #[test]
    fn failures_warnings_success_and_info_are_whole_words() {
        assert_eq!(
            kinds("Error: connection refused; warning: retrying; status active"),
            [
                ("Error", Kind::Failure),
                ("refused", Kind::Failure),
                ("warning", Kind::Warning),
                ("retrying", Kind::Warning),
                ("active", Kind::Success),
            ]
        );
        assert_eq!(
            kinds("INFO DEBUG GET /api/v1/health HTTP/1.1 200 OK"),
            [
                ("INFO", Kind::Info),
                ("DEBUG", Kind::Info),
                ("GET", Kind::Info),
                ("/api/v1/health", Kind::Path),
                ("200", Kind::Success),
                ("OK", Kind::Success),
            ]
        );
        assert!(kinds("errorless terror warnings_off info get post").is_empty());
    }

    #[test]
    fn timestamps_paths_identifiers_and_metrics_highlight_real_ops_output() {
        // Nginx common access log line
        assert_eq!(
            kinds(
                r#"192.168.1.10 - - [06/Dec/2026:05:00:04 +0000] "POST /api/v1/jobs HTTP/1.1" 502 552 12.4ms"#
            ),
            [
                ("192.168.1.10", Kind::Address),
                ("06/Dec/2026:05:00:04 +0000", Kind::Timestamp),
                ("POST", Kind::Info),
                ("/api/v1/jobs", Kind::Path),
                ("502", Kind::Failure),
                ("12.4ms", Kind::Metric),
            ]
        );

        // systemd status + path keeps error/hash words inside paths unified as Path
        assert_eq!(
            kinds("Loaded: loaded (/lib/systemd/system/nginx.service; enabled)"),
            [
                ("/lib/systemd/system/nginx.service", Kind::Path),
                ("enabled", Kind::Success),
            ]
        );
        assert_eq!(
            kinds("tail /var/log/nginx/error.log and ~/.ssh/config and C:\\Users\\ops\\app.log"),
            [
                ("/var/log/nginx/error.log", Kind::Path),
                ("~/.ssh/config", Kind::Path),
                ("C:\\Users\\ops\\app.log", Kind::Path),
            ]
        );
        // Slash fractions / pairs in prose are not paths
        assert!(kinds("ratio 10/20 read/write yes/no").is_empty());

        // UUID, hex pointer, Docker/Git SHA vs pure decimal byte size
        assert_eq!(
            kinds(
                "2026-12-06T05:00:04.123Z req=550e8400-e29b-41d4-a716-446655440000 ptr=0x7ffd1234abcd cid=c9ed8048e3d5 bytes=158144436400"
            ),
            [
                ("2026-12-06T05:00:04.123Z", Kind::Timestamp),
                ("550e8400-e29b-41d4-a716-446655440000", Kind::Identifier),
                ("0x7ffd1234abcd", Kind::Identifier),
                ("c9ed8048e3d5", Kind::Identifier),
            ]
        );

        // Metrics, ping latencies, HTTP status codes and Kubernetes pod states
        assert_eq!(
            kinds("64 bytes from 1.1.1.1: time=12.4 ms usage=98.5% mem=512MiB rate=1.2Gbps"),
            [
                ("1.1.1.1", Kind::Address),
                ("12.4 ms", Kind::Metric),
                ("98.5%", Kind::Metric),
                ("512MiB", Kind::Metric),
                ("1.2Gbps", Kind::Metric),
            ]
        );
        assert_eq!(
            kinds("status=404 code=301 pod=CrashLoopBackOff next=Terminating"),
            [
                ("404", Kind::Warning),
                ("301", Kind::Info),
                ("CrashLoopBackOff", Kind::Failure),
                ("Terminating", Kind::Warning),
            ]
        );
    }

    fn path_of(line: &str) -> Vec<(String, Option<u32>, Option<u32>, &str)> {
        paths(line)
            .into_iter()
            .map(|found| {
                let text = &line[found.range.clone()];
                (found.path, found.line, found.col, text)
            })
            .collect()
    }

    #[test]
    fn paths_with_a_line_and_column_are_recognized_in_compiler_and_trace_output() {
        assert_eq!(
            path_of("  --> src/main.rs:3:5"),
            [("src/main.rs".into(), Some(3), Some(5), "src/main.rs:3:5")]
        );
        assert_eq!(
            path_of("main.c:10:5: error: expected ';'"),
            [("main.c".into(), Some(10), Some(5), "main.c:10:5")]
        );
        assert_eq!(
            path_of("    main_test.go:12: got 1, want 2"),
            [("main_test.go".into(), Some(12), None, "main_test.go:12")]
        );
        assert_eq!(
            path_of("/var/log/app/server.log:42 and ./deploy.sh and ~/.ssh/config:7"),
            [
                (
                    "/var/log/app/server.log".into(),
                    Some(42),
                    None,
                    "/var/log/app/server.log:42"
                ),
                ("./deploy.sh".into(), None, None, "./deploy.sh"),
                ("~/.ssh/config".into(), Some(7), None, "~/.ssh/config:7"),
            ]
        );
        assert_eq!(
            path_of(r#"  File "/srv/app/views.py", line 88, in handler"#),
            [(
                "/srv/app/views.py".into(),
                Some(88),
                None,
                "/srv/app/views.py"
            )]
        );
        assert_eq!(
            path_of(r#"  File "manage.py", line 22, in <module>"#),
            [("manage.py".into(), Some(22), None, "manage.py")]
        );
        assert!(path_of(r#"  File "<stdin>", line 1, in <module>"#).is_empty());
        assert_eq!(
            path_of("    at Object.<anonymous> (/home/me/app/index.js:10:15)"),
            [(
                "/home/me/app/index.js".into(),
                Some(10),
                Some(15),
                "/home/me/app/index.js:10:15"
            )]
        );
        assert_eq!(
            path_of("    at run (src/lib/run.ts:4:2)"),
            [(
                "src/lib/run.ts".into(),
                Some(4),
                Some(2),
                "src/lib/run.ts:4:2"
            )]
        );
        assert_eq!(
            path_of("    at file:///home/me/app/main.mjs:3:7"),
            [(
                "/home/me/app/main.mjs".into(),
                Some(3),
                Some(7),
                "/home/me/app/main.mjs:3:7"
            )]
        );
        assert_eq!(
            path_of("\tat com.example.Main.run(Main.java:42)"),
            [("Main.java".into(), Some(42), None, "Main.java:42")]
        );
        assert_eq!(
            path_of(r"C:\Users\ops\Program.cs:12 failed"),
            [(
                r"C:\Users\ops\Program.cs".into(),
                Some(12),
                None,
                r"C:\Users\ops\Program.cs:12"
            )]
        );
        assert_eq!(
            path_of("modified:   crates/terminal/src/core.rs."),
            [(
                "crates/terminal/src/core.rs".into(),
                None,
                None,
                "crates/terminal/src/core.rs"
            )]
        );
    }

    #[test]
    fn urls_versions_times_hosts_and_fractions_are_not_paths() {
        for line in [
            "see https://example.com/src/main.rs:10:5",
            "connect example.com:8080 or api.example.com:443",
            "node v18.2.0 python 3.11.4 kernel 6.12.74",
            "at 12:30:45 on 2026-12-17T05:00:04Z",
            "ratio 10/20 read/write TCP/IP HTTP/1.1 and/or",
            "listening on 0.0.0.0:22 and [::1]:8080",
            "a 12.4ms 98.5% 512MiB",
            "pkg@scope/name.js",
        ] {
            assert!(
                path_of(line).is_empty(),
                "{line:?} has no path: {:?}",
                path_of(line)
            );
        }
        assert_eq!(
            kinds("see https://example.com/src/main.rs:10:5"),
            [("https://example.com/src/main.rs:10:5", Kind::Link)]
        );
    }

    #[test]
    fn the_path_under_a_byte_is_found_only_inside_it() {
        let line = "error at src/app.rs:3 here";
        let found = path_at(line, 10).expect("inside the path");
        assert_eq!(found.path, "src/app.rs");
        assert_eq!(found.range, 9..21);
        assert_eq!(path_at(line, 20).map(|found| found.line), Some(Some(3)));
        assert_eq!(path_at(line, 8), None);
        assert_eq!(path_at(line, 21), None);
        assert_eq!(path_at("open https://example.com/a.rs", 10), None);
    }

    #[test]
    fn only_http_and_https_links_pass_the_openable_allowlist() {
        assert!(is_openable_http_url("https://example.com/docs?q=1"));
        assert!(is_openable_http_url("http://10.0.0.5:8080/health"));
        assert!(is_openable_http_url("HTTPS://EXAMPLE.COM"));
        assert!(!is_openable_http_url("ssh://root@10.0.0.5"));
        assert!(!is_openable_http_url("ftp://files.example.com/pub"));
        assert!(!is_openable_http_url("file:///etc/passwd"));
        assert!(!is_openable_http_url("javascript:alert(1)"));
        assert!(!is_openable_http_url("https://"));
        assert!(!is_openable_http_url("https:///only-path"));
        assert!(!is_openable_http_url("https://example.com/bad\x07url"));
    }

    #[test]
    fn osc8_targets_open_only_for_web_mail_and_file_schemes() {
        assert_eq!(osc8_target_allowed("https://example.com"), Ok(()));
        assert_eq!(osc8_target_allowed("HTTP://example.com/a"), Ok(()));
        assert_eq!(osc8_target_allowed("mailto:ops@example.com"), Ok(()));
        assert_eq!(osc8_target_allowed("file:///var/log/syslog"), Ok(()));
        assert_eq!(osc8_target_allowed("file://localhost/etc/hosts"), Ok(()));
        assert_eq!(osc8_target_allowed("file://LOCALHOST/etc/hosts"), Ok(()));
        assert_eq!(
            osc8_target_allowed("file://host/etc/hosts"),
            Err(LinkRefusal::RemoteFile("host".into()))
        );
        assert_eq!(
            osc8_target_allowed("file://attacker.example/share/run.exe"),
            Err(LinkRefusal::RemoteFile("attacker.example".into()))
        );
        assert_eq!(
            osc8_target_allowed("file://evil"),
            Err(LinkRefusal::RemoteFile("evil".into()))
        );
        assert_eq!(
            osc8_target_allowed("javascript:alert(1)"),
            Err(LinkRefusal::Scheme("javascript".into()))
        );
        assert_eq!(
            osc8_target_allowed("vscode://file/x"),
            Err(LinkRefusal::Scheme("vscode".into()))
        );
        assert_eq!(
            osc8_target_allowed("/etc/passwd"),
            Err(LinkRefusal::Malformed)
        );
        assert_eq!(osc8_target_allowed(""), Err(LinkRefusal::Malformed));
        assert_eq!(osc8_target_allowed("https://"), Err(LinkRefusal::Malformed));
        assert_eq!(osc8_target_allowed("mailto:"), Err(LinkRefusal::Malformed));
        assert_eq!(
            osc8_target_allowed("file:relative"),
            Err(LinkRefusal::Malformed)
        );
        assert_eq!(
            osc8_target_allowed("https://a.example/ b"),
            Err(LinkRefusal::Malformed)
        );
        assert_eq!(
            osc8_target_allowed("1http://x"),
            Err(LinkRefusal::Malformed)
        );
    }

    #[test]
    fn custom_highlight_colour_maps_all_semantic_slots() {
        let mapped: Vec<Rgb> = HighlightColorSlot::ALL
            .into_iter()
            .map(custom_highlight_colour)
            .collect();
        assert_eq!(
            mapped,
            vec![ANSI[1], ANSI[3], ANSI[2], ANSI[4], ANSI[5], ANSI[6]]
        );
    }

    #[test]
    fn compiled_custom_rules_matches_literal_regex_and_case_sensitivity() {
        let literal = CustomHighlightRule::new(
            "Bracketed Host",
            "[prod.db]",
            false,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid literal");
        let mut sensitive = CustomHighlightRule::new(
            "Exact Token",
            r"\bCRITICAL\b",
            true,
            HighlightColorSlot::Magenta,
            HighlightScope::Global,
        )
        .expect("valid regex");
        sensitive.case_sensitive = true;
        let mut disabled = CustomHighlightRule::new(
            "Disabled",
            "IGNORED",
            false,
            HighlightColorSlot::Green,
            HighlightScope::Global,
        )
        .expect("valid disabled");
        disabled.enabled = false;
        let zero_width = CustomHighlightRule::new(
            "Empty Match Safe",
            "z*",
            true,
            HighlightColorSlot::Cyan,
            HighlightScope::Session,
        )
        .expect("valid regex");

        let compiled = CompiledCustomRules::compile(&[literal, sensitive, disabled, zero_width])
            .expect("compiles");
        assert_eq!(compiled.len(), 3);
        assert!(compiled.has_scope(HighlightScope::Global));
        assert!(compiled.has_scope(HighlightScope::Session));

        // Literal escapes regex metacharacters and defaults to case-insensitive.
        let line = "connect [PROD.DB] critical CRITICAL IGNORED zzz";
        let hits: Vec<(&str, Rgb)> = compiled
            .matches_line(line)
            .into_iter()
            .map(|(range, colour)| (&line[range], colour))
            .collect();
        assert_eq!(
            hits,
            vec![
                (
                    "[PROD.DB]",
                    custom_highlight_colour(HighlightColorSlot::Red)
                ),
                (
                    "CRITICAL",
                    custom_highlight_colour(HighlightColorSlot::Magenta)
                ),
                ("zzz", custom_highlight_colour(HighlightColorSlot::Cyan)),
            ]
        );
        // Non-matching characters inside `z*` never produce zero-length matches.
        assert!(compiled.matches_line("plain line").is_empty());
        assert!(compiled.matches_line("").is_empty());
    }

    #[test]
    fn compiled_custom_rules_orders_global_before_session_and_filters_by_scope() {
        let session = CustomHighlightRule::new(
            "Session Alert",
            "ALERT",
            false,
            HighlightColorSlot::Cyan,
            HighlightScope::Session,
        )
        .expect("valid");
        let global = CustomHighlightRule::new(
            "Global Alert",
            "ALERT",
            false,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid");

        // Even when session rule appears first in input, compiled paint order puts
        // global before session so session wins on overlap.
        let combined =
            CompiledCustomRules::compile(&[session.clone(), global.clone()]).expect("compiles");
        assert_eq!(combined.rule_ids(), vec![global.id, session.id]);
        let hits = combined.matches_line("ALERT");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].1, custom_highlight_colour(HighlightColorSlot::Red));
        assert_eq!(hits[1].1, custom_highlight_colour(HighlightColorSlot::Cyan));

        let global_only = CompiledCustomRules::compile_for_scope(
            &[session.clone(), global.clone()],
            HighlightScope::Global,
        )
        .expect("compiles global");
        assert_eq!(global_only.rule_ids(), vec![global.id]);
        assert!(global_only.has_scope(HighlightScope::Global));
        assert!(!global_only.has_scope(HighlightScope::Session));

        let session_only = CompiledCustomRules::compile_for_scope(
            &[session.clone(), global],
            HighlightScope::Session,
        )
        .expect("compiles session");
        assert_eq!(session_only.rule_ids(), vec![session.id]);
        assert!(!session_only.has_scope(HighlightScope::Global));
        assert!(session_only.has_scope(HighlightScope::Session));
    }

    #[test]
    fn compiled_custom_rules_rejects_invalid_and_oversized_regexes() {
        let mut invalid = CustomHighlightRule::new(
            "Broken",
            "(unclosed",
            true,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("structural validation passes");
        assert!(matches!(
            validate_custom_highlight_rule(&invalid),
            Err(CustomHighlightCompileError::InvalidRegex { rule_id, .. })
                if rule_id == Some(invalid.id)
        ));
        assert!(matches!(
            CompiledCustomRules::compile(std::slice::from_ref(&invalid)),
            Err(CustomHighlightCompileError::InvalidRegex { rule_id, .. })
                if rule_id == Some(invalid.id)
        ));

        // Even a disabled rule with invalid regex is rejected at save/compile time.
        invalid.enabled = false;
        assert!(matches!(
            CompiledCustomRules::compile(std::slice::from_ref(&invalid)),
            Err(CustomHighlightCompileError::InvalidRegex { .. })
        ));

        // Lookaround is unsupported by the linear-time regex engine.
        let lookaround = CustomHighlightRule::new(
            "Lookbehind",
            "(?<=foo)bar",
            true,
            HighlightColorSlot::Yellow,
            HighlightScope::Global,
        )
        .expect("valid metadata");
        assert!(matches!(
            validate_custom_highlight_rule(&lookaround),
            Err(CustomHighlightCompileError::InvalidRegex { .. })
        ));

        // Oversized regex is rejected by size_limit.
        let oversized = CustomHighlightRule::new(
            "Huge",
            "a{100000}",
            true,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid metadata");
        assert!(matches!(
            validate_custom_highlight_rule(&oversized),
            Err(CustomHighlightCompileError::PatternTooLarge { rule_id, .. })
                if rule_id == Some(oversized.id)
        ));
        assert!(matches!(
            CompiledCustomRules::compile(std::slice::from_ref(&oversized)),
            Err(CustomHighlightCompileError::PatternTooLarge { .. })
        ));

        // Lossy compilation skips invalid/oversized/duplicate entries while keeping valid rules.
        let valid = CustomHighlightRule::new(
            "Healthy",
            "READY",
            false,
            HighlightColorSlot::Green,
            HighlightScope::Global,
        )
        .expect("valid");
        let (compiled, failed) =
            CompiledCustomRules::compile_lossy(&[valid.clone(), valid.clone(), invalid, oversized]);
        assert_eq!(compiled.rule_ids(), vec![valid.id]);
        assert_eq!(failed.len(), 3);
        assert_eq!(compiled.matches_line("READY").len(), 1);
    }

    #[test]
    fn extended_mode_comment_regexes_pass_validation_and_compile_consistently() {
        let ci_extended = CustomHighlightRule::new(
            "Extended CI",
            "(?x)foo # trailing comment",
            true,
            HighlightColorSlot::Yellow,
            HighlightScope::Global,
        )
        .expect("valid metadata");
        assert!(!ci_extended.case_sensitive);

        let mut cs_extended = CustomHighlightRule::new(
            "Extended CS",
            "(?x)Bar # trailing comment",
            true,
            HighlightColorSlot::Cyan,
            HighlightScope::Session,
        )
        .expect("valid metadata");
        cs_extended.case_sensitive = true;

        validate_custom_highlight_rule(&ci_extended).expect("ci (?x) validates");
        validate_custom_highlight_rule(&cs_extended).expect("cs (?x) validates");

        let compiled = CompiledCustomRules::compile(&[ci_extended.clone(), cs_extended.clone()])
            .expect("both (?x) rules compile into RegexSets");
        let (lossy, failed) = CompiledCustomRules::compile_lossy(&[ci_extended, cs_extended]);
        assert!(
            failed.is_empty(),
            "lossy must keep valid (?x) rules: {failed:?}"
        );
        assert_eq!(lossy.len(), 2);

        let line = "FOO bar Bar # trailing comment";
        let hits: Vec<(&str, Rgb)> = compiled
            .matches_line(line)
            .into_iter()
            .map(|(range, colour)| (&line[range], colour))
            .collect();
        assert_eq!(
            hits,
            vec![
                ("FOO", custom_highlight_colour(HighlightColorSlot::Yellow)),
                ("Bar", custom_highlight_colour(HighlightColorSlot::Cyan)),
            ]
        );
    }

    #[test]
    fn mixed_case_sensitivity_preserves_paint_order_up_to_max_rules() {
        let mut global_cs = CustomHighlightRule::new(
            "Global CS",
            "ALERT",
            false,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid");
        global_cs.case_sensitive = true;
        let global_ci = CustomHighlightRule::new(
            "Global CI",
            "alert",
            false,
            HighlightColorSlot::Yellow,
            HighlightScope::Global,
        )
        .expect("valid");
        let session_ci = CustomHighlightRule::new(
            "Session CI",
            "alert",
            false,
            HighlightColorSlot::Green,
            HighlightScope::Session,
        )
        .expect("valid");
        let mut session_cs = CustomHighlightRule::new(
            "Session CS",
            "ALERT",
            false,
            HighlightColorSlot::Cyan,
            HighlightScope::Session,
        )
        .expect("valid");
        session_cs.case_sensitive = true;

        // Interleave scopes and case sensitivities in input; paint order must be
        // global_cs -> global_ci -> session_ci -> session_cs.
        let compiled = CompiledCustomRules::compile(&[
            session_ci.clone(),
            global_cs.clone(),
            session_cs.clone(),
            global_ci.clone(),
        ])
        .expect("compiles");
        assert_eq!(
            compiled.rule_ids(),
            vec![global_cs.id, global_ci.id, session_ci.id, session_cs.id]
        );
        let colors: Vec<Rgb> = compiled
            .matches_line("ALERT")
            .into_iter()
            .map(|(_, colour)| colour)
            .collect();
        assert_eq!(
            colors,
            vec![
                custom_highlight_colour(HighlightColorSlot::Red),
                custom_highlight_colour(HighlightColorSlot::Yellow),
                custom_highlight_colour(HighlightColorSlot::Green),
                custom_highlight_colour(HighlightColorSlot::Cyan),
            ]
        );

        // Exact MAX_CUSTOM_HIGHLIGHT_RULES (64) boundary exercises bit 63 in the bitmask.
        let max_rules: Vec<CustomHighlightRule> = (0..MAX_CUSTOM_HIGHLIGHT_RULES)
            .map(|i| {
                let mut rule = CustomHighlightRule::new(
                    format!("Rule {i}"),
                    format!("tok{i:02}"),
                    false,
                    HighlightColorSlot::ALL[i % HighlightColorSlot::ALL.len()],
                    if i % 2 == 0 {
                        HighlightScope::Global
                    } else {
                        HighlightScope::Session
                    },
                )
                .expect("valid");
                rule.case_sensitive = i % 3 == 0;
                rule
            })
            .collect();
        let compiled_max = CompiledCustomRules::compile(&max_rules).expect("64 rules compile");
        assert_eq!(compiled_max.len(), MAX_CUSTOM_HIGHLIGHT_RULES);
        let hits = compiled_max.matches_line("tok00 tok63");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].0, 0..5);
        assert_eq!(hits[1].0, 6..11);
    }
}
