//! Custom terminal keyword highlight rules and JSON import/export (R5).
//!
//! This module owns the validated, render-independent data model for custom
//! highlight rules. Regex compilation and size-limit enforcement belong to
//! `shellune-terminal`, keeping `shellune-core` free of regex engine
//! dependencies.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Format version written for exported custom highlight rule bundles.
pub const CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION: u32 = 1;

/// Maximum number of custom highlight rules in a single list: the global one, or the
/// one of a session. An export bundle holds up to this many of each.
pub const MAX_CUSTOM_HIGHLIGHT_RULES: usize = 64;

/// Maximum characters allowed for a custom highlight rule's display name.
pub const MAX_CUSTOM_HIGHLIGHT_NAME_CHARS: usize = 64;

/// Maximum characters allowed for a custom highlight rule's literal or regex pattern.
pub const MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS: usize = 512;

const FORBIDDEN_SECRET_KEYS: &[&str] = &[
    "password",
    "passphrase",
    "secret",
    "token",
    "credential",
    "credentials",
    "private_key",
    "privatekey",
    "private-key",
];

/// Stable identifier for one [`CustomHighlightRule`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HighlightRuleId(Uuid);

impl HighlightRuleId {
    /// Creates a fresh random rule identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Wraps a persisted UUID.
    #[must_use]
    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// Returns the underlying UUID.
    #[must_use]
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for HighlightRuleId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for HighlightRuleId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl fmt::Debug for HighlightRuleId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HighlightRuleId({})", self.0)
    }
}

/// Theme semantic colour slot painted onto custom highlight matches.
///
/// Named slots map to the active terminal theme's ANSI palette so highlights
/// stay legible across both dark and light themes.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum HighlightColorSlot {
    /// Red semantic slot (e.g. errors, alerts).
    Red,
    /// Yellow / amber semantic slot (e.g. warnings, keywords).
    #[default]
    Yellow,
    /// Green semantic slot (e.g. success, healthy).
    Green,
    /// Blue semantic slot (e.g. info, markers).
    Blue,
    /// Magenta semantic slot (e.g. identifiers, tags).
    Magenta,
    /// Cyan semantic slot (e.g. hosts, paths, addresses).
    Cyan,
}

impl HighlightColorSlot {
    /// Every colour slot, in chooser order.
    pub const ALL: [Self; 6] = [
        Self::Red,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Magenta,
        Self::Cyan,
    ];

    /// Stable wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Magenta => "magenta",
            Self::Cyan => "cyan",
        }
    }

    /// Parses a wire identifier.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "red" => Some(Self::Red),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "magenta" => Some(Self::Magenta),
            "cyan" => Some(Self::Cyan),
            _ => None,
        }
    }
}

impl fmt::Display for HighlightColorSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Where a [`CustomHighlightRule`] applies.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum HighlightScope {
    /// Persisted locally and broadcast to every open terminal pane.
    #[default]
    Global,
    /// Scoped in memory to the current terminal session only.
    Session,
}

impl HighlightScope {
    /// Every scope option, in chooser order.
    pub const ALL: [Self; 2] = [Self::Global, Self::Session];
}

/// Why a custom highlight rule or imported rule bundle was rejected.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HighlightRuleProblem {
    /// The rule name is empty or whitespace-only.
    #[error("highlight rule name cannot be empty")]
    EmptyName,
    /// The rule name contains a control character.
    #[error("highlight rule name cannot contain control characters")]
    InvalidName,
    /// The rule name exceeds [`MAX_CUSTOM_HIGHLIGHT_NAME_CHARS`].
    #[error("highlight rule name cannot exceed {max} characters")]
    NameTooLong {
        /// Maximum allowed length.
        max: usize,
    },
    /// The pattern is empty or whitespace-only.
    #[error("highlight rule pattern cannot be empty")]
    EmptyPattern,
    /// The pattern contains a control character (such as NUL or newline).
    #[error("highlight rule pattern cannot contain control characters")]
    InvalidPattern,
    /// The pattern exceeds [`MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS`].
    #[error("highlight rule pattern cannot exceed {max} characters")]
    PatternTooLong {
        /// Maximum allowed length.
        max: usize,
    },
    /// More than [`MAX_CUSTOM_HIGHLIGHT_RULES`] rules were provided.
    #[error("at most {max} custom highlight rules are supported")]
    TooManyRules {
        /// Maximum allowed rule count.
        max: usize,
    },
    /// Two rules in the same list share an identifier.
    #[error("two custom highlight rules share the id {id}")]
    DuplicateId {
        /// The colliding identifier.
        id: HighlightRuleId,
    },
    /// The JSON document is malformed or violates the expected schema.
    #[error("invalid highlight rules JSON: {reason}")]
    InvalidJson {
        /// Parse or validation reason.
        reason: String,
    },
    /// The JSON document claims a newer format version than this build reads.
    #[error(
        "highlight rules JSON uses format version {found}, but this build supports up to {supported}"
    )]
    UnsupportedVersion {
        /// Version found in the document.
        found: u32,
        /// Maximum version supported by this build.
        supported: u32,
    },
    /// The JSON document contains a credential-shaped field name.
    #[error("highlight rules JSON contains forbidden field \"{field}\"")]
    ForbiddenField {
        /// The offending key name (never its value).
        field: String,
    },
}

const fn default_enabled() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// One user-defined terminal keyword or regex highlight rule (R5).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomHighlightRule {
    /// Stable rule identifier.
    pub id: HighlightRuleId,
    /// Human-readable label shown in settings and menus.
    pub name: String,
    /// Literal keyword or regular expression pattern.
    pub pattern: String,
    /// Whether `pattern` is interpreted as a regular expression (`false` = literal).
    #[serde(default)]
    pub is_regex: bool,
    /// Whether matching is case-sensitive (defaults to `false`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub case_sensitive: bool,
    /// Semantic colour slot painted onto matching spans.
    #[serde(default)]
    pub color_slot: HighlightColorSlot,
    /// Whether the rule is currently active.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Whether this rule is global or scoped to a single session.
    #[serde(default)]
    pub scope: HighlightScope,
}

impl CustomHighlightRule {
    /// Creates and validates a new enabled custom highlight rule.
    ///
    /// # Errors
    ///
    /// Returns [`HighlightRuleProblem`] if `name` or `pattern` is empty,
    /// contains control characters, or exceeds length limits.
    pub fn new(
        name: impl Into<String>,
        pattern: impl Into<String>,
        is_regex: bool,
        color_slot: HighlightColorSlot,
        scope: HighlightScope,
    ) -> Result<Self, HighlightRuleProblem> {
        let name = name.into();
        let pattern = pattern.into();
        check_rule_name(&name)?;
        check_rule_pattern(&pattern)?;
        Ok(Self {
            id: HighlightRuleId::new(),
            name: name.trim().to_owned(),
            pattern,
            is_regex,
            case_sensitive: false,
            color_slot,
            enabled: true,
            scope,
        })
    }

    /// The name a rule gets when the user gives none: its pattern, cut to
    /// [`MAX_CUSTOM_HIGHLIGHT_NAME_CHARS`].
    #[must_use]
    pub fn default_name(pattern: &str) -> String {
        let cut: String = pattern
            .trim()
            .chars()
            .take(MAX_CUSTOM_HIGHLIGHT_NAME_CHARS)
            .collect();
        cut.trim_end().to_owned()
    }

    /// Validates this rule's name and pattern against all domain limits.
    ///
    /// # Errors
    ///
    /// Returns the first [`HighlightRuleProblem`] found.
    pub fn validate(&self) -> Result<(), HighlightRuleProblem> {
        check_rule_name(&self.name)?;
        check_rule_pattern(&self.pattern)?;
        Ok(())
    }
}

/// Validates a rule display name.
///
/// # Errors
///
/// Returns [`HighlightRuleProblem::EmptyName`], [`HighlightRuleProblem::InvalidName`],
/// or [`HighlightRuleProblem::NameTooLong`].
pub fn check_rule_name(name: &str) -> Result<(), HighlightRuleProblem> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(HighlightRuleProblem::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(HighlightRuleProblem::InvalidName);
    }
    if trimmed.chars().count() > MAX_CUSTOM_HIGHLIGHT_NAME_CHARS {
        return Err(HighlightRuleProblem::NameTooLong {
            max: MAX_CUSTOM_HIGHLIGHT_NAME_CHARS,
        });
    }
    Ok(())
}

/// Validates a rule literal or regex pattern's structural limits.
///
/// # Errors
///
/// Returns [`HighlightRuleProblem::EmptyPattern`], [`HighlightRuleProblem::InvalidPattern`],
/// or [`HighlightRuleProblem::PatternTooLong`].
pub fn check_rule_pattern(pattern: &str) -> Result<(), HighlightRuleProblem> {
    if pattern.trim().is_empty() {
        return Err(HighlightRuleProblem::EmptyPattern);
    }
    if pattern.chars().any(char::is_control) {
        return Err(HighlightRuleProblem::InvalidPattern);
    }
    if pattern.chars().count() > MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS {
        return Err(HighlightRuleProblem::PatternTooLong {
            max: MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS,
        });
    }
    Ok(())
}

/// Validates a slice of custom highlight rules (count limit, individual fields,
/// and duplicate identifiers).
///
/// # Errors
///
/// Returns the first [`HighlightRuleProblem`] found.
pub fn check_custom_highlight_rules(
    rules: &[CustomHighlightRule],
) -> Result<(), HighlightRuleProblem> {
    if rules.len() > MAX_CUSTOM_HIGHLIGHT_RULES {
        return Err(HighlightRuleProblem::TooManyRules {
            max: MAX_CUSTOM_HIGHLIGHT_RULES,
        });
    }
    let mut seen = HashSet::with_capacity(rules.len());
    for rule in rules {
        rule.validate()?;
        if !seen.insert(rule.id) {
            return Err(HighlightRuleProblem::DuplicateId { id: rule.id });
        }
    }
    Ok(())
}

/// Validates a bundle of global and session rules together. The two are separate lists,
/// so the count limit and the unique identifiers hold for each on its own.
///
/// # Errors
///
/// Returns the first [`HighlightRuleProblem`] found.
fn check_custom_highlight_bundle(
    rules: &[CustomHighlightRule],
) -> Result<(), HighlightRuleProblem> {
    for scope in HighlightScope::ALL {
        let list: Vec<_> = rules
            .iter()
            .filter(|rule| rule.scope == scope)
            .cloned()
            .collect();
        check_custom_highlight_rules(&list)?;
    }
    Ok(())
}

/// Versioned JSON wrapper used when importing or exporting custom highlight rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomHighlightRuleSet {
    /// Schema format version ([`CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION`]).
    pub version: u32,
    /// Ordered custom highlight rules.
    pub rules: Vec<CustomHighlightRule>,
}

/// Validates and serializes custom highlight rules to indented JSON for export.
///
/// # Errors
///
/// Returns [`HighlightRuleProblem`] if any rule is invalid, or if the rules of one scope
/// share an identifier or exceed [`MAX_CUSTOM_HIGHLIGHT_RULES`].
pub fn export_custom_highlight_rules_json(
    rules: &[CustomHighlightRule],
) -> Result<String, HighlightRuleProblem> {
    check_custom_highlight_bundle(rules)?;
    let bundle = CustomHighlightRuleSet {
        version: CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION,
        rules: rules.to_vec(),
    };
    serde_json::to_string_pretty(&bundle).map_err(|error| HighlightRuleProblem::InvalidJson {
        reason: error.to_string(),
    })
}

/// Parses and validates custom highlight rules from an imported JSON document.
///
/// Rejects malformed JSON, unknown fields, forbidden secret-shaped keys,
/// unsupported future format versions, invalid rule parameters, duplicate IDs,
/// and oversized bundles.
///
/// # Errors
///
/// Returns [`HighlightRuleProblem`] describing why the import was refused.
pub fn import_custom_highlight_rules_json(
    json: &str,
) -> Result<Vec<CustomHighlightRule>, HighlightRuleProblem> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|error| HighlightRuleProblem::InvalidJson {
            reason: error.to_string(),
        })?;
    if let Some(field) = find_forbidden_key(&value) {
        return Err(HighlightRuleProblem::ForbiddenField { field });
    }
    let Some(object) = value.as_object() else {
        return Err(HighlightRuleProblem::InvalidJson {
            reason: "root value must be a JSON object".to_owned(),
        });
    };
    let version = object
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| HighlightRuleProblem::InvalidJson {
            reason: "missing or non-integer \"version\" field".to_owned(),
        })?;
    if version == 0 {
        return Err(HighlightRuleProblem::InvalidJson {
            reason: "format version 0 is not valid".to_owned(),
        });
    }
    if version > CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION {
        return Err(HighlightRuleProblem::UnsupportedVersion {
            found: version,
            supported: CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION,
        });
    }

    let mut bundle: CustomHighlightRuleSet =
        serde_json::from_value(value).map_err(|error| HighlightRuleProblem::InvalidJson {
            reason: error.to_string(),
        })?;
    for rule in &mut bundle.rules {
        rule.name = rule.name.trim().to_owned();
    }
    check_custom_highlight_bundle(&bundle.rules)?;
    Ok(bundle.rules)
}

fn find_forbidden_key(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => map.iter().find_map(|(key, child)| {
            if FORBIDDEN_SECRET_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
                Some(key.clone())
            } else {
                find_forbidden_key(child)
            }
        }),
        serde_json::Value::Array(items) => items.iter().find_map(find_forbidden_key),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_rules_export_and_import_round_trip() {
        let mut r1 = CustomHighlightRule::new(
            "  OOM Killer  ",
            "Out of memory",
            false,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid literal rule");
        r1.case_sensitive = true;

        let mut r2 = CustomHighlightRule::new(
            "Pod Crash",
            r"CrashLoopBackOff|ImagePullBackOff",
            true,
            HighlightColorSlot::Yellow,
            HighlightScope::Session,
        )
        .expect("valid regex rule");
        r2.enabled = false;

        let rules = vec![r1.clone(), r2.clone()];
        let json = export_custom_highlight_rules_json(&rules).expect("exports");
        assert!(json.contains("\"version\": 1"), "{json}");
        assert!(!json.contains("password"), "{json}");

        let imported = import_custom_highlight_rules_json(&json).expect("imports");
        assert_eq!(imported, rules);
        assert_eq!(imported[0].name, "OOM Killer");
        assert!(imported[0].case_sensitive);
        assert!(!imported[1].enabled);
        assert_eq!(imported[1].scope, HighlightScope::Session);
    }

    #[test]
    fn empty_names_patterns_control_chars_and_bounds_are_rejected() {
        assert_eq!(
            CustomHighlightRule::new(
                "   ",
                "ERROR",
                false,
                HighlightColorSlot::Red,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::EmptyName)
        );
        assert_eq!(
            CustomHighlightRule::new(
                "bad\nname",
                "ERROR",
                false,
                HighlightColorSlot::Red,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::InvalidName)
        );
        assert_eq!(
            CustomHighlightRule::new(
                "n".repeat(MAX_CUSTOM_HIGHLIGHT_NAME_CHARS + 1),
                "ERROR",
                false,
                HighlightColorSlot::Red,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::NameTooLong {
                max: MAX_CUSTOM_HIGHLIGHT_NAME_CHARS
            })
        );
        assert_eq!(
            CustomHighlightRule::new(
                "Empty",
                "   ",
                false,
                HighlightColorSlot::Blue,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::EmptyPattern)
        );
        assert_eq!(
            CustomHighlightRule::new(
                "Control",
                "foo\0bar",
                false,
                HighlightColorSlot::Blue,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::InvalidPattern)
        );
        assert_eq!(
            CustomHighlightRule::new(
                "TooLong",
                "p".repeat(MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS + 1),
                true,
                HighlightColorSlot::Cyan,
                HighlightScope::Global,
            ),
            Err(HighlightRuleProblem::PatternTooLong {
                max: MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS
            })
        );

        // Exact boundaries are accepted.
        let boundary = CustomHighlightRule::new(
            "n".repeat(MAX_CUSTOM_HIGHLIGHT_NAME_CHARS),
            "p".repeat(MAX_CUSTOM_HIGHLIGHT_PATTERN_CHARS),
            true,
            HighlightColorSlot::Green,
            HighlightScope::Global,
        )
        .expect("exact max lengths succeed");
        assert_eq!(boundary.validate(), Ok(()));
    }

    #[test]
    fn a_rule_without_a_name_is_called_by_its_pattern_within_the_limit() {
        assert_eq!(CustomHighlightRule::default_name("  ERROR "), "ERROR");
        let long = CustomHighlightRule::default_name(&"错".repeat(200));
        assert_eq!(long.chars().count(), MAX_CUSTOM_HIGHLIGHT_NAME_CHARS);
        assert_eq!(check_rule_name(&long), Ok(()));
        let spaced = format!("{} tail", "a".repeat(MAX_CUSTOM_HIGHLIGHT_NAME_CHARS - 1));
        let spaced = CustomHighlightRule::default_name(&spaced);
        assert_eq!(spaced, "a".repeat(MAX_CUSTOM_HIGHLIGHT_NAME_CHARS - 1));
    }

    #[test]
    fn duplicate_ids_and_excess_rule_counts_are_rejected() {
        let rule = CustomHighlightRule::new(
            "Alert",
            "ALERT",
            false,
            HighlightColorSlot::Red,
            HighlightScope::Global,
        )
        .expect("valid");
        let dup_err = check_custom_highlight_rules(&[rule.clone(), rule.clone()])
            .expect_err("duplicate id rejected");
        assert_eq!(dup_err, HighlightRuleProblem::DuplicateId { id: rule.id });

        let too_many: Vec<CustomHighlightRule> = (0..=MAX_CUSTOM_HIGHLIGHT_RULES)
            .map(|i| {
                CustomHighlightRule::new(
                    format!("Rule {i}"),
                    format!("kw{i}"),
                    false,
                    HighlightColorSlot::Blue,
                    HighlightScope::Global,
                )
                .expect("valid")
            })
            .collect();
        assert_eq!(
            export_custom_highlight_rules_json(&too_many),
            Err(HighlightRuleProblem::TooManyRules {
                max: MAX_CUSTOM_HIGHLIGHT_RULES
            })
        );
    }

    #[test]
    fn full_global_and_session_lists_sharing_ids_round_trip_in_one_bundle() {
        let list = |scope| -> Vec<CustomHighlightRule> {
            (0..MAX_CUSTOM_HIGHLIGHT_RULES)
                .map(|i| {
                    let mut rule = CustomHighlightRule::new(
                        format!("Rule {i}"),
                        format!("kw{i}"),
                        false,
                        HighlightColorSlot::Blue,
                        scope,
                    )
                    .expect("valid");
                    rule.id = HighlightRuleId::from_uuid(Uuid::from_u128(i as u128));
                    rule
                })
                .collect()
        };
        let mut rules = list(HighlightScope::Global);
        rules.extend(list(HighlightScope::Session));
        let json = export_custom_highlight_rules_json(&rules).expect("exports");
        assert_eq!(import_custom_highlight_rules_json(&json), Ok(rules.clone()));

        // One more of either is still too many, and an id is unique within its list.
        for scope in HighlightScope::ALL {
            let mut more = rules.clone();
            more.push(list(scope)[0].clone());
            assert!(matches!(
                export_custom_highlight_rules_json(&more),
                Err(HighlightRuleProblem::TooManyRules { .. })
            ));
            let twice = [list(scope)[0].clone(), list(scope)[0].clone()];
            assert!(matches!(
                export_custom_highlight_rules_json(&twice),
                Err(HighlightRuleProblem::DuplicateId { .. })
            ));
        }
    }

    #[test]
    fn import_rejects_bad_json_future_versions_unknown_fields_and_secret_keys() {
        assert!(matches!(
            import_custom_highlight_rules_json("{not json"),
            Err(HighlightRuleProblem::InvalidJson { .. })
        ));
        assert!(matches!(
            import_custom_highlight_rules_json("[]"),
            Err(HighlightRuleProblem::InvalidJson { .. })
        ));
        assert!(matches!(
            import_custom_highlight_rules_json(r#"{"version":0,"rules":[]}"#),
            Err(HighlightRuleProblem::InvalidJson { .. })
        ));
        assert_eq!(
            import_custom_highlight_rules_json(r#"{"version":2,"rules":[]}"#),
            Err(HighlightRuleProblem::UnsupportedVersion {
                found: 2,
                supported: CUSTOM_HIGHLIGHT_RULES_FORMAT_VERSION
            })
        );
        assert!(matches!(
            import_custom_highlight_rules_json(r#"{"version":1,"rules":[],"extra":true}"#),
            Err(HighlightRuleProblem::InvalidJson { .. })
        ));

        let with_secret = r#"{"version":1,"rules":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"x","pattern":"y","password":"super-secret-value"}]}"#;
        let err = import_custom_highlight_rules_json(with_secret).expect_err("secret rejected");
        assert_eq!(
            err,
            HighlightRuleProblem::ForbiddenField {
                field: "password".to_owned()
            }
        );
        assert!(!err.to_string().contains("super-secret-value"));

        let bad_color = r#"{"version":1,"rules":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"x","pattern":"y","color_slot":"ultraviolet"}]}"#;
        assert!(matches!(
            import_custom_highlight_rules_json(bad_color),
            Err(HighlightRuleProblem::InvalidJson { .. })
        ));

        let empty_name = r#"{"version":1,"rules":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"  ","pattern":"y"}]}"#;
        assert_eq!(
            import_custom_highlight_rules_json(empty_name),
            Err(HighlightRuleProblem::EmptyName)
        );
    }
}
