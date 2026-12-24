//! Pure unit tests for modular check recommendations and uncertain-coverage explanations (CL-726).

use super::super::checks::plan_checks;
use super::super::db::{HydratedImpactEvidence, LoadedImpact, ProjectHeader};
use super::super::model::{CONFIRMED_OVERLAP, MISSING_OR_STALE};
use super::super::paths::normalize_proposed_path;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn empty_loaded(pool_truncated: bool, scope_truncated: bool) -> LoadedImpact {
    LoadedImpact {
        header: ProjectHeader {
            key_prefix: "CL".into(),
            revision: 7,
            policy_revision: 2,
        },
        seed_task: None,
        expected_revisions: Vec::new(),
        triage_members: BTreeSet::new(),
        active_attempts: Vec::new(),
        cross_project_overlaps: Vec::new(),
        project_file_scopes: Vec::new(),
        historical_scopes: Vec::new(),
        active_batches: Vec::new(),
        open_reviews: Vec::new(),
        tickets: Vec::new(),
        pool_truncated,
        scope_truncated,
        evidence: HydratedImpactEvidence::default(),
    }
}

fn targets(plan_items: &[Value]) -> Vec<&str> {
    plan_items
        .iter()
        .filter_map(|v| v["target"].as_str())
        .collect()
}

fn plan_targets(raw: &[&str]) -> (Vec<String>, Vec<Value>) {
    let paths: Vec<_> = raw
        .iter()
        .map(|p| normalize_proposed_path(p).unwrap())
        .collect();
    let plan = plan_checks(
        "proj-1",
        &paths,
        &empty_loaded(false, false),
        &[],
        (&[], &[], &[]),
    );
    let names = targets(&plan.recommended_checks)
        .into_iter()
        .map(str::to_owned)
        .collect();
    (names, plan.uncertain_coverage)
}

#[test]
fn recommends_only_relevant_rust_and_sql_checks() {
    let (t, uncertain) =
        plan_targets(&["server/crates/checklist-store-native-service/src/impact/sql/findings.sql"]);
    assert!(
        t.iter()
            .any(|s| s == "rust_crate:checklist-store-native-service"),
        "{t:?}"
    );
    assert!(t.iter().any(|s| s == "sql_plans"), "{t:?}");
    assert!(
        !t.iter().any(|s| s == "macos:check"),
        "must not recommend macos check: {t:?}"
    );
    assert!(
        !t.iter().any(|s| s == "web:tests"),
        "must not recommend web check: {t:?}"
    );
    assert!(uncertain.is_empty(), "{uncertain:?}");
}

#[test]
fn recommends_macos_only_for_macos_paths_and_web_only_for_web_paths() {
    assert_eq!(
        plan_targets(&["apps/macos/Sources/ChecklistApp/App.swift"]).0,
        vec!["macos:check"]
    );
    assert_eq!(
        plan_targets(&["/workspaces/checklist/apps/macos/Sources/ChecklistApp/App.swift"]).0,
        vec!["macos:check"]
    );
    assert_eq!(plan_targets(&["apps/web/board.js"]).0, vec!["web:tests"]);
    let (wt, _) = plan_targets(&["server/crates/checklist-web-core/src/lib.rs"]);
    assert!(
        wt.iter().any(|s| s == "rust_crate:checklist-web-core"),
        "{wt:?}"
    );
    assert!(wt.iter().any(|s| s == "wasm:checklist-web-core"), "{wt:?}");
}

#[test]
fn recommends_catalog_difftest_skills_and_agents_md_checks() {
    let (t, _) = plan_targets(&[
        "server/crates/checklist-api-registry/src/registry/routes.rs",
        "server/crates/checklist-difftest/tests/pass39_cl726/scenarios.rs",
        "skills/checklist/references/work.md",
        "docs/agents/code-quality-limits.md",
    ]);
    for expected in [
        "rust_crate:checklist-api-registry",
        "contract:catalog",
        "difftest:pass39_cl726",
        "skills:references",
        "quality:agents-md",
    ] {
        assert!(
            t.iter().any(|s| s == expected),
            "missing {expected} in {t:?}"
        );
    }
}

#[test]
fn explains_uncertain_coverage_for_unmapped_paths_missing_scopes_and_stale_inputs() {
    let paths = vec![normalize_proposed_path("custom/unmapped_asset.dat").unwrap()];
    let carried = vec![json!({
        "check_name": "custom_smoke_suite",
        "key": "CL-50",
        "confidence": CONFIRMED_OVERLAP,
        "source_ref": {"project_id": "proj-1", "kind": "manifest", "id": "m-1", "revision": 1}
    })];
    let missing_scopes = vec![json!({"task_id": "t-1"})];
    let stale_inputs = vec![json!({"task_id": "t-2"})];
    let manifests_missing = vec![json!({"manifest_id": "m-2"})];
    let plan = plan_checks(
        "proj-1",
        &paths,
        &empty_loaded(true, true),
        &carried,
        (&missing_scopes, &stale_inputs, &manifests_missing),
    );
    assert_eq!(
        targets(&plan.recommended_checks),
        vec!["recorded_check:custom_smoke_suite"]
    );
    let kinds: Vec<&str> = plan
        .uncertain_coverage
        .iter()
        .filter_map(|u| u["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"unmapped_path_no_check_target"),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&"active_work_missing_file_scopes"),
        "{kinds:?}"
    );
    assert!(kinds.contains(&"stale_caller_revisions"), "{kinds:?}");
    assert!(
        kinds.contains(&"manifest_missing_path_metadata"),
        "{kinds:?}"
    );
    assert!(kinds.contains(&"candidate_pool_truncated"), "{kinds:?}");
    assert!(kinds.contains(&"scope_discovery_truncated"), "{kinds:?}");
    assert!(
        plan.uncertain_coverage
            .iter()
            .all(|u| u["confidence"] == MISSING_OR_STALE)
    );
}
