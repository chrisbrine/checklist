//! Pure unit tests for `work_impact_preview` paths, redaction, input validation, and all 6 scenarios (CL-726).

#[path = "tests/checks.rs"]
mod checks;
#[path = "tests/fixture.rs"]
mod fixture;

use super::analyze::{collect_scope_conflicts, evaluate_stale_inputs};
use super::checks::plan_checks;
use super::evidence::collect_evidence_risk;
use super::format::{ImpactSections, build_response};
use super::input::parse_query;
use super::model::{CONFIRMED_OVERLAP, INFERRED_RISK, MISSING_OR_STALE};
use super::paths::{
    OverlapRelation, build_signals, match_stored_path, normalize_proposed_path,
    sanitize_stored_path,
};
use super::profiles::build_ticket_profiles;
use super::tickets::{
    collect_acceptance_at_risk, collect_past_regressions, collect_related_tickets,
};
use fixture::build_fixture_loaded;
use serde_json::{Value, json};

#[test]
fn normalizes_paths_rejects_traversal_and_redacts_host_prefixes() {
    let p = normalize_proposed_path("./server/crates/checklist-store-native/src/file_scopes.rs/")
        .unwrap();
    assert_eq!(
        p.relative,
        "server/crates/checklist-store-native/src/file_scopes.rs"
    );
    assert_eq!(
        p.canonical,
        "/server/crates/checklist-store-native/src/file_scopes.rs"
    );

    for bad in [
        "",
        "/",
        ".",
        "../secret.rs",
        "a\\b.rs",
        "C:/foo",
        "a\0b",
        "a\nb",
    ] {
        assert!(
            normalize_proposed_path(bad).is_err(),
            "expected error for {bad:?}"
        );
    }

    assert_eq!(
        sanitize_stored_path("/srv/ai/workspaces/checklist/server/crates/foo/src/lib.rs")
            .as_deref(),
        Some("server/crates/foo/src/lib.rs")
    );
    assert_eq!(
        sanitize_stored_path("/workspaces/checklist/apps/web/app.js").as_deref(),
        Some("apps/web/app.js")
    );
    assert_eq!(
        sanitize_stored_path("/Users/chris/secret-repo/server/src/a.rs"),
        None
    );
    assert_eq!(sanitize_stored_path("/opt/homebrew/bin/git"), None);

    let host_dir = "/Users/chris/private-checkout/server/crates/checklist-store-native/src";
    let (rel, matched) = match_stored_path(&p, host_dir, host_dir)
        .expect("host-prefixed ancestor should match without leaking prefix");
    assert_eq!(rel, OverlapRelation::Ancestor);
    assert_eq!(matched, "server/crates/checklist-store-native/src");
    assert!(!matched.contains("Users") && !matched.contains("private-checkout"));
}

#[test]
fn disjoint_crates_share_no_false_positive_tokens() {
    let p =
        normalize_proposed_path("server/crates/checklist-store-native/src/file_scopes.rs").unwrap();
    let signals = build_signals(&[p], &[]);
    let disjoint = signals.match_text(
        "Update server/crates/checklist-store-backup-records/src/prune.rs to prune old backups.",
    );
    assert!(
        !disjoint.has_match(),
        "disjoint crate matched: {disjoint:?}"
    );

    let related = signals.match_text("Tighten checklist-store-native file_scopes verification.");
    assert!(related.has_match());
    assert!(related.token_hits.iter().any(|t| t == "file_scopes"));
}

#[test]
fn parse_query_validates_bounds_and_defaults() {
    assert!(parse_query(&json!({})).is_err());
    assert!(parse_query(&json!({"paths": []})).is_err());
    let too_many: Vec<String> = (0..101).map(|i| format!("src/f{i}.rs")).collect();
    assert!(parse_query(&json!({"paths": too_many})).is_err());
    assert!(parse_query(&json!({"paths": ["src/a.rs"], "limit": 0})).is_err());
    assert!(parse_query(&json!({"paths": ["src/a.rs"], "limit": 51})).is_err());
    assert!(
        parse_query(&json!({"paths": ["src/a.rs"], "expected_task_revisions": {"t1": 0}})).is_err()
    );

    let ok = parse_query(&json!({"paths": ["src/a.rs", "./src/a.rs"]})).unwrap();
    assert_eq!(ok.paths.len(), 1);
    assert!(ok.include_completed);
    assert_eq!(ok.limit, 15);
}

#[test]
fn pipeline_covers_all_six_scenarios_confidence_and_redaction() {
    let args = json!({
        "paths": ["server/crates/checklist-store-native/src/file_scopes.rs"],
        "triage_id": "tri-1",
        "expected_task_revisions": {"t-shared": 1, "t-trashed": 2}
    });
    let query = parse_query(&args).unwrap();
    let signals = build_signals(&query.paths, &query.keywords);
    let loaded = build_fixture_loaded();

    let stale = evaluate_stale_inputs(&query, &loaded);
    let (conflicts, missing) = collect_scope_conflicts("proj-1", &query, &loaded);
    let profiles = build_ticket_profiles(&query, &signals, &loaded);
    let related = collect_related_tickets("proj-1", &query, &loaded, &profiles);
    let regressions = collect_past_regressions("proj-1", &signals, &loaded, &profiles);
    let acceptance = collect_acceptance_at_risk("proj-1", &signals, &loaded, &profiles);
    let evidence = collect_evidence_risk("proj-1", &query.paths, &signals, &loaded, &profiles);
    let checks = plan_checks(
        "proj-1",
        &query.paths,
        &loaded,
        &evidence.carried_checks,
        (&missing, &stale, &evidence.manifests_missing_paths),
    );
    let out = build_response(
        "proj-1",
        &query,
        &loaded,
        ImpactSections {
            stale_input_details: stale,
            active_scope_conflicts: conflicts,
            missing_or_stale_scopes: missing,
            related_tickets: related,
            past_regressions: regressions,
            acceptance_criteria_at_risk: acceptance,
            evidence,
            checks,
        },
    );

    assert_read_only_and_stale(&out);
    assert_six_scenarios(&out);
    assert_all_sections_have_citations(&out);
}

fn assert_read_only_and_stale(out: &Value) {
    assert_eq!(out["read_only"], true);
    assert_eq!(out["grants_authority"], false);
    assert_eq!(out["stale_inputs"], true);
    assert_eq!(out["recheck_before_action"], true);
    let rows = out["stale_input_details"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|r| r["task_id"] == "t-shared" && r["actual_revision"] == 4)
    );
    assert!(rows.iter().any(|r| r["task_id"] == "t-trashed"
        && r["reason"] == "ticket_unavailable"
        && r["key"].is_null()));
}

fn assert_six_scenarios(out: &Value) {
    assert_conflicts_and_regressions(out);
    assert_evidence_and_reviews(out);
}

fn assert_conflicts_and_regressions(out: &Value) {
    let confs = out["active_scope_conflicts"].as_array().unwrap();
    assert!(
        confs
            .iter()
            .any(|c| c["task_id"] == "t-shared" && c["confidence"] == CONFIRMED_OVERLAP)
    );
    assert!(
        confs
            .iter()
            .any(|c| c["kind"] == "protected_resource_conflict" && c["holder"]["redacted"] == true)
    );
    assert!(
        confs
            .iter()
            .any(|c| c["kind"] == "frozen_batch_scope_overlap" && c["batch_id"] == "batch-1")
    );
    assert!(!confs.iter().any(|c| c["task_id"] == "t-disjoint"));

    let miss = out["missing_or_stale_scopes"].as_array().unwrap();
    assert!(
        miss.iter()
            .any(|m| m["task_id"] == "t-unscoped" && m["confidence"] == MISSING_OR_STALE)
    );

    let raw = out.to_string();
    assert!(!raw.contains("CL-999"), "disjoint ticket leaked: {raw}");
    assert!(!raw.contains("Users/chris"), "host path leaked: {raw}");

    let regs = out["past_regressions"].as_array().unwrap();
    assert!(
        regs.iter()
            .any(|r| r["kind"] == "historical_finding" && r["finding_id"] == "find-1")
    );
    assert!(
        regs.iter()
            .any(|r| r["kind"] == "failed_review_verdict" && r["review_id"] == "rev-fail")
    );
    assert!(
        regs.iter()
            .any(|r| r["kind"] == "regression_ticket" && r["task_id"] == "t-reg")
    );
}

fn assert_evidence_and_reviews(out: &Value) {
    let carried = out["carried_checks_at_risk"].as_array().unwrap();
    assert!(carried.iter().any(
        |c| c["carried_kind"] == "carried_evidence_ref" && c["requires_fresh_recheck"] == true
    ));
    assert!(
        carried
            .iter()
            .any(|c| c["carried_kind"] == "manifest_passing_check"
                && c["invalidation_performed"] == false)
    );

    let evs = out["stale_evidence"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "manifest" && e["manifest_id"] == "man-1")
    );
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "source_capture" && e["capture_id"] == "cap-1")
    );
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "attachment" && e["attachment_id"] == "att-1")
    );

    let revs = out["independent_reviews_at_risk"].as_array().unwrap();
    assert!(revs.iter().any(|r| r["review_request_id"] == "rr-1" && r["active_review_attempt_id"] == "att-rev"));
    assert!(!revs.iter().any(|r| r["review_request_id"] == "rr-disjoint"));
}

fn assert_all_sections_have_citations(out: &Value) {
    for section in [
        "active_scope_conflicts",
        "missing_or_stale_scopes",
        "related_tickets",
        "past_regressions",
        "acceptance_criteria_at_risk",
        "stale_evidence",
        "carried_checks_at_risk",
        "independent_reviews_at_risk",
        "recommended_checks",
        "uncertain_coverage",
    ] {
        for item in out[section].as_array().unwrap() {
            assert!(
                item["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "{section}: {item}"
            );
            assert!(item["basis"].is_object(), "{section}: {item}");
            let conf = item["confidence"].as_str().unwrap_or("");
            assert!(matches!(
                conf,
                CONFIRMED_OVERLAP | INFERRED_RISK | MISSING_OR_STALE
            ));
            assert_eq!(
                item["source_ref"]["project_id"], "proj-1",
                "{section}: {item}"
            );
            assert!(item["source_ref"]["kind"].is_string() && item["source_ref"]["id"].is_string());
        }
    }
}
