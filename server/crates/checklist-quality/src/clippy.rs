use std::collections::BTreeSet;
use std::io::BufRead;

use serde::Deserialize;

use crate::tree::{Tree, join};
use crate::{Finding, Result};

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum CargoEvent {
    CompilerMessage {
        message: Diagnostic,
    },
    BuildFinished {
        success: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Diagnostic {
    code: Option<Code>,
    message: String,
    spans: Vec<Span>,
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

#[derive(Deserialize)]
struct Span {
    file_name: String,
    is_primary: bool,
    line_start: usize,
    column_start: usize,
}

#[derive(Default)]
pub(crate) struct Seen(BTreeSet<(String, usize, String, String)>);

pub(crate) fn findings(stream: impl BufRead, tree: &Tree, seen: &mut Seen) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    let mut successful = false;
    for line in stream.lines() {
        match serde_json::from_str(&line?)? {
            CargoEvent::CompilerMessage { message } => {
                findings.extend(message.findings(tree, seen)?)
            }
            CargoEvent::BuildFinished { success } => successful = success,
            CargoEvent::Other => (),
        }
    }
    if successful {
        Ok(findings)
    } else {
        Err("Clippy input has no successful Cargo build-finished event".into())
    }
}

impl Diagnostic {
    fn findings(&self, tree: &Tree, seen: &mut Seen) -> Result<Vec<Finding>> {
        let Some(code) = self
            .code
            .as_ref()
            .map(|code| code.code.as_str())
            .filter(|code| relevant(code))
        else {
            return Ok(Vec::new());
        };
        self.spans
            .iter()
            .filter(|span| span.is_primary)
            .filter_map(|span| {
                let location = format!("{}:{}", join("server", &span.file_name), span.line_start);
                let measurement = if code.starts_with("clippy::") {
                    &self.message
                } else {
                    ""
                };
                seen.0
                    .insert((location, span.column_start, code.into(), measurement.into()))
                    .then(|| self.finding(tree, code, span))
            })
            .collect()
    }

    fn finding(&self, tree: &Tree, code: &str, span: &Span) -> Result<Finding> {
        let path = join("server", &span.file_name);
        let rust = tree
            .files
            .get(&path)
            .and_then(|file| file.rust.as_ref())
            .ok_or_else(|| format!("Clippy path {path} could not be matched to source"))?;
        let (line, column) = (span.line_start, span.column_start);
        let subject = rust
            .item_at(line, column)
            .ok_or_else(|| format!("no Rust item for diagnostic at {path}:{line}:{column}"))?;
        let (value, limit) = measure(code, &self.message, rust.nesting_at(line, column))
            .map_err(|error| format!("{path}:{line}:{column}: {error}"))?;
        let mut finding =
            Finding::new(&format!("rust-expect:{code}"), subject, value, limit).at(&path, line);
        finding.clippy = true;
        Ok(finding)
    }
}

fn relevant(code: &str) -> bool {
    code.starts_with("unused_")
        || matches!(
            code,
            "dead_code"
                | "unreachable_code"
                | "unreachable_pub"
                | "unfulfilled_lint_expectations"
                | "clippy::too_many_lines"
                | "clippy::cognitive_complexity"
                | "clippy::too_many_arguments"
                | "clippy::excessive_nesting"
        )
}

fn measure(code: &str, message: &str, depth: usize) -> Result<(usize, usize)> {
    match code {
        "clippy::too_many_lines"
        | "clippy::cognitive_complexity"
        | "clippy::too_many_arguments" => {
            let (actual, limit) = message
                .strip_suffix(')')
                .and_then(|message| message.rsplit_once('('))
                .and_then(|(_, count)| count.split_once('/'))
                .ok_or_else(|| format!("unrecognized measured Clippy diagnostic: {message}"))?;
            Ok((actual.parse()?, limit.parse()?))
        }
        "clippy::excessive_nesting" => Ok((depth.max(5), 4)),
        _ => Ok((1, 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::{measure, relevant};

    #[test]
    fn keeps_only_planned_lints_and_measures_the_diagnostic() {
        assert!(relevant("unreachable_pub"));
        assert!(relevant("clippy::too_many_arguments"));
        assert!(!relevant("clippy::needless_pass_by_value"));
        assert_eq!(
            measure("clippy::too_many_arguments", "too many arguments (9/6)", 0).unwrap(),
            (9, 6)
        );
        assert_eq!(
            measure(
                "clippy::too_many_lines",
                "this function has too many lines (61/60)",
                0
            )
            .unwrap(),
            (61, 60)
        );
        assert_eq!(
            measure(
                "clippy::cognitive_complexity",
                "cognitive complexity of (18/15)",
                0
            )
            .unwrap(),
            (18, 15)
        );
        assert!(measure("clippy::cognitive_complexity", "malformed", 0).is_err());
        assert_eq!(
            measure("clippy::excessive_nesting", "too nested", 7).unwrap(),
            (7, 4)
        );
        assert_eq!(
            measure("clippy::excessive_nesting", "too nested", 4).unwrap(),
            (5, 4)
        );
    }
}
