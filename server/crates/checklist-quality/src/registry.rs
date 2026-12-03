mod moves;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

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
    for finding in findings {
        let key = (finding.rule.as_str(), finding.subject.as_str());
        let recorded = entries.remove(&key);
        result.record(finding, recorded, coverage);
    }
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
    matches!(rule, "rust-expect-reason" | "rust-expect-scope")
}

impl Assessment {
    fn record(&mut self, finding: &Finding, recorded: Option<&Entry>, coverage: &Coverage) {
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
        if lint_exception
            && !finding.clippy
            && let Some(entry) = recorded
        {
            if coverage.covers(&entry.compiler_configurations) {
                self.issues.push(format!(
                    "{} {} at {location}: expectation has no observed lint diagnostic",
                    finding.rule, finding.subject
                ));
            } else {
                self.clippy_pending += 1;
            }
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
}

#[cfg(test)]
mod tests {
    use super::Moves;
    use super::{Entry, ExceptionReason, Registry, compare, index, ratchet};
    use crate::Finding;
    use crate::compiler_coverage::{Coverage, UNLABELLED};
    use std::collections::BTreeMap;

    fn complete_coverage() -> Coverage {
        let mut coverage = Coverage::default();
        coverage.add(UNLABELLED);
        coverage
    }

    #[test]
    fn accepts_matching_findings_within_cap_and_rejects_growth_new_or_stale() {
        let legacy = Finding::new("source-file-lines", "a", 550, 500);
        let registry = Registry {
            entries: vec![Entry::from(&legacy)],
        };
        let baseline = index(&registry, false).unwrap();
        let none = BTreeMap::new();
        assert_eq!(
            compare(
                &baseline,
                &none,
                &[Finding::new("source-file-lines", "a", 510, 500)],
                &complete_coverage()
            )
            .covered,
            1
        );
        for findings in [
            vec![Finding::new("source-file-lines", "a", 551, 500)],
            vec![Finding::new("source-file-lines", "b", 501, 500)],
            vec![],
        ] {
            assert!(
                !compare(&baseline, &none, &findings, &complete_coverage())
                    .issues
                    .is_empty()
            );
        }
        assert!(ratchet(&baseline, &none, &Moves::default()).is_empty());
        assert_eq!(ratchet(&none, &baseline, &Moves::default()).len(), 1);
    }

    #[test]
    fn phase_a_suppressions_require_the_recorded_subject_and_cap() {
        let mut expect = Finding::new("rust-expect:dead_code", "a::method", 1, 0);
        expect.expect = true;
        for finding in [
            Finding::new("rust-allow", "a::method#dead_code", 1, 0),
            expect,
        ] {
            let registry = Registry {
                entries: vec![Entry::from(&finding)],
            };
            let baseline = index(&registry, false).unwrap();
            let assess = |findings: &[Finding]| {
                compare(&baseline, &BTreeMap::new(), findings, &complete_coverage())
            };
            let accepted = assess(std::slice::from_ref(&finding));
            assert_eq!(accepted.covered, 1, "{finding:?}");
            assert!(accepted.issues.is_empty());

            let mut new = finding.clone();
            new.subject.insert_str(0, "new::");
            let rejected = assess(&[finding.clone(), new]);
            assert_eq!(rejected.covered, 1);
            assert_eq!(rejected.issues.len(), 1);

            let repeated = crate::unique(vec![finding.clone(), finding.clone()], false);
            let growth = assess(&repeated);
            assert_eq!(growth.covered, 0);
            assert_eq!(growth.issues.len(), 1);
        }
    }

    fn measured_lint() -> Finding {
        let mut measured = Finding::new("rust-expect:clippy::too_many_lines", "a::method", 80, 60);
        measured.clippy = true;
        measured
    }

    fn lint_exception(measured: &Finding) -> Registry {
        let mut exception = Entry::from(measured);
        exception.origin = None;
        exception.reason = Some(ExceptionReason::RequiredExternalSignature);
        exception.justification = Some("Required signature".into());
        exception.date = Some("2026-12-02".into());
        exception.review = Some("Independent review".into());
        Registry {
            entries: vec![exception],
        }
    }

    #[test]
    fn an_expectation_never_substitutes_for_a_clippy_measurement() {
        let mut measured = measured_lint();
        let mut attr = Finding::new(&measured.rule, &measured.subject, 1, 0);
        attr.expect = true;
        let registry = lint_exception(&measured);
        let exceptions = index(&registry, true).unwrap();
        let baseline = BTreeMap::new();
        let complete = complete_coverage();
        assert_eq!(
            compare(
                &baseline,
                &exceptions,
                std::slice::from_ref(&attr),
                &Coverage::default()
            )
            .clippy_pending,
            1
        );
        assert_eq!(
            compare(&baseline, &exceptions, &[attr], &complete)
                .issues
                .len(),
            1
        );
        measured.expect = true;
        assert_eq!(
            compare(
                &baseline,
                &exceptions,
                std::slice::from_ref(&measured),
                &complete
            )
            .covered,
            1
        );
        measured.value += 1;
        assert_eq!(
            compare(&baseline, &exceptions, &[measured], &complete)
                .issues
                .len(),
            1
        );
    }

    #[test]
    fn lint_exceptions_and_expectation_attributes_must_match() {
        let mut measured = measured_lint();
        let registry = lint_exception(&measured);
        let exceptions = index(&registry, true).unwrap();
        let none = BTreeMap::new();
        let complete = complete_coverage();
        assert_eq!(
            compare(
                &none,
                &exceptions,
                std::slice::from_ref(&measured),
                &complete
            )
            .issues
            .len(),
            1
        );
        let baseline = Registry {
            entries: vec![Entry::from(&measured)],
        };
        measured.expect = true;
        assert_eq!(
            compare(
                &index(&baseline, false).unwrap(),
                &none,
                &[measured],
                &complete
            )
            .issues
            .len(),
            1
        );
    }

    #[test]
    fn exceptions_require_a_review_attempt_and_allowed_reason() {
        let base = "[[entries]]\nrule = 'migration-lines'\nsubject = '020000.sql'\ncap = 1160\nreason = 'applied-migration'\njustification = 'Splitting would invalidate recorded checksums.'\ndate = '2026-12-02'\n";
        let unreviewed = toml::from_str(base).unwrap();
        assert!(index(&unreviewed, true).is_err());
        let complete = format!("{base}review = 'review evidence'\n");
        let reviewed = toml::from_str(&complete).unwrap();
        assert!(index(&reviewed, true).is_ok());
        assert!(
            toml::from_str::<Registry>(&complete.replace("applied-migration", "temporary"))
                .is_err()
        );
    }
}
