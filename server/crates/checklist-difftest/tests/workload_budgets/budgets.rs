//! Workload budget evaluator, bounded-label checks, and privacy sanitization.

use super::budget_table::WORKFLOW_BUDGETS;
use super::fixture::{CANARY_RAW_ARG, CANARY_TICKET_BODY};
use super::runner::WorkflowMeasurement;
use serde_json::Value;

pub(crate) const ALLOWED_CATEGORIES: &[&str] = &[
    "reads",
    "claims",
    "change_feeds",
    "retention",
    "background_queues",
    "backups",
];

pub(crate) const ALLOWED_WORKFLOWS: &[&str] = &[
    "read_ticket_page_compact",
    "read_task_context",
    "read_browser_rich_tickets",
    "claim_work_productive",
    "claim_work_contended",
    "claim_work_lock_wait",
    "change_feed_initial",
    "change_feed_steady_empty",
    "retention_scan_turn",
    "queue_claim_productive",
    "queue_claim_empty_poll",
    "backup_preseal_batch",
    "backup_incremental_capture",
];

const FORBIDDEN_PATTERNS: &[&str] = &[
    "Bearer ",
    "agent.access.",
    "owner.access.",
    "machine.access.",
    "claim_token",
    "AGE-SECRET-KEY-",
    "-----BEGIN ",
    "/workspaces/",
    "/home/",
    "/Users/",
    "/tmp/",
    "a3854aea-",
    "project-identity",
    "other-project",
    CANARY_TICKET_BODY,
    CANARY_RAW_ARG,
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkflowBudget {
    pub(crate) id: &'static str,
    pub(crate) category: &'static str,
    pub(crate) max_queries: u64,
    pub(crate) max_pg_result_bytes: u64,
    pub(crate) max_app_result_bytes: u64,
    pub(crate) max_temp_bytes: u64,
    pub(crate) max_buffer_reads: u64,
    pub(crate) max_buffer_reads_per_result: Option<f64>,
    pub(crate) max_empty_claims: u64,
    pub(crate) max_tx_max_ms: f64,
    pub(crate) max_lock_wait_ms: u64,
    pub(crate) max_window_peak_alloc_bytes: u64,
}

pub(crate) fn find_budget(id: &str) -> Option<&'static WorkflowBudget> {
    WORKFLOW_BUDGETS.iter().find(|b| b.id == id)
}

pub(crate) fn evaluate_measurement(
    m: &WorkflowMeasurement,
    budget: &WorkflowBudget,
) -> Vec<String> {
    let mut errs = Vec::new();
    let pairs = [
        ("queries", m.wire.query_count(), budget.max_queries),
        (
            "pg_result_bytes",
            m.wire.pg_result_bytes,
            budget.max_pg_result_bytes,
        ),
        (
            "app_result_bytes",
            m.outcome.app_result_bytes,
            budget.max_app_result_bytes,
        ),
        ("temp_bytes", m.temp_bytes(), budget.max_temp_bytes),
        ("buffer_reads", m.buffer_reads(), budget.max_buffer_reads),
        (
            "empty_claims",
            m.outcome.empty_claims,
            budget.max_empty_claims,
        ),
        (
            "lock_wait_ms",
            m.lock_waits.max_wait_ms,
            budget.max_lock_wait_ms,
        ),
        (
            "window_peak_alloc_bytes",
            m.memory.allocator_usage.window_peak_allocated_bytes,
            budget.max_window_peak_alloc_bytes,
        ),
    ];
    for (metric, actual, limit) in pairs {
        check_u64(&mut errs, m.id, metric, actual, limit);
    }
    check_rates(m, budget, &mut errs);
    errs
}

fn check_rates(m: &WorkflowMeasurement, budget: &WorkflowBudget, errs: &mut Vec<String>) {
    let tx_max_ms = m.wire.tx_max_us as f64 / 1000.0;
    if tx_max_ms > budget.max_tx_max_ms {
        errs.push(format!(
            "{} tx_max_ms {:.2} > budget {:.2}",
            m.id, tx_max_ms, budget.max_tx_max_ms
        ));
    }
    if let (Some(actual), Some(limit)) = (
        m.buffer_reads_per_useful_result(),
        budget.max_buffer_reads_per_result,
    ) && actual > limit
    {
        errs.push(format!(
            "{} buffer_reads_per_useful_result {:.1} > budget {:.1}",
            m.id, actual, limit
        ));
    }
}

pub(crate) fn evaluate_all(measurements: &[WorkflowMeasurement]) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    for budget in WORKFLOW_BUDGETS {
        let Some(m) = measurements.iter().find(|row| row.id == budget.id) else {
            errs.push(format!("missing workflow measurement: {}", budget.id));
            continue;
        };
        if m.category != budget.category {
            errs.push(format!(
                "{} category {} != expected {}",
                m.id, m.category, budget.category
            ));
        }
        if m.attribution.db_delta.is_none() {
            errs.push(format!(
                "{} window attribution invalidated: {}",
                m.id,
                m.attribution.status.label()
            ));
        }
        errs.extend(evaluate_measurement(m, budget));
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

fn check_u64(errs: &mut Vec<String>, wf: &str, metric: &str, actual: u64, limit: u64) {
    if actual > limit {
        errs.push(format!("{wf} {metric} {actual} > budget {limit}"));
    }
}

pub(crate) fn verify_report_sanitized(report_text: &str) -> Result<(), String> {
    for pattern in FORBIDDEN_PATTERNS {
        if report_text.contains(pattern) {
            return Err(format!("report leaked forbidden pattern: {pattern}"));
        }
    }
    Ok(())
}

pub(crate) fn verify_bounded_labels(report: &Value) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    let Some(rows) = report["workflows"].as_array() else {
        return Err(vec!["missing workflows array".into()]);
    };
    for row in rows {
        let id = row["workflow"].as_str().unwrap_or("");
        let cat = row["category"].as_str().unwrap_or("");
        if !ALLOWED_WORKFLOWS.contains(&id) {
            errs.push(format!("unbounded workflow label: {id}"));
        }
        if !ALLOWED_CATEGORIES.contains(&cat) {
            errs.push(format!("unbounded category label: {cat}"));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}
