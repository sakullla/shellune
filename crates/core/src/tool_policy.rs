//! Capability-based authorization for AI and MCP tool calls (R4).
//!
//! Every tool that changes something belongs to one [`Capability`]. The user grants
//! each capability [`Grant::Never`], [`Grant::Ask`] or [`Grant::Always`], and may
//! add command prefixes to an allow list and a deny list. [`ToolPolicy::decide`] is
//! the single, pure decision both the built-in assistant and the MCP server call
//! before running a tool:
//!
//! 1. a deny-list hit on any chained segment of the command denies;
//! 2. a capability granted [`Grant::Never`] denies;
//! 3. a high-risk call always asks, overriding [`Grant::Always`] and the allow list;
//! 4. a capability granted [`Grant::Always`] runs;
//! 5. an allow-list hit runs, but only for a command with no chaining or
//!    substitution (`;`, `&&`, `||`, `|`, `&`, `` ` ``, `$(`, newline);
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

    fn deny_hit(&self, command: &str) -> Option<&str> {
        command_segments(command).find_map(|segment| {
            self.deny
                .iter()
                .find(|pattern| prefix_matches(pattern, segment))
                .map(String::as_str)
        })
    }

    fn allow_hit(&self, command: &str) -> bool {
        !has_chaining(command)
            && self
                .allow
                .iter()
                .any(|pattern| prefix_matches(pattern, command))
    }
}

/// Whether `command` chains, pipes, backgrounds or substitutes another command.
fn has_chaining(command: &str) -> bool {
    command.contains("$(")
        || command
            .chars()
            .any(|ch| matches!(ch, ';' | '&' | '|' | '`' | '\n' | '\r'))
}

/// Splits `command` at every chaining, pipe, background or substitution boundary.
fn command_segments(command: &str) -> impl Iterator<Item = &str> {
    command
        .split([';', '&', '|', '`', '\n', '\r', '(', ')'])
        .map(|segment| segment.trim_start().trim_start_matches(['$', '{']))
        .filter(|segment| !segment.trim().is_empty())
}

/// Whether the whitespace-separated words of `pattern` are a prefix of `text`'s.
fn prefix_matches(pattern: &str, text: &str) -> bool {
    let mut wanted = pattern.split_whitespace().peekable();
    if wanted.peek().is_none() {
        return false;
    }
    let mut words = text.split_whitespace();
    wanted.all(|word| words.next() == Some(word))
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
            policy.decide(EXEC, Some("git   status --short"), false),
            PolicyDecision::Run
        );
        assert_eq!(
            policy.decide(EXEC, Some("ls -la /tmp"), false),
            PolicyDecision::Run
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
}
