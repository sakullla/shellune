//! A reusable batch definition has no hosts, credentials, run or retry state.
use crate::{
    BatchStep, FailurePolicy, MAX_BATCH_CONCURRENCY, MAX_BATCH_STEPS, MAX_STEP_COMMAND_CHARS,
    MaintenanceStep, TemplatePart, TemplateVariable, parse_template,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TemplateId(Uuid);

impl Default for TemplateId {
    fn default() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Command { text: String, parameters: bool },
    Maintenance(MaintenanceStep),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchTemplate {
    pub id: TemplateId,
    pub name: String,
    pub description: String,
    #[serde(deserialize_with = "read_steps")]
    pub steps: Vec<Step>,
    pub concurrency: u32,
    pub on_failure: FailurePolicy,
}

// Serde otherwise reports unknown operation names without saying which
// step needs attention. Reject the document before it can be edited.
fn read_steps<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Step>, D::Error> {
    struct Steps;
    impl<'de> serde::de::Visitor<'de> for Steps {
        type Value = Vec<Step>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of template steps")
        }
        fn visit_seq<S: serde::de::SeqAccess<'de>>(
            self,
            mut seq: S,
        ) -> Result<Self::Value, S::Error> {
            let mut steps = Vec::new();
            while let Some(step) = seq.next_element().map_err(|err| {
                <S::Error as serde::de::Error>::custom(format!("Step {}: {err}", steps.len() + 1))
            })? {
                if steps.len() == MAX_BATCH_STEPS {
                    return Err(serde::de::Error::custom(Problem::Steps));
                }
                steps.push(step);
            }
            Ok(steps)
        }
    }
    deserializer.deserialize_seq(Steps)
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    #[error("Enter a template name without control characters")]
    Name,
    #[error("Use 1 to {MAX_BATCH_STEPS} steps")]
    Steps,
    #[error("Concurrency must be 1 to {MAX_BATCH_CONCURRENCY}")]
    Concurrency,
    #[error("Step {0} needs a command of 1 to {MAX_STEP_COMMAND_CHARS} characters")]
    Command(usize),
    #[error("Step {0} has an invalid parameter at line {1}, column {2}")]
    Syntax(usize, usize, usize),
    #[error("Step {0} has conflicting defaults for {1}")]
    Conflict(usize, String),
    #[error("Step {0} needs a value for {1}")]
    Missing(usize, String),
}

impl BatchTemplate {
    /// Validate stored text and collect defaults in first-use order. Inspect all
    /// occurrences, including repeated variables within an individual step.
    pub fn parameters(&self) -> Result<Vec<TemplateVariable>, Problem> {
        if self.name.is_empty()
            || self.name.trim() != self.name
            || self.name.chars().any(char::is_control)
        {
            return Err(Problem::Name);
        }
        if !(1..=MAX_BATCH_STEPS).contains(&self.steps.len()) {
            return Err(Problem::Steps);
        }
        if !(1..=MAX_BATCH_CONCURRENCY).contains(&self.concurrency) {
            return Err(Problem::Concurrency);
        }
        let mut vars: Vec<TemplateVariable> = Vec::new();
        let mut indexes = HashMap::<String, usize>::new();
        for (i, step) in self.steps.iter().enumerate() {
            let Step::Command { text, parameters } = step else {
                continue;
            };
            if text.trim().is_empty() || text.chars().count() > MAX_STEP_COMMAND_CHARS {
                return Err(Problem::Command(i + 1));
            }
            if !parameters {
                continue;
            }
            let parsed = parse_template(text).map_err(|e| {
                let (line, col) = e.line_column(text);
                Problem::Syntax(i + 1, line, col)
            })?;
            for part in parsed.parts() {
                let TemplatePart::Variable { name, default, .. } = part else {
                    continue;
                };
                let index = *indexes.entry(name.clone()).or_insert_with(|| {
                    vars.push(TemplateVariable {
                        name: name.clone(),
                        default: None,
                    });
                    vars.len() - 1
                });
                let var = &mut vars[index];
                if let Some(value) = default {
                    if var.default.as_ref().is_some_and(|old| old != value) {
                        return Err(Problem::Conflict(i + 1, name.clone()));
                    }
                    var.default = Some(value.clone());
                }
            }
        }
        Ok(vars)
    }

    /// Substitute literally, once. Check while appending so a large value
    /// repeated thousands of times cannot grow an unbounded temporary string.
    pub fn expand(&self, given: &HashMap<String, String>) -> Result<Vec<BatchStep>, Problem> {
        let defaults: HashMap<_, _> = self
            .parameters()?
            .into_iter()
            .filter_map(|v| v.default.map(|d| (v.name, d)))
            .collect();
        self.steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                let (text, parameters) = match step {
                    Step::Command { text, parameters } => (text, parameters),
                    Step::Maintenance(op) => return Ok(BatchStep::maintenance(*op)),
                };
                if !parameters {
                    return BatchStep::new(text.clone()).map_err(|_| Problem::Command(i + 1));
                }
                let parsed = parse_template(text).map_err(|e| {
                    let (line, col) = e.line_column(text);
                    Problem::Syntax(i + 1, line, col)
                })?;
                let mut output = String::new();
                let mut remaining = MAX_STEP_COMMAND_CHARS;
                for part in parsed.parts() {
                    let value = match part {
                        TemplatePart::Text(s) => s,
                        TemplatePart::Variable { name, .. } => given
                            .get(name)
                            .or_else(|| defaults.get(name))
                            .filter(|v| !v.trim().is_empty())
                            .ok_or_else(|| Problem::Missing(i + 1, name.clone()))?,
                    };
                    remaining = remaining
                        .checked_sub(value.chars().count())
                        .ok_or(Problem::Command(i + 1))?;
                    output.push_str(value);
                }
                BatchStep::new(output).map_err(|_| Problem::Command(i + 1))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> BatchTemplate {
        BatchTemplate {
            id: TemplateId::default(),
            name: "周末维护".into(),
            description: String::new(),
            steps: vec![
                Step::Command {
                    text: r"systemctl status {{service}} \{{literal}}".into(),
                    parameters: true,
                },
                Step::Command {
                    text: "journalctl -u {{service}} -n {{lines:50}}".into(),
                    parameters: true,
                },
                Step::Command {
                    text: "{{untouched}}\n".into(),
                    parameters: false,
                },
                Step::Maintenance(MaintenanceStep::RebootIfNeeded),
                Step::Command {
                    text: MaintenanceStep::RebootIfNeeded.command(),
                    parameters: false,
                },
            ],
            concurrency: 3,
            on_failure: FailurePolicy::SkipHost,
        }
    }
    #[test]
    fn only_explicit_parameters_expand_once_and_operations_retain_identity() {
        let t = sample();
        assert_eq!(t.parameters().unwrap().len(), 2);
        assert_eq!(
            t.expand(&HashMap::new()),
            Err(Problem::Missing(1, "service".into()))
        );
        let steps = t
            .expand(&HashMap::from([("service".into(), "{{x}}".into())]))
            .unwrap();
        assert_eq!(steps[0].command(), "systemctl status {{x}} {{literal}}");
        assert_eq!(steps[1].command(), "journalctl -u {{x}} -n 50");
        assert_eq!(steps[2].command(), "{{untouched}}\n");
        assert_eq!(steps[3].operation(), Some(MaintenanceStep::RebootIfNeeded));
        assert_eq!(steps[4].operation(), None);
    }
    #[test]
    fn multiline_templates_preserve_text_and_identify_the_bad_step_and_line() {
        let mut t = sample();
        t.steps[0] = Step::Command {
            text: "echo abc\n  {{bad name}}".into(),
            parameters: true,
        };
        assert_eq!(t.parameters(), Err(Problem::Syntax(1, 2, 3)));
        t.steps[0] = Step::Command {
            text: "echo abc\n  {{service}}".into(),
            parameters: true,
        };
        let steps = t
            .expand(&HashMap::from([("service".into(), "nginx".into())]))
            .unwrap();
        assert_eq!(steps[0].command(), "echo abc\n  nginx");
        let damaged = serde_json::to_string(&t)
            .unwrap()
            .replace("reboot_if_needed", "obsolete");
        let err = serde_json::from_str::<BatchTemplate>(&damaged).unwrap_err();
        assert!(err.to_string().contains("Step 4"), "{err}");
    }

    #[test]
    fn ambiguous_or_invalid_parameters_and_limits_fail_before_application() {
        let mut t = sample();
        assert_eq!(
            t.expand(&HashMap::from([(
                "service".into(),
                "x".repeat(MAX_STEP_COMMAND_CHARS)
            )])),
            Err(Problem::Command(1))
        );
        t.steps.push(Step::Command {
            text: "{{lines:5}}".into(),
            parameters: true,
        });
        assert_eq!(t.parameters(), Err(Problem::Conflict(6, "lines".into())));
        t.steps[5] = Step::Command {
            text: "{{x:a}}{{x:b}}".into(),
            parameters: true,
        };
        assert_eq!(t.parameters(), Err(Problem::Conflict(6, "x".into())));
        t.steps[5] = Step::Command {
            text: "{{oops".into(),
            parameters: true,
        };
        assert_eq!(t.parameters(), Err(Problem::Syntax(6, 1, 1)));
        t.steps[5] = Step::Command {
            text: " ".into(),
            parameters: false,
        };
        assert_eq!(t.parameters(), Err(Problem::Command(6)));
        t.steps
            .resize(33, Step::Maintenance(MaintenanceStep::Inspect));
        assert_eq!(t.parameters(), Err(Problem::Steps));
        t.steps.truncate(1);
        t.concurrency = 0;
        assert_eq!(t.parameters(), Err(Problem::Concurrency));
    }
}
