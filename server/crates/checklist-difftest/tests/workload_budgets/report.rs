//! Structured, sanitized JSON workload budget report builder.

use super::budgets::{evaluate_measurement, find_budget};
use super::memory::MemorySeparation;
use super::overhead::OverheadSummary;
use super::runner::WorkflowMeasurement;
use super::window::{BuildIdentity, ResetBoundaries};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CorpusIdentity {
    pub(crate) name: &'static str,
    pub(crate) projects: u64,
    pub(crate) tickets: u64,
    pub(crate) messages: u64,
    pub(crate) objects: u64,
    pub(crate) storage_jobs: u64,
    pub(crate) worker_jobs: u64,
}

impl CorpusIdentity {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "projects": self.projects,
            "tickets": self.tickets,
            "messages": self.messages,
            "objects": self.objects,
            "storage_jobs": self.storage_jobs,
            "worker_jobs": self.worker_jobs,
        })
    }
}

pub(crate) struct ReportInputs<'a> {
    pub(crate) build: &'a BuildIdentity,
    pub(crate) corpus: &'a CorpusIdentity,
    pub(crate) started_at_utc: &'a str,
    pub(crate) ended_at_utc: &'a str,
    pub(crate) duration_ms: f64,
    pub(crate) resets: &'a ResetBoundaries,
    pub(crate) summary_memory: &'a MemorySeparation,
    pub(crate) measurements: &'a [WorkflowMeasurement],
    pub(crate) overhead: Option<&'a OverheadSummary>,
}

pub(crate) fn build_report(input: &ReportInputs<'_>) -> Value {
    let mut top_unavailable: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    if input.build.transfer_edge_sha256.is_none() {
        top_unavailable.insert("transfer_edge_sha256", "not_bundled_in_dev_build");
    }
    for (metric, reason) in input.summary_memory.unavailable_metrics() {
        top_unavailable.insert(metric, reason);
    }
    let workflows: Vec<Value> = input
        .measurements
        .iter()
        .map(|m| {
            if let Some(reason) = m.pg_stat_statements_unavailable {
                top_unavailable.insert("pg_stat_statements", reason);
            }
            workflow_to_json(m)
        })
        .collect();
    let unavailable_list: Vec<Value> = top_unavailable
        .into_iter()
        .map(|(metric, reason)| json!({"metric": metric, "reason": reason}))
        .collect();
    json!({
        "schema_version": 1,
        "ticket": "CL-717",
        "build_identity": input.build.to_json(),
        "corpus": input.corpus.to_json(),
        "observation_interval": {
            "started_at_utc": input.started_at_utc,
            "ended_at_utc": input.ended_at_utc,
            "duration_ms": round2(input.duration_ms),
        },
        "reset_boundaries": input.resets.to_json(),
        "memory_separation": input.summary_memory.to_json(),
        "workflows": workflows,
        "monitoring_overhead": input.overhead.map(OverheadSummary::to_json),
        "unavailable_metrics": unavailable_list,
    })
}

fn workflow_unavailable(m: &WorkflowMeasurement) -> Vec<Value> {
    let mut unavailable = Vec::new();
    if m.buffer_reads_per_useful_result().is_none() {
        unavailable.push(json!({
            "metric": "buffer_reads_per_useful_result",
            "reason": "zero_useful_results",
        }));
    }
    if let Some(reason) = m.pg_stat_statements_unavailable {
        unavailable.push(json!({"metric": "pg_stat_statements", "reason": reason}));
    }
    for (metric, reason) in m.memory.unavailable_metrics() {
        unavailable.push(json!({"metric": metric, "reason": reason}));
    }
    unavailable
}

fn workflow_to_json(m: &WorkflowMeasurement) -> Value {
    let unavailable = workflow_unavailable(m);
    let violations = find_budget(m.id)
        .map(|b| evaluate_measurement(m, b))
        .unwrap_or_default();
    let db = m.attribution.db_delta.as_ref();
    json!({
        "workflow": m.id,
        "category": m.category,
        "attribution_status": m.attribution.status.label(),
        "observation_interval": {
            "started_at_utc": m.attribution.started_at_utc,
            "ended_at_utc": m.attribution.ended_at_utc,
            "wall_ms": round2(m.wall_ms),
        },
        "reset_boundaries": m.attribution.end_resets.to_json(),
        "queries": {
            "count": m.wire.query_count(),
            "simple": m.wire.simple_queries,
            "extended": m.wire.extended_executes,
            "round_trips": m.wire.round_trips(),
            "data_rows": m.wire.data_rows,
        },
        "result_bytes": {
            "pg_data_row_bytes": m.wire.pg_result_bytes,
            "pg_wire_response_bytes": m.wire.pg_wire_response_bytes,
            "app_payload_bytes": m.outcome.app_result_bytes,
        },
        "temporary_writes": {"temp_files": m.temp_files(), "temp_bytes": m.temp_bytes()},
        "buffers": {
            "blks_hit": db.map_or(0, |d| d.blks_hit),
            "blks_read": db.map_or(0, |d| d.blks_read),
            "total_buffer_reads": m.buffer_reads(),
            "useful_results": m.outcome.useful_results,
            "buffer_reads_per_useful_result": m.buffer_reads_per_useful_result().map(round2),
        },
        "claims": {"empty_claims": m.outcome.empty_claims},
        "transactions": {
            "wire_tx_count": m.wire.tx_count,
            "tx_total_ms": round2(m.wire.tx_total_us as f64 / 1000.0),
            "tx_max_ms": round2(m.wire.tx_max_us as f64 / 1000.0),
            "tx_p95_ms": round2(m.wire.tx_p95_us as f64 / 1000.0),
            "db_xact_commit": db.map_or(0, |d| d.xact_commit),
            "db_xact_rollback": db.map_or(0, |d| d.xact_rollback),
        },
        "lock_waits": {
            "wait_samples": m.lock_waits.wait_samples,
            "wait_episodes": m.lock_waits.wait_episodes,
            "max_wait_ms": m.lock_waits.max_wait_ms,
            "deadlocks": db.map_or(0, |d| d.deadlocks),
            "conflicts": db.map_or(0, |d| d.conflicts),
        },
        "memory": m.memory.to_json(),
        "budget_passed": violations.is_empty(),
        "budget_violations": violations,
        "unavailable_metrics": unavailable,
    })
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}
