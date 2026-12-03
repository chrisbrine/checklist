use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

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
    clippy: bool,
    previous: Option<&Path>,
    previous_exceptions: Option<&Path>,
) -> Result<Assessment> {
    let baseline = Registry::load(&root.join("quality/baseline.toml"))?;
    let exceptions = Registry::load(&root.join("quality/exceptions.toml"))?;
    let baseline = index(&baseline, false)?;
    let exceptions = index(&exceptions, true)?;
    let mut assessment = compare(&baseline, &exceptions, findings, clippy);
    if let Some(previous) = previous {
        let previous = Registry::load(previous)?;
        assessment
            .issues
            .extend(ratchet(&index(&previous, false)?, &baseline));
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

fn ratchet(old: &Index<'_>, new: &Index<'_>) -> Vec<String> {
    let mut issues = cap_growth(old, new, "baseline");
    issues.extend(
        new.keys()
            .filter(|key| !old.contains_key(key))
            .map(|key| format!("new baseline entry: {} {}", key.0, key.1)),
    );
    issues
}

fn cap_growth(old: &Index<'_>, new: &Index<'_>, registry: &str) -> Vec<String> {
    new.iter()
        .filter_map(|(key, entry)| {
            let prior = old.get(key)?;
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
        if exception {
            return key
                && !prohibited(&self.rule)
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
    clippy: bool,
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
        result.record(finding, recorded, clippy);
    }
    for ((rule, subject), entry) in entries {
        if !clippy && entry.origin.as_deref() == Some("clippy") {
            result.clippy_pending += 1;
        } else {
            result
                .issues
                .push(format!("unmatched registry entry: {rule} {subject}"));
        }
    }
    result
}

fn prohibited(rule: &str) -> bool {
    matches!(
        rule,
        "rust-allow" | "rust-expect-reason" | "rust-expect-scope"
    )
}

impl Assessment {
    fn record(&mut self, finding: &Finding, recorded: Option<&Entry>, clippy: bool) {
        let location = finding.location.as_ref().unwrap_or(&finding.subject);
        if finding.expect && !finding.clippy && recorded.is_some() {
            if clippy {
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
        if !prohibited(&finding.rule) && recorded.is_some_and(|cap| finding.value <= cap) {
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
    use super::{Entry, Registry, compare, index, ratchet};
    use crate::Finding;
    use std::collections::BTreeMap;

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
                true
            )
            .covered,
            1
        );
        for findings in [
            vec![Finding::new("source-file-lines", "a", 551, 500)],
            vec![Finding::new("source-file-lines", "b", 501, 500)],
            vec![],
        ] {
            assert!(!compare(&baseline, &none, &findings, true).issues.is_empty());
        }
        assert!(ratchet(&baseline, &none).is_empty());
        assert_eq!(ratchet(&none, &baseline).len(), 1);
    }

    #[test]
    fn tests_expect_entry_matches_and_forbids_even_baselined_allow() {
        let expect = Finding::new("rust-expect:dead_code", "a::method", 1, 0);
        let allow = Finding::new("rust-allow", "a::method#dead_code", 1, 0);
        let registry = Registry {
            entries: vec![Entry::from(&expect), Entry::from(&allow)],
        };
        let baseline = index(&registry, false).unwrap();
        let result = compare(&baseline, &BTreeMap::new(), &[expect, allow], true);
        assert_eq!(result.covered, 1);
        assert_eq!(result.issues.len(), 1);
        assert!(result.issues[0].starts_with("rust-allow"));
    }

    #[test]
    fn an_expectation_never_substitutes_for_a_clippy_measurement() {
        let mut measured = Finding::new("rust-expect:clippy::too_many_lines", "a::method", 80, 60);
        measured.clippy = true;
        let mut attr = Finding::new(&measured.rule, &measured.subject, 1, 0);
        attr.expect = true;
        let registry = Registry {
            entries: vec![Entry::from(&measured)],
        };
        let baseline = index(&registry, false).unwrap();
        assert_eq!(
            compare(&baseline, &BTreeMap::new(), &[attr.clone()], false).clippy_pending,
            1
        );
        assert_eq!(
            compare(&baseline, &BTreeMap::new(), &[attr], true)
                .issues
                .len(),
            1
        );
        measured.value += 1;
        assert_eq!(
            compare(&baseline, &BTreeMap::new(), &[measured], true)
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
