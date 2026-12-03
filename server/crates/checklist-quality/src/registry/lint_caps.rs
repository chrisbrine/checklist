use std::collections::BTreeMap;

use super::{Entry, Key};
use crate::Finding;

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

    pub(super) fn issues(self) -> Vec<String> {
        self.measured
            .into_iter()
            .filter_map(|((rule, path), finding)| {
                let cap = self.allowed.get(&(rule, path)).copied().unwrap_or(0);
                let value = finding.value;
                (value as u128 > cap).then(|| {
                    format!("{rule} {path}: file total {value} exceeds recorded cap {cap}")
                })
            })
            .collect()
    }
}
