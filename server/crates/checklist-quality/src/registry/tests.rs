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

fn lint_exception(expectation: &Finding, cap: usize) -> Entry {
    let mut entry = Entry::from(expectation);
    entry.cap = cap;
    entry.reason = Some(ExceptionReason::RequiredExternalSignature);
    entry.justification = Some("Required signature".into());
    entry.date = Some("2026-12-02".into());
    entry.review = Some("Independent review".into());
    entry
}

pub(crate) fn assess_fixture(
    expectations: &[Finding],
    measured: &[Finding],
    cap: usize,
) -> Vec<String> {
    let registry = Registry {
        entries: expectations
            .iter()
            .map(|finding| lint_exception(finding, cap))
            .collect(),
    };
    let mut findings = expectations.to_vec();
    findings.extend_from_slice(measured);
    compare(
        &BTreeMap::new(),
        &index(&registry, true).unwrap(),
        &findings,
        &complete_coverage(),
    )
    .issues
}

const RULE: &str = "rust-expect:clippy::too_many_lines";
const PATH: &str = "server/test.rs";

fn expectation(subject: &str, line: usize) -> Finding {
    let mut finding = Finding::new(RULE, format!("{PATH}::{subject}"), 1, 0).at(PATH, line);
    finding.expect = true;
    finding
}

#[test]
fn compiler_totals_use_all_recorded_caps_in_the_same_file() {
    let expectations = [expectation("first", 1), expectation("second", 8)];
    let measured = |value| {
        let mut measured = Finding::new(RULE, PATH, value, 60).at(PATH, 20);
        measured.clippy = true;
        measured
    };
    assert!(assess_fixture(&expectations, &[measured(160)], 80).is_empty());
    assert_eq!(
        assess_fixture(&expectations, &[measured(161)], 80),
        [format!(
            "{RULE} {PATH}: file total 161 exceeds recorded cap 160"
        )]
    );
    assert_eq!(
        assess_fixture(&expectations[..1], &[measured(160)], 80).len(),
        1
    );
}

#[test]
fn expectations_without_file_diagnostics_require_compiler_coverage() {
    let expectation = expectation("run", 1);
    let registry = Registry {
        entries: vec![lint_exception(&expectation, 80)],
    };
    let exceptions = index(&registry, true).unwrap();
    let baseline = BTreeMap::new();
    let findings = [expectation];
    assert_eq!(
        compare(&baseline, &exceptions, &findings, &Coverage::default()).clippy_pending,
        1
    );
    assert_eq!(
        compare(&baseline, &exceptions, &findings, &complete_coverage())
            .issues
            .len(),
        1
    );
    assert_eq!(
        compare(&baseline, &baseline, &findings, &complete_coverage())
            .issues
            .len(),
        1
    );
}

#[test]
fn an_unrecorded_diagnostic_cannot_use_caps_from_a_different_file() {
    let path = "server/other.rs";
    let mut measured = Finding::new(RULE, path, 61, 60).at(path, 5);
    measured.clippy = true;
    let issues = assess_fixture(&[expectation("run", 1)], &[measured], 80);
    assert!(issues.contains(&format!(
        "{RULE} {path}: file total 61 exceeds recorded cap 0"
    )));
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
        toml::from_str::<Registry>(&complete.replace("applied-migration", "temporary")).is_err()
    );
}
