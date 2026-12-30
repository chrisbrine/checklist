mod lint_caps;
mod moves;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use lint_caps::LintCaps;
use moves::Moves;
use serde::{Deserialize, Serialize};

use crate::compiler_coverage::{Coverage, valid_label};
use crate::{Finding, Result};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    pub(crate) entries: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    rule: String,
    subject: String,
    cap: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    added: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    compiler_configurations: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<ExceptionReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    justification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ExceptionReason {
    Generated,
    AppliedMigration,
    VerbatimFormatOrFixture,
    DeclarativeTable,
    RequiredExternalSignature,
}

impl From<&Finding> for Entry {
    fn from(finding: &Finding) -> Self {
        Self {
            rule: finding.rule.clone(),
            subject: finding.subject.clone(),
            cap: finding.value,
            added: None,
            origin: finding.clippy.then(|| "clippy".into()),
            compiler_configurations: finding.compiler_configurations.clone(),
            location: finding.location.clone(),
            reason: None,
            justification: None,
            date: None,
            review: None,
        }
    }
}

impl Registry {
    fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()).into())
    }

    pub(crate) fn serialize(&self) -> Result<String> {
        let mut output = String::from("entries = [\n");
        for entry in &self.entries {
            let value = toml::Value::try_from(entry)?;
            output.push_str(&format!("  {value},\n"));
        }
        output.push_str("]\n");
        Ok(output)
    }
}

type Key<'a> = (&'a str, &'a str);
type Index<'a> = BTreeMap<Key<'a>, &'a Entry>;

#[derive(Default)]
pub(crate) struct Assessment {
    pub(crate) covered: usize,
    pub(crate) clippy_pending: usize,
    pub(crate) issues: Vec<String>,
}

pub(crate) fn assess(
    root: &Path,
    findings: &[Finding],
    coverage: &Coverage,
    previous: Option<&Path>,
    previous_exceptions: Option<&Path>,
) -> Result<Assessment> {
    let baseline = Registry::load(&root.join("quality/baseline.toml"))?;
    let exceptions = Registry::load(&root.join("quality/exceptions.toml"))?;
    let baseline = index(&baseline, false)?;
    let exceptions = index(&exceptions, true)?;
    let mut assessment = compare(&baseline, &exceptions, findings, coverage);
    let moves = Moves::load(&root.join("quality/moves"))?;
    if let Some(previous) = previous {
        let previous = Registry::load(previous)?;
        assessment
            .issues
            .extend(ratchet(&index(&previous, false)?, &baseline, &moves));
    }
    if let Some(previous) = previous_exceptions {
        assessment.issues.extend(cap_growth(
            &index(&Registry::load(previous)?, true)?,
            &exceptions,
            "exception",
        ));
    }
    Ok(assessment)
}

fn ratchet(old: &Index<'_>, new: &Index<'_>, moves: &Moves) -> Vec<String> {
    let mut issues = cap_growth(old, new, "baseline");
    issues.extend(moves.added_key_issues(old, new));
    issues
}

fn cap_growth(old: &Index<'_>, new: &Index<'_>, registry: &str) -> Vec<String> {
    new.iter()
        .filter_map(|(key, entry)| {
            let prior = old.get(key)?;
            if entry.origin != prior.origin {
                return Some(format!("{registry} origin changed: {} {}", key.0, key.1));
            }
            (entry.cap > prior.cap).then(|| {
                format!(
                    "{registry} cap grew: {} {} ({} > {})",
                    key.0, key.1, entry.cap, prior.cap
                )
            })
        })
        .collect()
}

fn index(registry: &Registry, exception: bool) -> Result<Index<'_>> {
    let mut entries = BTreeMap::new();
    for entry in &registry.entries {
        let key = (entry.rule.as_str(), entry.subject.as_str());
        if entries.insert(key, entry).is_some() {
            return Err(format!("duplicate registry key {} {}", key.0, key.1).into());
        }
        if !entry.valid(exception) {
            return Err(format!("invalid registry entry {} {}", key.0, key.1).into());
        }
    }
    Ok(entries)
}

impl Entry {
    fn valid(&self, exception: bool) -> bool {
        let key = !self.rule.trim().is_empty() && !self.subject.trim().is_empty() && self.cap > 0;
        let lint = self.rule.starts_with("rust-expect:");
        if !self.compiler_configurations.is_empty()
            && (!lint
                || !self
                    .compiler_configurations
                    .iter()
                    .all(|config| valid_label(config)))
        {
            return false;
        }
        if exception {
            return key
                && self.added.is_none()
                && self.rule != "rust-allow"
                && !invalid_expectation(&self.rule)
                && self.origin.is_none()
                && self.reason.is_some()
                && nonempty(&self.justification)
                && nonempty(&self.review)
                && self.date.as_deref().is_some_and(valid_date);
        }
        key && matches!(self.origin.as_deref(), None | Some("clippy"))
            && self.reason.is_none()
            && self.justification.is_none()
            && self.date.is_none()
            && self.review.is_none()
    }
}

fn nonempty(value: &Option<String>) -> bool {
    value.as_ref().is_some_and(|value| !value.trim().is_empty())
}

fn valid_date(date: &str) -> bool {
    let parts: Vec<_> = date.split('-').collect();
    let [year, month, day] = parts.as_slice() else {
        return false;
    };
    let shape = year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && parts
            .iter()
            .all(|part| part.bytes().all(|c| c.is_ascii_digit()));
    shape
        && month
            .parse::<u8>()
            .is_ok_and(|month| (1..=12).contains(&month))
        && day.parse::<u8>().is_ok_and(|day| (1..=31).contains(&day))
}

fn compare(
    baseline: &Index<'_>,
    exceptions: &Index<'_>,
    findings: &[Finding],
    coverage: &Coverage,
) -> Assessment {
    let mut result = Assessment::default();
    let mut entries = baseline.clone();
    for (&key, &exception) in exceptions {
        if entries.insert(key, exception).is_some() {
            result.issues.push(format!(
                "entry appears in both registries: {} {}",
                key.0, key.1
            ));
        }
    }
    let mut lint_caps = LintCaps::new(findings);
    for finding in findings
        .iter()
        .filter(|finding| !LintCaps::measures(finding))
    {
        let key = (finding.rule.as_str(), finding.subject.as_str());
        let recorded = entries.remove(&key);
        result.record(finding, recorded, coverage, &mut lint_caps);
    }
    lint_caps.assess(&mut entries, &mut result);
    for ((rule, subject), entry) in entries {
        if entry.origin.as_deref() == Some("clippy")
            && !coverage.covers(&entry.compiler_configurations)
        {
            result.clippy_pending += 1;
        } else {
            result
                .issues
                .push(format!("unmatched registry entry: {rule} {subject}"));
        }
    }
    result
}

fn invalid_expectation(rule: &str) -> bool {
    matches!(
        rule,
        "rust-expect-reason" | "rust-expect-scope" | "rust-macro-suppression"
    )
}

impl Assessment {
    fn record<'a>(
        &mut self,
        finding: &'a Finding,
        recorded: Option<&Entry>,
        coverage: &Coverage,
        lint_caps: &mut LintCaps<'a>,
    ) {
        let location = finding.location.as_ref().unwrap_or(&finding.subject);
        let lint_exception = recorded.is_some_and(|entry| {
            entry.reason.is_some() && finding.rule.starts_with("rust-expect:")
        });
        let baseline_expect = finding.expect
            && !finding.clippy
            && recorded.is_some_and(|entry| entry.reason.is_none() && entry.origin.is_none());
        if finding.expect != (lint_exception || baseline_expect) {
            self.issues.push(format!(
                "{} {} at {location}: item-level expectation and lint exception must match",
                finding.rule, finding.subject
            ));
            return;
        }
        let measured =
            finding.expect && recorded.is_some_and(|entry| lint_caps.register(finding, entry));
        if lint_exception
            && !measured
            && let Some(entry) = recorded
        {
            self.record_unobserved_expectation(finding, location, entry, coverage);
            return;
        }
        let recorded = recorded.map(|entry| entry.cap);
        if !invalid_expectation(&finding.rule) && recorded.is_some_and(|cap| finding.value <= cap) {
            self.covered += 1;
            return;
        }
        let cap = recorded.map_or(String::new(), |cap| format!(", recorded cap {cap}"));
        self.issues.push(format!(
            "{} {} at {location}: {} (limit {}{cap})",
            finding.rule, finding.subject, finding.value, finding.limit
        ));
    }

    fn record_unobserved_expectation(&mut self, finding: &Finding, location: &str, entry: &Entry, coverage: &Coverage) {
        if coverage.covers(&entry.compiler_configurations) {
            self.issues.push(format!("{} {} at {location}: expectation has no observed lint diagnostic in its file", finding.rule, finding.subject));
        } else {
            self.clippy_pending += 1;
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::assess_fixture;
