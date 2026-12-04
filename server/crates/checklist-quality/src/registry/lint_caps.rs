use std::collections::BTreeMap;

use super::{Assessment, Entry, Index, Key};
use crate::Finding;
use crate::compiler_coverage::matches_measurement;

const NESTING: &str = "rust-expect:clippy::excessive_nesting";

pub(super) struct LintCaps<'a> {
    measured: BTreeMap<Key<'a>, &'a Finding>,
    allowed: BTreeMap<Key<'a>, u128>,
}

impl<'a> LintCaps<'a> {
    pub(super) fn new(findings: &'a [Finding]) -> Self {
        let measured = findings
            .iter()
            .filter(|finding| Self::measures(finding))
            .map(|finding| ((finding.rule.as_str(), finding.subject.as_str()), finding))
            .collect();
        Self {
            measured,
            allowed: BTreeMap::new(),
        }
    }

    pub(super) fn measures(finding: &Finding) -> bool {
        finding.clippy && finding.rule.starts_with("rust-expect:")
    }

    pub(super) fn register(&mut self, finding: &'a Finding, entry: &Entry) -> bool {
        let Some((path, _)) = finding
            .location
            .as_deref()
            .and_then(|site| site.rsplit_once(':'))
        else {
            return false;
        };
        let key = (finding.rule.as_str(), path);
        *self.allowed.entry(key).or_default() += entry.cap as u128;
        self.measured.contains_key(&key)
    }

    pub(super) fn assess(self, entries: &mut Index<'a>, result: &mut Assessment) {
        for (key, finding) in self.measured {
            let item_cap = self.allowed.get(&key).copied().unwrap_or(0);
            assess_file(key, finding, item_cap, entries, result);
        }
    }
}

fn assess_file<'a>(
    key @ (rule, path): Key<'a>,
    finding: &Finding,
    item_cap: u128,
    entries: &mut Index<'a>,
    result: &mut Assessment,
) {
    let recorded = entries.get(&key).copied().filter(|entry| {
        // The nesting cap bounds the file across cfg-selected subsets.
        entry.origin.as_deref() == Some("clippy")
            && (rule == NESTING
                || matches_measurement(
                    &entry.compiler_configurations,
                    &finding.compiler_configurations,
                ))
    });
    let cap = if let Some(entry) = recorded {
        // An explicit file cap already includes item diagnostics.
        entries.remove(&key);
        entry.cap as u128
    } else {
        item_cap
    };
    let value = finding.value;
    if value as u128 > cap {
        result.issues.push(format!(
            "{rule} {path}: file total {value} exceeds recorded cap {cap}"
        ));
    } else if recorded.is_some() {
        result.covered += 1;
    }
}
