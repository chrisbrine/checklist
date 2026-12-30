//! CL-666: Before-and-after workflow effort comparison and repeatable budget guards.

#[path = "workflow_effort_compare/budgets.rs"]
mod budgets;
#[path = "workflow_effort_compare/compare_model.rs"]
mod compare_model;
#[path = "workflow_effort_compare/compare_render.rs"]
mod compare_render;
#[path = "workflow_effort_compare/v2_coord.rs"]
mod v2_coord;
#[path = "workflow_effort_compare/v2_review.rs"]
mod v2_review;
#[path = "workflow_effort_compare/v2_runner.rs"]
mod v2_runner;
#[path = "workflow_effort_compare/v2_worker.rs"]
mod v2_worker;

// Shared disposable board & HTTPS harness from CL-631.
#[path = "workflow_effort_compare/board.rs"]
mod board;
#[path = "workflow_effort_compare/board_setup.rs"]
mod board_setup;
#[path = "workflow_effort_compare/client.rs"]
mod client;
pub use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;
#[path = "workflow_effort_compare/seed_lifecycle.rs"]
mod seed_lifecycle;
#[path = "workflow_effort_compare/seed_tickets.rs"]
mod seed_tickets;
#[path = "workflow_effort_compare/server.rs"]
mod server;

// Shared metric aggregation, discovery & sanitizer from CL-631.
#[path = "workflow_effort_compare/aggregate.rs"]
mod aggregate;
#[path = "workflow_effort_compare/discovery.rs"]
mod discovery;
#[path = "workflow_effort_compare/metrics.rs"]
mod metrics;
#[path = "workflow_effort_compare/sanitize.rs"]
mod sanitize;

use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};

fn all_forbidden_markers() -> Vec<&'static str> {
    let mut markers = board::forbidden_content_markers();
    markers.push(v2_worker::OWNER_DIRECTION_MARKER);
    markers
}

fn load_json(path: &PathBuf) -> Value {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("parse workflow effort JSON")
}

const EMBEDDED_BASELINE_JSON: &str =
    include_str!("../../../../docs/server/workflow-effort-baseline.json");

fn load_baseline() -> Value {
    if let Some(p) = env::var_os("CHECKLIST_EFFORT_BASELINE_JSON") {
        return load_json(&PathBuf::from(p));
    }
    serde_json::from_str(EMBEDDED_BASELINE_JSON).expect("parse embedded workflow effort baseline")
}

#[test]
fn comparison_delta_math_and_regression_detector() {
    assert_eq!(compare_model::pct_delta(100.0, 25.0), -75.0);
    assert_eq!(compare_model::pct_delta(4.0, 5.0), 25.0);
    assert_eq!(compare_model::pct_delta(0.0, 0.0), 0.0);
    let base = load_baseline();
    let wfs = base["workflows"].as_array().expect("workflows");
    assert_eq!(
        (base["discovery"].as_array().unwrap().len(), wfs.len()),
        (3, 9)
    );
    let mut worse = wfs[0].clone();
    worse["mcp_calls"] = json!(compare_model::num(&worse, "mcp_calls") + 1);
    worse["response_wire_bytes"] = json!(compare_model::num(&worse, "response_wire_bytes") + 500);
    let d = vec![compare_model::PairDelta {
        baseline_id: "pickup_clean".into(),
        current_id: "pickup_clean".into(),
        role: "worker".into(),
        before: wfs[0].clone(),
        after: worse,
    }];
    assert_eq!(compare_model::detect_regressions(&[], &d, &[]).len(), 2);
}

#[test]
fn comparison_report_rendering_sanitization_and_budget_faults() {
    let baseline = load_baseline();
    let (v2_json, ok_checks) = synthetic_v2_json();
    assert!(budgets::check_all_budgets(&v2_json, &ok_checks).is_ok());
    let mut bad_json = v2_json.clone();
    bad_json["workflows"][0]["mcp_calls"] = json!(9);
    let mut bad_checks = ok_checks.clone();
    bad_checks.lost_directions = 1;
    let errs = budgets::check_all_budgets(&bad_json, &bad_checks).expect_err("expected failures");
    assert!(errs.iter().any(|e| e.contains("pickup_clean_v2 mcp_calls")));
    assert!(errs.iter().any(|e| e.contains("lost_directions=1")));

    let cmp = compare_model::build_comparison(&baseline, &baseline, v2_json, ok_checks);
    let json_text = compare_render::render_comparison_json(&cmp);
    let md_text = compare_render::render_comparison_markdown(&cmp);
    let forbidden = all_forbidden_markers();
    sanitize::verify_sanitized(&json_text, &forbidden).expect("synthetic JSON clean");
    sanitize::verify_sanitized(&md_text, &forbidden).expect("synthetic MD clean");
    for h in [
        "## Measurements That Cannot Be Directly Compared",
        "## Regression Investigation",
        "## Agreed Budget Guards",
        "## Unresolved Limitations",
    ] {
        assert!(md_text.contains(h), "missing {h}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_effort_budget_guards_single_run() {
    let Some(endpoint) = board::test_endpoint() else {
        eprintln!(
            "workflow_effort_budget_guards_single_run skipped: CHECKLIST_TEST_DATABASE_URL unset"
        );
        return;
    };
    let output = v2_runner::execute_v2(endpoint, 0, 1).await;
    let v2_json = output.report.to_json();
    if let Err(violations) = budgets::check_all_budgets(&v2_json, &output.correctness) {
        panic!(
            "workflow effort budget guard failed:\n{}",
            violations.join("\n")
        );
    }
    let text = serde_json::to_string(&v2_json).expect("serialize v2");
    sanitize::verify_sanitized(&text, &all_forbidden_markers()).expect("v2 sanitized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "generates 1+11 before-vs-after workflow effort comparison against disposable PG 19"]
async fn generate_workflow_effort_comparison() {
    let endpoint = board::test_endpoint().expect("set CHECKLIST_TEST_DATABASE_URL");
    let (warmup, runs) = board::run_counts_from_env();
    let baseline = load_baseline();
    let legacy_path = PathBuf::from(
        env::var("CHECKLIST_EFFORT_LEGACY_JSON").expect("set CHECKLIST_EFFORT_LEGACY_JSON"),
    );
    let legacy_after = load_json(&legacy_path);
    let v2 = v2_runner::execute_v2(endpoint, warmup, runs).await;
    let cmp = compare_model::build_comparison(
        &baseline,
        &legacy_after,
        v2.report.to_json(),
        v2.correctness,
    );
    let forbidden = all_forbidden_markers();
    if let Some(dir) = env::var_os("CHECKLIST_EFFORT_OUT_DIR") {
        compare_render::write_comparison_files(&PathBuf::from(dir), &cmp, &forbidden);
    } else {
        let md = compare_render::render_comparison_markdown(&cmp);
        sanitize::verify_sanitized(&md, &forbidden).expect("comparison MD sanitized");
        println!("{md}");
    }
}

fn synthetic_v2_json() -> (Value, v2_runner::CorrectnessSummary) {
    let timing = json!({"client_p50_ms": 30.0, "client_p95_ms": 35.0, "service_p50_ms": 20.0, "service_p95_ms": 25.0, "model_ms": 0.0});
    let disc: Vec<Value> = budgets::DISCOVERY_BUDGETS.iter().map(|&(role, mt, mw, mc)| {
        json!({"role": role, "tool_count": mt - 5, "deprecated_fields": 0, "response_wire_bytes": mw - 10_000, "tools_array_bytes": mc - 10_000, "timing": timing})
    }).collect();
    let wfs: Vec<Value> = budgets::WORKFLOW_BUDGETS.iter().map(|&(id, mc, mr, mw, _)| {
        json!({"id": id, "group": budgets::base_id(id), "primary_role": "worker", "mcp_calls": mc, "http_requests": mc, "retries": mr, "response_wire_bytes": mw / 2, "structured_content_bytes": mw / 4, "timing": timing})
    }).collect();
    let doc = json!({
        "metadata": {"server_version": "0.1.0", "client_version": "0.1.0", "mcp_protocol": "2026-07-28", "postgres_version": "19.0", "build_profile": "debug", "git_commit": "working-tree", "warmup_runs": 1, "measured_runs": 1},
        "scenario_inputs": {"projects": 2, "tickets_total": 30, "seeded_notes_total": 40},
        "discovery": disc, "workflows": wfs,
    });
    let checks = v2_runner::CorrectnessSummary {
        lost_directions: 0,
        duplicate_effects: 0,
        stale_conflict_prevented: true,
        preflight_mutated_state: false,
        review_completed_to_done: true,
        all_steps_succeeded: true,
    };
    (doc, checks)
}

#[test]
fn nearest_rank_percentiles_are_exact() {
    let samples = vec![900, 100, 500, 300, 700, 200, 800, 400, 600, 1000, 1100];
    assert_eq!(aggregate::percentile_nearest_rank(&samples, 50), 600);
    assert_eq!(aggregate::percentile_nearest_rank(&samples, 95), 1100);
    assert_eq!(aggregate::percentile_ms(&samples, 50), 0.60);
    assert_eq!(aggregate::percentile_ms(&samples, 95), 1.10);
    assert_eq!(aggregate::percentile_nearest_rank(&[42], 50), 42);
    assert_eq!(aggregate::percentile_nearest_rank(&[42], 95), 42);
}
