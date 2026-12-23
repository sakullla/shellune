//! Capability-based authorization for AI and MCP tool calls (R4).
//!
//! Every tool that changes something belongs to one [`Capability`]. The user grants
//! each capability [`Grant::Never`], [`Grant::Ask`] or [`Grant::Always`], and may
//! add command prefixes to an allow list and a deny list. [`ToolPolicy::decide`] is
//! the single, pure decision both the built-in assistant and the MCP server call
//! before running a tool:
//!
//! 1. a deny-list hit on any chained segment of the command denies; the head of
//!    each segment is normalised first (path stripped to its basename, quotes and
//!    backslashes removed, wrappers such as `env`, `command`, `sudo` or `exec`
//!    skipped) and short flags match as a set, so `rm -rf` also catches
//!    `/bin/rm -fr x` or `env rm -r -f x`;
//! 2. a capability granted [`Grant::Never`] denies;
//! 3. a high-risk call always asks, overriding [`Grant::Always`] and the allow list;
//! 4. a capability granted [`Grant::Always`] runs;
//! 5. an allow-list hit runs, but only for a *plain* command: words of ASCII
//!    letters, digits and `. _ / : = @ + , -` separated by single spaces or tabs. Any
//!    other character (quotes, backslashes, `$`, globs, `~`, redirection,
//!    chaining, grouping, non-ASCII text) means no allow-list hit, because its
//!    meaning differs between POSIX shells, fish, PowerShell and cmd;
//! 6. anything else asks.
//!
//! An empty policy reproduces the behaviour from before policies existed: read
//! tools run, every write tool asks.

use serde::{Deserialize, Deserializer, Serialize};

/// A class of tool actions that the user authorizes as one unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Reading terminal output and command blocks.
    ReadTerminal,
    /// Running a command in a terminal.
    ExecuteCommand,
    /// Typing text into a terminal without running it.
    TypeText,
    /// Creating or changing Runbook notes.
    WriteNotes,
    /// Writing, transferring, deleting or renaming remote files.
    SftpWrite,
    /// Opening a connection to a saved host.
    ConnectHost,
}

impl Capability {
    /// Every capability, in the order a settings page lists them.
    pub const ALL: [Self; 6] = [
        Self::ReadTerminal,
        Self::ExecuteCommand,
        Self::TypeText,
        Self::WriteNotes,
        Self::SftpWrite,
        Self::ConnectHost,
    ];

    /// The capability a tool belongs to, or `None` for an unmapped read-only tool.
    #[must_use]
    pub fn for_tool(tool_name: &str) -> Option<Self> {
        Some(match tool_name {
            "read_terminal_output" | "read_command_blocks" => Self::ReadTerminal,
            "execute_terminal_command" => Self::ExecuteCommand,
            "insert_terminal_text" => Self::TypeText,
            "create_note" | "update_note" | "append_note" => Self::WriteNotes,
            "sftp_write_file" | "sftp_upload_file" | "sftp_download_file" | "sftp_delete_path"
            | "sftp_rename_path" => Self::SftpWrite,
            "connect_host" => Self::ConnectHost,
            _ => return None,
        })
    }

    /// Whether this capability only reads.
    #[must_use]
    pub fn is_read_only(self) -> bool {
        self == Self::ReadTerminal
    }

    /// The grant that applies when the user chose nothing: reads run, writes ask.
    #[must_use]
    pub fn default_grant(self) -> Grant {
        if self.is_read_only() {
            Grant::Always
        } else {
            Grant::Ask
        }
    }

    /// Stable identifier used in stored settings.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadTerminal => "read_terminal",
            Self::ExecuteCommand => "execute_command",
            Self::TypeText => "type_text",
            Self::WriteNotes => "write_notes",
            Self::SftpWrite => "sftp_write",
            Self::ConnectHost => "connect_host",
        }
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Namespace prefix for every external MCP client tool (`mcp__<slug>__<tool>`).
pub const EXTERNAL_MCP_TOOL_PREFIX: &str = "mcp__";

/// Whether `tool_name` belongs to an external MCP server (`mcp__<slug>__<tool>`).
#[must_use]
pub fn is_external_mcp_tool(tool_name: &str) -> bool {
    tool_name.starts_with(EXTERNAL_MCP_TOOL_PREFIX)
}

/// Authorization mode for an external MCP server or one of its tools (R7).
///
/// Defaults to [`Self::Ask`] so external MCP tools never auto-run without
/// explicit user opt-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalMcpGrant {
    /// Refuse calls to this external server or tool without prompting.
    Never,
    /// Prompt the user to approve every call (default).
    #[default]
    Ask,
    /// Allow calls without prompting unless the call is flagged high risk.
    Always,
}

impl ExternalMcpGrant {
    /// Every grant option, in the order settings controls show them.
    pub const ALL: [Self; 3] = [Self::Never, Self::Ask, Self::Always];

    /// Stable identifier string used in storage and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Ask => "ask",
            Self::Always => "always",
        }
    }

    /// Resolves an external MCP tool call under this grant.
    ///
    /// [`Self::Never`] always denies; `high_risk` always asks (even under
    /// [`Self::Always`]); [`Self::Ask`] always asks; [`Self::Always`] runs
    /// only when `!high_risk`.
    #[must_use]
    pub const fn decide(self, high_risk: bool) -> ExternalMcpDecision {
        match self {
            Self::Never => ExternalMcpDecision::Deny,
            Self::Ask => ExternalMcpDecision::Ask,
            Self::Always if high_risk => ExternalMcpDecision::Ask,
            Self::Always => ExternalMcpDecision::Run,
        }
    }
}

/// Outcome of evaluating an external MCP tool call against [`ExternalMcpGrant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalMcpDecision {
    /// Refuse the external MCP tool call without prompting.
    Deny,
    /// Run without prompting.
    Run,
    /// Prompt the user to approve this call.
    Ask,
}

/// How a capability is authorized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// The tool is refused without asking.
    Never,
    /// The user approves each call.
    Ask,
    /// The tool runs without asking unless the call is high risk.
    Always,
}

impl Grant {
    /// Every grant, in the order a segmented control shows them.
    pub const ALL: [Self; 3] = [Self::Never, Self::Ask, Self::Always];
}

/// The user's explicit grant per capability; `None` means the capability default.
///
/// Stored as named fields rather than a map so that a capability this build does
/// not know is ignored instead of making the whole preferences file unreadable, and
/// a grant value this build does not know falls back to the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapabilityGrants {
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    read_terminal: Option<Grant>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    execute_command: Option<Grant>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    type_text: Option<Grant>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    write_notes: Option<Grant>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    sftp_write: Option<Grant>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_grant"
    )]
    connect_host: Option<Grant>,
}

fn lenient_grant<'de, D>(deserializer: D) -> Result<Option<Grant>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.and_then(|value| match value.as_str() {
        "never" => Some(Grant::Never),
        "ask" => Some(Grant::Ask),
        "always" => Some(Grant::Always),
        _ => None,
    }))
}

impl CapabilityGrants {
    fn slot(&self, capability: Capability) -> Option<Grant> {
        match capability {
            Capability::ReadTerminal => self.read_terminal,
            Capability::ExecuteCommand => self.execute_command,
            Capability::TypeText => self.type_text,
            Capability::WriteNotes => self.write_notes,
            Capability::SftpWrite => self.sftp_write,
            Capability::ConnectHost => self.connect_host,
        }
    }

    fn slot_mut(&mut self, capability: Capability) -> &mut Option<Grant> {
        match capability {
            Capability::ReadTerminal => &mut self.read_terminal,
            Capability::ExecuteCommand => &mut self.execute_command,
            Capability::TypeText => &mut self.type_text,
            Capability::WriteNotes => &mut self.write_notes,
            Capability::SftpWrite => &mut self.sftp_write,
            Capability::ConnectHost => &mut self.connect_host,
        }
    }

    /// Whether no capability carries an explicit grant.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        Capability::ALL
            .iter()
            .all(|capability| self.slot(*capability).is_none())
    }
}

/// Why [`ToolPolicy::decide`] refused a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// A command segment starts with this deny-list entry.
    DenyList {
        /// The deny-list entry that matched, as the user wrote it.
        pattern: String,
    },
    /// The tool's capability is granted [`Grant::Never`].
    CapabilityNever(Capability),
}

impl std::fmt::Display for DenyReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DenyList { pattern } => {
                write!(formatter, "command matches the deny list entry `{pattern}`")
            }
            Self::CapabilityNever(capability) => {
                write!(formatter, "capability `{capability}` is set to never allow")
            }
        }
    }
}

/// The outcome of [`ToolPolicy::decide`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Refuse the call; the reason is reported back to the model.
    Deny(DenyReason),
    /// Run without asking.
    Run,
    /// Ask the user to approve this call.
    Ask,
}

/// The user's tool authorization policy (R4).
///
/// The default value is the behaviour from before policies existed and serializes
/// to an empty object.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPolicy {
    /// Explicit grants; a capability without one uses its default.
    #[serde(skip_serializing_if = "CapabilityGrants::is_empty")]
    pub grants: CapabilityGrants,
    /// Command prefixes that run without asking.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Command prefixes that are always refused.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

impl ToolPolicy {
    /// Whether this policy is the default one.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The effective grant for `capability`.
    #[must_use]
    pub fn grant(&self, capability: Capability) -> Grant {
        self.grants
            .slot(capability)
            .unwrap_or_else(|| capability.default_grant())
    }

    /// Sets the grant for `capability`; the capability default is stored as nothing.
    pub fn set_grant(&mut self, capability: Capability, grant: Grant) {
        *self.grants.slot_mut(capability) = (grant != capability.default_grant()).then_some(grant);
    }

    /// Decides whether a tool call runs, asks or is refused.
    ///
    /// `command` is the shell text the call would run or type, when it has one;
    /// `high_risk` is the caller's risk assessment for this call.
    #[must_use]
    pub fn decide(
        &self,
        tool_name: &str,
        command: Option<&str>,
        high_risk: bool,
    ) -> PolicyDecision {
        let Some(capability) = Capability::for_tool(tool_name) else {
            // External MCP tools (`mcp__<slug>__<tool>`) are never built-in
            // read-only tools and must never fall through to `PolicyDecision::Run`.
            if is_external_mcp_tool(tool_name) {
                return PolicyDecision::Ask;
            }
            return PolicyDecision::Run;
        };
        if let Some(command) = command
            && let Some(pattern) = self.deny_hit(command)
        {
            return PolicyDecision::Deny(DenyReason::DenyList {
                pattern: pattern.to_owned(),
            });
        }
        let grant = self.grant(capability);
        if grant == Grant::Never {
            return PolicyDecision::Deny(DenyReason::CapabilityNever(capability));
        }
        if high_risk {
            return PolicyDecision::Ask;
        }
        if grant == Grant::Always {
            return PolicyDecision::Run;
        }
        if let Some(command) = command
            && self.allow_hit(command)
        {
            return PolicyDecision::Run;
        }
        PolicyDecision::Ask
    }

    /// Decides whether an external MCP tool call runs, asks, or is refused
    /// under per-server and optional per-tool [`ExternalMcpGrant`] overrides.
    ///
    /// When neither is specified, defaults safely to [`ExternalMcpGrant::Ask`].
    /// A per-tool override takes precedence over the server default, and a
    /// `high_risk` call always requires approval unless explicitly denied.
    #[must_use]
    pub fn decide_external_mcp(
        &self,
        server_grant: Option<ExternalMcpGrant>,
        tool_override: Option<ExternalMcpGrant>,
        high_risk: bool,
    ) -> ExternalMcpDecision {
        let effective = tool_override
            .or(server_grant)
            .unwrap_or(ExternalMcpGrant::Ask);
        effective.decide(high_risk)
    }

    /// Returns the first matching deny-list entry for `command`, if any.
    #[must_use]
    pub fn matches_deny_list(&self, command: &str) -> Option<&str> {
        self.deny_hit(command)
    }

    fn deny_hit(&self, command: &str) -> Option<&str> {
        command_segments(command).find_map(|segment| {
            let words = normalized_invocation(segment);
            self.deny
                .iter()
                .find(|pattern| deny_pattern_matches(pattern, &words))
                .map(String::as_str)
        })
    }

    fn allow_hit(&self, command: &str) -> bool {
        let Some(words) = plain_command_words(command) else {
            return false;
        };
        self.allow
            .iter()
            .any(|pattern| prefix_matches(pattern, &words))
    }
}

/// Whether `entry` is a plain ASCII command prefix that [`ToolPolicy`] can match
/// automatically in its allow list (no quotes, pipes, `$`, globs, redirects, or non-ASCII).
#[must_use]
pub fn is_valid_allow_entry(entry: &str) -> bool {
    plain_command_words(entry).is_some()
}

/// The words of `command`, or `None` unless it is plain text every shell reads the
/// same way.
///
/// The target session may run sh, bash, zsh, fish, PowerShell, cmd or an unknown
/// remote shell, and each quotes, escapes and chains differently, so no single
/// tokenizer is safe. The trimmed command must therefore be words separated by one
/// ASCII space or tab, and every character of every word must be an ASCII letter or
/// digit or one of `. _ / : = @ + , -`. Quotes, backslashes, `$`, globs, `~`,
/// operators, line breaks and non-ASCII characters all refuse the allow list.
fn plain_command_words(command: &str) -> Option<Vec<String>> {
    let command = command.trim_matches([' ', '\t']);
    if command.is_empty() {
        return None;
    }
    command
        .split([' ', '\t'])
        .map(|word| (!word.is_empty() && word.chars().all(is_plain_char)).then(|| word.to_owned()))
        .collect()
}

/// Whether `ch` means the same literal character in every supported shell.
#[must_use]
pub fn is_plain_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '/' | ':' | '=' | '@' | '+' | ',' | '-')
}

/// Splits `segment` into words, removing quotes and backslashes; never fails.
fn lenient_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = segment.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('"'), '\\') | (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
                in_word = true;
            }
            (Some(_), _) => word.push(ch),
            (None, '\'' | '"') => {
                quote = Some(ch);
                in_word = true;
            }
            (None, _) if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, _) => {
                word.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The words of the command a segment really runs: leading assignments,
/// redirections and wrappers such as `env`, `command`, `sudo` or `exec` are
/// skipped and the command name is reduced to its basename.
fn normalized_invocation(segment: &str) -> Vec<String> {
    let words = lenient_words(segment);
    let mut index = 0;
    loop {
        let Some(word) = words.get(index) else {
            return Vec::new();
        };
        if is_assignment(word) {
            index += 1;
            continue;
        }
        if let Some(operator_only) = redirection(word) {
            index += if operator_only { 2 } else { 1 };
            continue;
        }
        let name = basename(word);
        let Some(value_options) = wrapper_value_options(name) else {
            break;
        };
        index += 1;
        // Skip the wrapper's own options (and their values) and assignments.
        while let Some(word) = words.get(index) {
            if word == "--" {
                index += 1;
                break;
            }
            if let Some(flag) = word.strip_prefix('-').filter(|flag| !flag.is_empty()) {
                index += 1;
                if flag.len() == 1 && value_options.contains(flag) {
                    index += 1;
                }
            } else if (name == "env" && is_assignment(word))
                || (name == "nice" && word.starts_with('+'))
            {
                index += 1;
            } else {
                break;
            }
        }
    }
    let mut invocation: Vec<String> = words[index..].to_vec();
    if let Some(head) = invocation.first_mut() {
        *head = basename(head).to_owned();
    }
    invocation
}

/// For a command that runs another command, the short options that take a value.
fn wrapper_value_options(name: &str) -> Option<&'static str> {
    Some(match name {
        "command" | "builtin" | "nohup" | "time" | "noglob" | "nocorrect" => "",
        "exec" => "a",
        "env" => "uCS",
        "sudo" | "doas" => "ugpCUDrthR",
        "nice" => "n",
        "xargs" => "IinPLsdEa",
        _ => return None,
    })
}

/// Whether `word` is a `NAME=value` assignment.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|ch: char| ch.is_ascii_digit())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

/// For a redirection word, whether the target is the following word.
fn redirection(word: &str) -> Option<bool> {
    let rest = word.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let rest = rest.strip_prefix('&').unwrap_or(rest);
    if !rest.starts_with(['<', '>']) {
        return None;
    }
    let target = rest.trim_start_matches(['<', '>', '&', '|']);
    Some(target.is_empty())
}

/// The final path component of a command name.
fn basename(word: &str) -> &str {
    word.rsplit(['/', '\\']).next().unwrap_or(word)
}

/// Whether a deny-list `pattern` matches a normalised invocation.
///
/// The command names must agree (after reducing both to a basename), the
/// pattern's other non-option words must be a prefix of the invocation's, and
/// every option in the pattern must appear among the invocation's options, with
/// short options compared letter by letter so `-rf` matches `-fr` or `-r -f`.
fn deny_pattern_matches(pattern: &str, invocation: &[String]) -> bool {
    let pattern_words = lenient_words(pattern);
    let (Some(pattern_head), Some(head)) = (pattern_words.first(), invocation.first()) else {
        return false;
    };
    if basename(pattern_head) != head {
        return false;
    }
    let wanted = split_options(&pattern_words[1..]);
    let actual = split_options(&invocation[1..]);
    wanted.positional.len() <= actual.positional.len()
        && wanted
            .positional
            .iter()
            .zip(&actual.positional)
            .all(|(want, have)| want == have)
        && wanted.short.iter().all(|flag| actual.short.contains(flag))
        && wanted.long.iter().all(|flag| actual.long.contains(flag))
}

#[derive(Default)]
struct Options<'a> {
    positional: Vec<&'a str>,
    short: Vec<char>,
    long: Vec<&'a str>,
}

fn split_options(words: &[String]) -> Options<'_> {
    let mut options = Options::default();
    let mut words = words.iter();
    for word in words.by_ref() {
        if word == "--" {
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            options.long.push(long);
        } else if let Some(short) = word.strip_prefix('-').filter(|short| !short.is_empty()) {
            options.short.extend(short.chars());
        } else {
            options.positional.push(word);
        }
    }
    options.positional.extend(words.map(String::as_str));
    options
}

/// Splits `command` at every chaining, pipe, background or substitution boundary.
fn command_segments(command: &str) -> impl Iterator<Item = &str> {
    command
        .split([';', '&', '|', '`', '\n', '\r', '(', ')'])
        .map(|segment| segment.trim_start().trim_start_matches(['$', '{']))
        .filter(|segment| !segment.trim().is_empty())
}

/// Whether the whitespace-separated words of `pattern` are a prefix of `words`.
fn prefix_matches(pattern: &str, words: &[String]) -> bool {
    let mut wanted = pattern.split_whitespace().peekable();
    if wanted.peek().is_none() {
        return false;
    }
    let mut words = words.iter();
    wanted.all(|word| words.next().is_some_and(|have| have == word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allow: &[&str], deny: &[&str]) -> ToolPolicy {
        ToolPolicy {
            allow: allow.iter().map(|s| (*s).to_owned()).collect(),
            deny: deny.iter().map(|s| (*s).to_owned()).collect(),
            ..ToolPolicy::default()
        }
    }

    const EXEC: &str = "execute_terminal_command";

    #[test]
    fn defaults_match_the_behaviour_before_policies() {
        let policy = ToolPolicy::default();
        for tool in ["list_hosts", "sftp_read_file", "get_note", "unknown_tool"] {
            assert_eq!(
                policy.decide(tool, None, false),
                PolicyDecision::Run,
                "{tool}"
            );
        }
        for tool in ["read_terminal_output", "read_command_blocks"] {
            assert_eq!(
                policy.decide(tool, None, false),
                PolicyDecision::Run,
                "{tool}"
            );
        }
        for tool in [
            EXEC,
            "insert_terminal_text",
            "create_note",
            "update_note",
            "append_note",
            "sftp_write_file",
            "sftp_upload_file",
            "sftp_download_file",
            "sftp_delete_path",
            "sftp_rename_path",
            "connect_host",
        ] {
            assert_eq!(
                policy.decide(tool, Some("ls"), false),
                PolicyDecision::Ask,
                "{tool}"
            );
            assert_eq!(
                policy.decide(tool, None, true),
                PolicyDecision::Ask,
                "{tool}"
            );
        }
        assert_eq!(serde_json::to_string(&policy).expect("encodes"), "{}");
        assert!(policy.is_default());
    }

    #[test]
    fn every_mapped_tool_has_the_expected_capability() {
        let cases = [
            ("read_terminal_output", Capability::ReadTerminal),
            ("read_command_blocks", Capability::ReadTerminal),
            (EXEC, Capability::ExecuteCommand),
            ("insert_terminal_text", Capability::TypeText),
            ("create_note", Capability::WriteNotes),
            ("update_note", Capability::WriteNotes),
            ("append_note", Capability::WriteNotes),
            ("sftp_write_file", Capability::SftpWrite),
            ("sftp_upload_file", Capability::SftpWrite),
            ("sftp_download_file", Capability::SftpWrite),
            ("sftp_delete_path", Capability::SftpWrite),
            ("sftp_rename_path", Capability::SftpWrite),
            ("connect_host", Capability::ConnectHost),
        ];
        for (tool, capability) in cases {
            assert_eq!(Capability::for_tool(tool), Some(capability), "{tool}");
        }
        assert_eq!(Capability::for_tool("list_hosts"), None);
        assert_eq!(Capability::for_tool("sftp_list_dir"), None);
    }

    #[test]
    fn deny_list_refuses_before_any_grant() {
        let mut policy = policy(&["git push"], &["rm -rf"]);
        policy.set_grant(Capability::ExecuteCommand, Grant::Always);
        assert_eq!(
            policy.decide(EXEC, Some("rm -rf /tmp/x"), false),
            PolicyDecision::Deny(DenyReason::DenyList {
                pattern: "rm -rf".to_owned()
            })
        );
        assert_eq!(
            policy.decide(EXEC, Some("  rm   -rf build"), true),
            PolicyDecision::Deny(DenyReason::DenyList {
                pattern: "rm -rf".to_owned()
            })
        );
        // Word prefixes, not substrings.
        assert_eq!(
            policy.decide(EXEC, Some("rm -r build"), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("echo rm -rf"), false),
            PolicyDecision::Run
        );
    }

    #[test]
    fn deny_list_matches_the_start_of_every_chained_segment() {
        let policy = policy(&[], &["rm -rf", "shutdown"]);
        for command in [
            "ls; rm -rf /",
            "make && rm -rf out",
            "false || rm -rf out",
            "cat x | rm -rf y",
            "sleep 1 & shutdown now",
            "echo `rm -rf z`",
            "echo $(rm -rf z)",
            "cd /\nrm -rf z",
            "(rm -rf z)",
        ] {
            assert!(
                matches!(
                    policy.decide(EXEC, Some(command), false),
                    PolicyDecision::Deny(DenyReason::DenyList { .. })
                ),
                "{command:?}"
            );
        }
        assert_eq!(
            policy.decide(EXEC, Some("ls -la; echo done"), false),
            PolicyDecision::Ask
        );
    }

    #[test]
    fn never_denies_and_names_the_capability() {
        let mut policy = ToolPolicy::default();
        policy.set_grant(Capability::SftpWrite, Grant::Never);
        assert_eq!(
            policy.decide("sftp_delete_path", None, false),
            PolicyDecision::Deny(DenyReason::CapabilityNever(Capability::SftpWrite))
        );
        policy.set_grant(Capability::ReadTerminal, Grant::Never);
        assert_eq!(
            policy.decide("read_terminal_output", None, false),
            PolicyDecision::Deny(DenyReason::CapabilityNever(Capability::ReadTerminal))
        );
        // Other capabilities are untouched.
        assert_eq!(
            policy.decide("create_note", None, false),
            PolicyDecision::Ask
        );
        assert!(
            DenyReason::CapabilityNever(Capability::SftpWrite)
                .to_string()
                .contains("sftp_write")
        );
    }

    #[test]
    fn high_risk_asks_even_when_always_or_allow_listed() {
        let mut policy = policy(&["rm"], &[]);
        assert_eq!(
            policy.decide(EXEC, Some("rm -rf /"), true),
            PolicyDecision::Ask
        );
        policy.set_grant(Capability::ExecuteCommand, Grant::Always);
        assert_eq!(
            policy.decide(EXEC, Some("rm -rf /"), true),
            PolicyDecision::Ask
        );
        assert_eq!(
            policy.decide(EXEC, Some("rm -rf /"), false),
            PolicyDecision::Run
        );
    }

    #[test]
    fn always_runs_without_asking() {
        let mut policy = ToolPolicy::default();
        policy.set_grant(Capability::WriteNotes, Grant::Always);
        assert_eq!(
            policy.decide("append_note", None, false),
            PolicyDecision::Run
        );
        policy.set_grant(Capability::ExecuteCommand, Grant::Always);
        assert_eq!(
            policy.decide(EXEC, Some("make test && make install"), false),
            PolicyDecision::Run
        );
    }

    #[test]
    fn allow_list_runs_only_plain_commands() {
        let policy = policy(&["git status", "ls"], &[]);
        assert_eq!(
            policy.decide(EXEC, Some("git status"), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("git status --short"), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("ls -la /tmp"), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("  ls\t-la  "), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("git   status --short"), false),
            PolicyDecision::Ask
        );
        assert_eq!(
            policy.decide(EXEC, Some("git stash"), false),
            PolicyDecision::Ask
        );
        assert_eq!(
            policy.decide(EXEC, Some("lsof"), false),
            PolicyDecision::Ask
        );
        for command in [
            "ls; rm x",
            "ls && rm x",
            "ls || rm x",
            "ls | sh",
            "ls `rm x`",
            "ls $(rm x)",
            "ls\nrm x",
            "ls & rm x",
        ] {
            assert_eq!(
                policy.decide(EXEC, Some(command), false),
                PolicyDecision::Ask,
                "{command:?}"
            );
        }
        // The allow list needs a command.
        assert_eq!(policy.decide(EXEC, None, false), PolicyDecision::Ask);
        // Blank entries never match.
        let blank = self::policy(&["  "], &[" "]);
        assert_eq!(blank.decide(EXEC, Some("ls"), false), PolicyDecision::Ask);
    }

    #[test]
    fn allow_list_refuses_substitution_redirection_and_grouping() {
        let policy = policy(&["git status", "ls", "cat"], &[]);
        for command in [
            // The reviewer's cases: process substitution and redirection.
            "git status <(touch /tmp/pwned)",
            "git status >(sh -c id)",
            "ls > ~/.bashrc",
            "git status 2>~/.ssh/authorized_keys",
            // Other redirection forms.
            "ls >> ~/.bashrc",
            "ls >| ~/.bashrc",
            "cat < /etc/shadow",
            "cat <> ~/.profile",
            "cat << EOF",
            "cat <<< x",
            "ls &> ~/.bashrc",
            "ls 1>&2",
            "ls>out",
            // zsh process substitution and grouping.
            "cat =(sh -c id)",
            "ls (rm x)",
            "ls { rm x }",
            "ls *(e:'rm x':)",
            // Substitution in double quotes is still live.
            "ls \"$(rm x)\"",
            "ls \"`rm x`\"",
            "ls \"${x:=$(rm y)}\"",
            "ls ${IFS}",
            "ls $[1+1]",
            "ls $'\\x3b'",
            // History expansion, line continuation and unbalanced quotes.
            "ls !!",
            "ls \"!-1\"",
            "ls \\\nrm x",
            "ls 'unterminated",
            "ls \"unterminated",
            "ls \\",
        ] {
            assert_eq!(
                policy.decide(EXEC, Some(command), false),
                PolicyDecision::Ask,
                "{command:?}"
            );
        }
    }

    #[test]
    fn allow_list_accepts_plain_words_only() {
        let policy = policy(&["git status", "ls", "kubectl get", "grep"], &[]);
        for command in [
            "git status --short",
            "ls -la /tmp",
            "kubectl get pods -n prod",
            "kubectl get pods -o=wide --context=user@prod:1,2+3",
            "ls ./src/main.rs",
        ] {
            assert_eq!(
                policy.decide(EXEC, Some(command), false),
                PolicyDecision::Run,
                "{command:?}"
            );
        }
    }

    #[test]
    fn allow_list_refuses_text_other_shells_read_differently() {
        let policy = policy(&["git status", "ls", "dir", "grep"], &[]);
        for command in [
            // PowerShell has no backslash escape, so `;` separates statements.
            "ls \\; calc",
            // PowerShell does not treat backslash-quote as an escape in double quotes.
            "ls \"a\\\"; calc; \\\"\"",
            // cmd treats single quotes as ordinary characters, so `&` chains.
            "dir 'a&calc'",
            // fish allows \' inside single quotes, leaving `; rm y;` unquoted.
            "ls 'x\\' '; rm y; echo \\'",
            // Quoted or escaped look-alikes are no longer trusted.
            "ls '>(x)' \"<out\" 'a;b'",
            "grep -E \"a|b\" file.txt",
            "ls \\> \\; \\(",
            "\"git\" 'status' --short",
            "'git status' x",
            // Expansion, globs, home, comments and other shell syntax.
            "ls $HOME",
            "ls $env:USERPROFILE",
            "ls %USERPROFILE%",
            "ls ~/src",
            "ls *.rs",
            "ls file?.txt",
            "ls [ab]",
            "ls # comment",
            "ls a^&calc",
            "ls !!",
            // Non-ASCII, including look-alike spaces and semicolons.
            "ls caf\u{e9}",
            "ls\u{a0}-la",
            "ls \u{37e} calc",
            // Control characters and empty text.
            "ls\r",
            "ls\0",
            "",
            "   ",
        ] {
            assert_eq!(
                policy.decide(EXEC, Some(command), false),
                PolicyDecision::Ask,
                "{command:?}"
            );
        }
    }

    #[test]
    fn deny_list_normalises_the_command_head_and_flags() {
        let policy = policy(&[], &["rm -rf", "git push --force", "/sbin/shutdown"]);
        for command in [
            "rm -fr x",
            "rm -r -f x",
            "rm -f x -r",
            "rm -rfv x",
            "/bin/rm -rf x",
            "command rm -rf x",
            "builtin rm -rf x",
            "exec rm -rf x",
            "\"rm\" -rf x",
            "'rm' -rf x",
            "\\rm -rf x",
            "env rm -rf x",
            "env -i FOO=1 rm -rf x",
            "FOO=1 BAR=2 rm -rf x",
            "sudo rm -rf x",
            "sudo -u root -E rm -rf x",
            "sudo env /usr/bin/rm -rf x",
            "nice -n 5 rm -rf x",
            "nohup rm -rf x",
            "time rm -rf x",
            "2>/dev/null rm -rf x",
            "find . | xargs -I {} rm -rf {}",
            "git push origin main --force",
            "/usr/bin/git push --force",
            "shutdown now",
            "/usr/sbin/shutdown -h now",
        ] {
            assert!(
                matches!(
                    policy.decide(EXEC, Some(command), false),
                    PolicyDecision::Deny(DenyReason::DenyList { .. })
                ),
                "{command:?}"
            );
        }
        for command in [
            "rm -r x",
            "rm -f x",
            "echo rm -rf x",
            "rmdir -rf x",
            "git push origin main",
            "git pull --force",
            "rm -- -rf",
        ] {
            assert_eq!(
                policy.decide(EXEC, Some(command), false),
                PolicyDecision::Ask,
                "{command:?}"
            );
        }
    }

    #[test]
    fn set_grant_stores_defaults_as_nothing_and_round_trips() {
        let mut policy = ToolPolicy::default();
        policy.set_grant(Capability::ReadTerminal, Grant::Always);
        policy.set_grant(Capability::ExecuteCommand, Grant::Ask);
        assert!(policy.is_default());

        policy.set_grant(Capability::ExecuteCommand, Grant::Always);
        policy.set_grant(Capability::ConnectHost, Grant::Never);
        policy.allow.push("git status".to_owned());
        let json = serde_json::to_string(&policy).expect("encodes");
        assert_eq!(
            json,
            r#"{"grants":{"execute_command":"always","connect_host":"never"},"allow":["git status"]}"#
        );
        let back: ToolPolicy = serde_json::from_str(&json).expect("decodes");
        assert_eq!(back, policy);
        assert_eq!(back.grant(Capability::ExecuteCommand), Grant::Always);
        assert_eq!(back.grant(Capability::TypeText), Grant::Ask);
    }

    #[test]
    fn unknown_capabilities_and_grants_fall_back_to_defaults() {
        let json = r#"{"grants":{"teleport":"always","type_text":"sometimes","sftp_write":"never"},"future":1}"#;
        let policy: ToolPolicy = serde_json::from_str(json).expect("decodes leniently");
        assert_eq!(policy.grant(Capability::TypeText), Grant::Ask);
        assert_eq!(policy.grant(Capability::SftpWrite), Grant::Never);
    }

    #[test]
    fn allow_entry_validator_and_deny_matcher_match_runtime_policy() {
        assert!(is_valid_allow_entry("git status"));
        assert!(is_valid_allow_entry("df -h"));
        assert!(!is_valid_allow_entry(""));
        assert!(!is_valid_allow_entry("ls | head"));
        assert!(!is_valid_allow_entry("echo \"$PATH\""));
        assert!(!is_valid_allow_entry("cat *.log"));

        let mut policy = ToolPolicy::default();
        policy.deny.push("rm -rf".to_owned());
        assert_eq!(
            policy.matches_deny_list("sudo rm -fr /tmp/demo"),
            Some("rm -rf")
        );
        assert_eq!(policy.matches_deny_list("git status"), None);
    }

    #[test]
    fn external_mcp_grant_defaults_to_ask_and_never_falls_through_to_run() {
        assert_eq!(ExternalMcpGrant::default(), ExternalMcpGrant::Ask);
        assert_eq!(ExternalMcpGrant::Never.as_str(), "never");
        assert_eq!(ExternalMcpGrant::Ask.as_str(), "ask");
        assert_eq!(ExternalMcpGrant::Always.as_str(), "always");

        let mut policy = ToolPolicy::default();
        for cap in Capability::ALL {
            policy.set_grant(cap, Grant::Always);
        }

        // External MCP tools have Capability::for_tool() == None, yet ToolPolicy::decide
        // must never fall through to PolicyDecision::Run — even when all built-in
        // capabilities are granted Always.
        for external_tool in [
            "mcp__github__create_issue",
            "mcp__fs__read_file",
            "mcp__k8s__delete_pod",
            "mcp__custom__status",
        ] {
            assert!(is_external_mcp_tool(external_tool), "{external_tool}");
            assert_eq!(Capability::for_tool(external_tool), None, "{external_tool}");
            assert_eq!(
                ToolPolicy::default().decide(external_tool, None, false),
                PolicyDecision::Ask,
                "default policy must ask for {external_tool}"
            );
            assert_eq!(
                policy.decide(external_tool, Some("ls"), false),
                PolicyDecision::Ask,
                "even all-Always built-in policy must ask for {external_tool}"
            );
            assert_eq!(
                policy.decide(external_tool, None, true),
                PolicyDecision::Ask,
                "high-risk external tool must ask for {external_tool}"
            );
        }
        assert!(!is_external_mcp_tool("list_hosts"));
        assert!(!is_external_mcp_tool("sftp_read_file"));

        // Explicit ExternalMcpGrant resolution: default Ask, Never denies, Always respects high_risk,
        // and per-tool overrides take precedence over server defaults.
        assert_eq!(
            policy.decide_external_mcp(None, None, false),
            ExternalMcpDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Ask), None, false),
            ExternalMcpDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Never), None, false),
            ExternalMcpDecision::Deny
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Always), None, false),
            ExternalMcpDecision::Run
        );
        assert_eq!(
            policy.decide_external_mcp(Some(ExternalMcpGrant::Always), None, true),
            ExternalMcpDecision::Ask
        );
        assert_eq!(
            policy.decide_external_mcp(
                Some(ExternalMcpGrant::Always),
                Some(ExternalMcpGrant::Never),
                false
            ),
            ExternalMcpDecision::Deny
        );
        assert_eq!(
            policy.decide_external_mcp(
                Some(ExternalMcpGrant::Ask),
                Some(ExternalMcpGrant::Always),
                false
            ),
            ExternalMcpDecision::Run
        );
        assert_eq!(
            policy.decide_external_mcp(
                Some(ExternalMcpGrant::Ask),
                Some(ExternalMcpGrant::Always),
                true
            ),
            ExternalMcpDecision::Ask
        );
    }
}
