//! CL-631: Reproducible pre-change baseline measuring agent workflow effort
//! across discovery and all seven core Checklist workflows on a disposable board.

#[path = "identity_support/agent.rs"]
pub mod identity_fixture;

#[path = "workflow_effort/aggregate.rs"]
mod aggregate;
#[path = "workflow_effort/board.rs"]
mod board;
#[path = "workflow_effort/board_setup.rs"]
mod board_setup;
#[path = "workflow_effort/client.rs"]
mod client;
#[path = "workflow_effort/coord_flows.rs"]
mod coord_flows;
#[path = "workflow_effort/discovery.rs"]
mod discovery;
#[path = "workflow_effort/metrics.rs"]
mod metrics;
#[path = "workflow_effort/report.rs"]
mod report;
#[path = "workflow_effort/review_flows.rs"]
mod review_flows;
#[path = "workflow_effort/runner.rs"]
mod runner;
#[path = "workflow_effort/s3_stub.rs"]
mod s3_stub;
#[path = "workflow_effort/seed_lifecycle.rs"]
mod seed_lifecycle;
#[path = "workflow_effort/seed_tickets.rs"]
mod seed_tickets;
#[path = "workflow_effort/server.rs"]
mod server;
#[path = "workflow_effort/triage_flows.rs"]
mod triage_flows;
#[path = "workflow_effort/worker_flows.rs"]
mod worker_flows;

use aggregate::{aggregate_report, percentile_ms, percentile_nearest_rank};
use metrics::{
    DiscoveryCounts, DiscoverySample, HttpClasses, ReportMetadata, RunRecord, StepCounts,
    StepSample, TrafficTally, WorkflowRun,
};
use serde_json::json;
use std::{env, path::PathBuf};

#[test]
fn nearest_rank_percentiles_are_exact() {
    let samples = vec![900, 100, 500, 300, 700, 200, 800, 400, 600, 1000, 1100];
    assert_eq!(percentile_nearest_rank(&samples, 50), 600);
    assert_eq!(percentile_nearest_rank(&samples, 95), 1100);
    assert_eq!(percentile_ms(&samples, 50), 0.60);
    assert_eq!(percentile_ms(&samples, 95), 1.10);
    assert_eq!(percentile_nearest_rank(&[42], 50), 42);
    assert_eq!(percentile_nearest_rank(&[42], 95), 42);
}

#[test]
fn sanitizer_rejects_sensitive_leaks_and_accepts_clean_report() {
    let clean = "Synthetic baseline: 30 tickets, 6 calls, 0 retries, 42.10 ms.";
    assert!(report::verify_sanitized(clean, &["SECRET_NOTE_BODY"]).is_ok());
    for bad in [
        "Bearer agent.access.123",
        "token claim_token=abc",
        "path /home/agent/file",
        "live a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6",
        "leaked SECRET_NOTE_BODY here",
    ] {
        assert!(
            report::verify_sanitized(bad, &["SECRET_NOTE_BODY"]).is_err(),
            "expected sanitizer rejection for: {bad}"
        );
    }
}

#[test]
fn top_cost_ranking_identifies_largest_steps_per_role() {
    let report = sample_synthetic_report();
    assert_eq!(report.role_rankings.len(), 2);
    let worker = report
        .role_rankings
        .iter()
        .find(|r| r.role == "worker")
        .expect("worker ranking");
    assert_eq!(worker.by_wire_bytes[0].step, "task_context_full");
    assert_eq!(worker.by_service_p50_ms[0].step, "work_submit");
    assert_eq!(worker.by_http_requests[0].step, "work_submit");
    assert_eq!(worker.discovery_wire_bytes, 120_000);
}

#[test]
fn report_rendering_separates_discovery_and_service_time() {
    let report = sample_synthetic_report();
    let json_text = report::render_json(&report);
    let md_text = report::render_markdown(&report);
    assert!(report::verify_sanitized(&json_text, &board::forbidden_content_markers()).is_ok());
    assert!(report::verify_sanitized(&md_text, &board::forbidden_content_markers()).is_ok());
    assert!(md_text.contains("## Tool Discovery (Separate from Workflow Calls)"));
    assert!(md_text.contains("## Largest Cost Steps by Role"));
    assert!(md_text.contains("0.00 ms"));
    let parsed: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(parsed["discovery"][0]["timing"]["model_ms"], 0.0);
    assert_eq!(parsed["workflows"][0]["timing"]["model_ms"], 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_effort_smoke_single_run() {
    let Some(endpoint) = board::test_endpoint() else {
        eprintln!("workflow_effort_smoke_single_run skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let report = runner::execute_baseline(endpoint, 0, 1).await;
    assert_eq!(report.discovery.len(), 3);
    assert_eq!(report.workflows.len(), 9);
    assert_eq!(report.role_rankings.len(), 3);
    let retry_wf = report
        .workflows
        .iter()
        .find(|wf| wf.id == "pickup_conflict_retry")
        .expect("pickup_conflict_retry");
    assert_eq!(retry_wf.tally.retries, 1);
    let json_text = report::render_json(&report);
    let md_text = report::render_markdown(&report);
    let forbidden = board::forbidden_content_markers();
    report::verify_sanitized(&json_text, &forbidden).expect("smoke JSON sanitized");
    report::verify_sanitized(&md_text, &forbidden).expect("smoke Markdown sanitized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "generates repeated baseline comparison report against disposable PostgreSQL 19"]
async fn generate_workflow_effort_baseline() {
    let endpoint = board::test_endpoint()
        .expect("set CHECKLIST_TEST_DATABASE_URL to generate workflow effort baseline");
    let warmup = env::var("CHECKLIST_EFFORT_WARMUP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let runs = env::var("CHECKLIST_EFFORT_RUNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(11);
    let baseline = runner::execute_baseline(endpoint, warmup, runs).await;
    let forbidden = board::forbidden_content_markers();
    if let Some(dir) = env::var_os("CHECKLIST_EFFORT_OUT_DIR") {
        report::write_report_files(&PathBuf::from(dir), &baseline, &forbidden);
    } else {
        let md = report::render_markdown(&baseline);
        report::verify_sanitized(&md, &forbidden).expect("baseline Markdown sanitized");
        println!("{md}");
    }
}

fn sample_synthetic_report() -> metrics::BaselineReport {
    let run = RunRecord {
        discovery: vec![
            sample_discovery("worker", 80, 120_000),
            sample_discovery("coordinator", 84, 128_000),
        ],
        workflows: vec![WorkflowRun {
            id: "sample_wf".to_owned(),
            group: "pickup".to_owned(),
            primary_role: "worker".to_owned(),
            steps: vec![
                sample_step("worker", "task_context_full", 1, 18_000, 1_500),
                sample_step("worker", "work_submit", 2, 4_000, 6_000),
                sample_step("coordinator", "triage_list", 1, 9_000, 2_000),
            ],
        }],
    };
    let meta = ReportMetadata {
        server_version: "0.1.0".to_owned(),
        client_version: "0.1.0".to_owned(),
        mcp_protocol: "2026-07-28".to_owned(),
        postgres_version: "19.0".to_owned(),
        build_profile: "debug".to_owned(),
        git_commit: "working-tree".to_owned(),
        warmup_runs: 1,
        measured_runs: 1,
    };
    aggregate_report(
        meta,
        json!({
            "projects": 2, "project_brief_bytes": 1536, "pinned_decisions": 5,
            "statuses": 5, "tags": 6, "agent_rule_changes": "allowed", "epics": 3,
            "tickets_by_state": {"queued_ready":10,"queued_draft":2,"active":4,"review":4,"blocked":2,"done":8},
            "ticket_brief_bytes": 500, "acceptance_items_per_ticket": 3,
            "seeded_notes_total": 40, "tickets_with_notes": 10,
            "prerequisite_links": {"satisfied_done":1,"open_blocking":1},
            "preexisting_triages": {"unstarted_plan_members":4,"active_orchestrated_members":3},
            "synthetic_attachment_bytes": 320, "synthetic_review_report_bytes": 240,
        }),
        &[run],
    )
}

fn sample_discovery(role: &str, tools: u64, wire: u64) -> DiscoverySample {
    DiscoverySample {
        counts: DiscoveryCounts {
            role: role.to_owned(),
            granted_roles: vec![role.to_owned()],
            pages: 1,
            tool_count: tools,
            deprecated_field_tools: 3,
            deprecated_fields: 5,
            mcp_calls: 1,
            http_requests: 1,
            request_bytes: 120,
            response_wire_bytes: wire,
            tools_array_bytes: wire - 100,
            description_prose_bytes: wire / 3,
            input_schema_bytes: wire / 2,
            set_counts: [tools, 0, 0, 0, 0],
        },
        client_us: 4_000,
        service_us: 3_000,
        driver_us: 1_000,
    }
}

fn sample_step(role: &str, step: &str, http: u64, wire: u64, svc_us: u64) -> StepSample {
    StepSample {
        counts: StepCounts {
            role: role.to_owned(),
            step: step.to_owned(),
            tool: step.to_owned(),
            tally: TrafficTally {
                mcp_calls: 1,
                http_requests: http,
                http_classes: HttpClasses {
                    mcp: 1,
                    command_admission: http.saturating_sub(1),
                    ..HttpClasses::default()
                },
                operation_waits: 0,
                retries: 0,
                request_bytes: 200,
                response_wire_bytes: wire,
                structured_content_bytes: wire / 2,
            },
        },
        client_us: svc_us + 500,
        service_us: svc_us,
        driver_us: 500,
    }
}
