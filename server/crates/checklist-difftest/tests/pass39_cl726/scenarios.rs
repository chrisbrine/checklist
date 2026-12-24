//! Acceptance [0] & [1]: all 6 required impact scenarios, confidence taxonomy, source citations,
//! relevant modular check recommendations, and uncertain-coverage explanations over PG 19.

use super::env::{Cl726Env, Mcp, PROJECT, TRIAGE_PASS, Value, json};
use super::seed::seed_scenarios;

pub(super) async fn run(env: &Cl726Env, mcp: &mut Mcp) {
    seed_scenarios(env).await;
    verify_shared_overlap_regression_evidence_and_review(env, mcp).await;
    verify_seed_relations_and_workspace_prefix(env, mcp).await;
    verify_disjoint_macos_web_and_uncertain_coverage(env, mcp).await;
}

async fn verify_shared_overlap_regression_evidence_and_review(env: &Cl726Env, mcp: &mut Mcp) {
    let out = env
        .call_ok(
            mcp,
            json!({
                "project_id": PROJECT,
                "triage_id": TRIAGE_PASS,
                "paths": ["server/crates/checklist-store-native/src/file_scopes.rs"]
            }),
        )
        .await;
    verify_conflicts_and_regressions(&out);
    verify_evidence_and_reviews(&out);
    verify_checks_and_redaction(&out);
    verify_all_items_have_citations(&out);
}

fn verify_conflicts_and_regressions(out: &Value) {
    let conflicts = out["active_scope_conflicts"].as_array().unwrap();
    assert!(
        conflicts
            .iter()
            .any(|c| c["key"] == "CL-301" && c["confidence"] == "confirmed_overlap"),
        "{out}"
    );
    assert!(
        conflicts
            .iter()
            .any(|c| c["kind"] == "frozen_batch_scope_overlap"
                && c["batch_id"] == "batch-prepared-live"),
        "expected prepared unclaimed batch overlap: {conflicts:?}"
    );
    assert!(
        !conflicts.iter().any(|c| matches!(
            c["batch_id"].as_str(),
            Some("batch-hist-claimed" | "batch-active-claimed")
        )),
        "historical or already-claimed batch must not report frozen conflict: {conflicts:?}"
    );
    assert!(
        !conflicts.iter().any(|c| c["key"] == "CL-303"),
        "disjoint ticket conflicted: {out}"
    );
    let missing = out["missing_or_stale_scopes"].as_array().unwrap();
    assert!(
        missing
            .iter()
            .any(|m| m["key"] == "CL-302" && m["confidence"] == "missing_or_stale_scope_data"),
        "{out}"
    );
    let regs = out["past_regressions"].as_array().unwrap();
    assert!(
        regs.iter()
            .any(|r| r["finding_id"] == "find-reg-1" && r["source_ref"]["revision"] == 2),
        "{regs:?}"
    );
    assert!(
        regs.iter().any(|r| r["review_id"] == "rev-reg-fail"),
        "{regs:?}"
    );
    assert!(
        regs.iter()
            .any(|r| r["kind"] == "regression_ticket" && r["key"] == "CL-304"),
        "{regs:?}"
    );
}

fn verify_evidence_and_reviews(out: &Value) {
    let carried = out["carried_checks_at_risk"].as_array().unwrap();
    assert!(
        carried.iter().any(|c| {
            c["check_name"] == "carried_file_scope_gate" && c["requires_fresh_recheck"] == true
        }),
        "{carried:?}"
    );
    assert!(
        carried.iter().any(|c| {
            c["check_name"] == "checklist-store-native-unit" && c["invalidation_performed"] == false
        }),
        "{carried:?}"
    );
    let evs = out["stale_evidence"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "manifest" && e["manifest_id"] == "man-shared-1"),
        "{evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "source_capture" && e["capture_id"] == "cap-shared-1"),
        "{evs:?}"
    );
    assert!(
        evs.iter()
            .any(|e| e["target_kind"] == "attachment" && e["attachment_id"] == "att-proof-1"),
        "{evs:?}"
    );
    let reviews = out["independent_reviews_at_risk"].as_array().unwrap();
    assert!(
        reviews.iter().any(|r| {
            r["review_request_id"] == "rr-shared-open"
                && r["active_review_attempt_id"] == "att-review-live"
        }),
        "{reviews:?}"
    );
    assert!(
        reviews.iter().any(|r| {
            r["review_request_id"] == "rr-unscoped-open"
                && r["confidence"] == "missing_or_stale_scope_data"
        }),
        "unscoped review with AGENTS.md instruction_refs must surface: {reviews:?}"
    );
    assert!(
        carried.iter().any(|c| {
            c["check_name"] == "unscoped_carried_check"
                && c["confidence"] == "missing_or_stale_scope_data"
        }),
        "unscoped carried check must classify as missing_or_stale_scope_data: {carried:?}"
    );
    assert!(
        !reviews
            .iter()
            .any(|r| r["review_request_id"] == "rr-disjoint-open"),
        "{reviews:?}"
    );
}

async fn verify_seed_relations_and_workspace_prefix(env: &Cl726Env, mcp: &mut Mcp) {
    let rel = env
        .call_ok(
            mcp,
            json!({
                "project_id": PROJECT,
                "task_id": "CL-308",
                "paths": ["/workspaces/checklist/server/crates/checklist-store-native/src/file_scopes.rs"]
            }),
        )
        .await;
    let related = rel["related_tickets"].as_array().unwrap();
    assert!(
        !related.iter().any(|t| t["key"] == "CL-308"),
        "seed task must be excluded from related_tickets: {related:?}"
    );
    assert!(
        related
            .iter()
            .any(|t| t["key"] == "CL-309" && t["basis"]["kind"] == "ticket_relation"),
        "direct relation neighbor CL-309 must be seeded and returned: {related:?}"
    );
    let confs = rel["active_scope_conflicts"].as_array().unwrap();
    assert!(
        confs
            .iter()
            .any(|c| c["key"] == "CL-301" && c["confidence"] == "confirmed_overlap"),
        "workspace-prefixed path must match CL-301: {confs:?}"
    );
    let checks: Vec<&str> = rel["recommended_checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["target"].as_str())
        .collect();
    assert!(
        checks.contains(&"rust_crate:checklist-store-native"),
        "workspace-prefixed path must map crate check: {checks:?}"
    );
}

fn verify_checks_and_redaction(out: &Value) {
    let checks: Vec<&str> = out["recommended_checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["target"].as_str())
        .collect();
    assert!(
        checks.contains(&"rust_crate:checklist-store-native"),
        "{checks:?}"
    );
    assert!(
        !checks.contains(&"macos:check") && !checks.contains(&"web:tests"),
        "{checks:?}"
    );
    let raw = out.to_string();
    assert!(
        !raw.contains("/opt/homebrew/bin/git") && !raw.contains("/Users/chris"),
        "host path leaked: {raw}"
    );
}

async fn verify_disjoint_macos_web_and_uncertain_coverage(env: &Cl726Env, mcp: &mut Mcp) {
    let mac = env
        .call_ok(
            mcp,
            json!({"project_id": PROJECT, "paths": ["apps/macos/Sources/ChecklistApp/Main.swift"]}),
        )
        .await;
    assert!(
        mac["active_scope_conflicts"].as_array().unwrap().is_empty(),
        "{mac}"
    );
    assert!(
        mac["independent_reviews_at_risk"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{mac}"
    );
    let mac_checks: Vec<&str> = mac["recommended_checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["target"].as_str())
        .collect();
    assert_eq!(mac_checks, vec!["macos:check"]);

    let unknown = env
        .call_ok(
            mcp,
            json!({"project_id": PROJECT, "paths": ["custom/unknown_fixture.bin"]}),
        )
        .await;
    assert!(
        unknown["recommended_checks"].as_array().unwrap().is_empty(),
        "{unknown}"
    );
    let unc = unknown["uncertain_coverage"].as_array().unwrap();
    assert!(
        unc.iter()
            .any(|u| u["kind"] == "unmapped_path_no_check_target"
                && u["path"] == "custom/unknown_fixture.bin"),
        "{unc:?}"
    );
}

fn verify_all_items_have_citations(out: &Value) {
    for sec in [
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
        for item in out[sec].as_array().unwrap() {
            assert!(
                item["reason"].as_str().is_some_and(|s| !s.is_empty()),
                "{sec}: {item}"
            );
            assert!(item["basis"].is_object(), "{sec}: {item}");
            assert_eq!(item["source_ref"]["project_id"], PROJECT, "{sec}: {item}");
            assert!(item["source_ref"]["kind"].is_string() && item["source_ref"]["id"].is_string());
            assert!(matches!(
                item["confidence"].as_str(),
                Some("confirmed_overlap" | "inferred_risk" | "missing_or_stale_scope_data")
            ));
        }
    }
}
