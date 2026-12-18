use super::{
    compare_model::{ms, num},
    v2_runner::CorrectnessSummary,
};
use serde_json::{Value, json};

pub(super) type DiscBudget = (&'static str, u64, u64, u64);
/// `(v2_id, max_mcp_calls, max_retries, max_wire_bytes, max_service_p50_ms)`.
pub(super) type WfBudget = (&'static str, u64, u64, u64, f64);

pub(super) const DISCOVERY_BUDGETS: &[DiscBudget] = &[
    ("worker", 175, 195_000, 205_000),
    ("coordinator", 176, 197_000, 207_000),
    ("reviewer", 75, 112_000, 115_000),
];

/// CL-735 lowered the five pending-note workflows by their measured savings.
pub(super) const WORKFLOW_BUDGETS: &[WfBudget] = &[
    ("pickup_clean_v2", 2, 0, 112_000, 450.0),
    ("pickup_conflict_retry_v2", 3, 1, 70_000, 400.0),
    ("resume_worker_v2", 4, 0, 149_000, 1_100.0),
    ("resume_coordinator_v2", 2, 0, 28_000, 350.0),
    ("ticket_creation_v2", 1, 0, 10_000, 250.0),
    ("message_and_reply_v2", 7, 0, 112_000, 700.0),
    ("triage_planning_v2", 9, 0, 130_000, 950.0),
    ("submission_v2", 5, 0, 135_000, 1_800.0),
    ("review_v2", 6, 0, 95_000, 1_600.0),
];

pub(super) fn base_id(v2_id: &str) -> &str {
    v2_id.strip_suffix("_v2").unwrap_or(v2_id)
}

pub(super) fn check_all_budgets(report: &Value, c: &CorrectnessSummary) -> Result<(), Vec<String>> {
    let mut out = Vec::new();
    let disc = slice(&report["discovery"]);
    let wfs = slice(&report["workflows"]);
    for &(role, mt, mw, mc) in DISCOVERY_BUDGETS {
        let Some(r) = disc.iter().find(|d| d["role"] == role) else {
            out.push(format!("missing discovery row for {role}"));
            continue;
        };
        cap(&mut out, role, "tools", num(r, "tool_count"), mt);
        cap(&mut out, role, "deprecated", num(r, "deprecated_fields"), 0);
        cap(
            &mut out,
            role,
            "wire_bytes",
            num(r, "response_wire_bytes"),
            mw,
        );
        cap(
            &mut out,
            role,
            "client_bytes",
            num(r, "tools_array_bytes"),
            mc,
        );
    }
    for &(id, mc, mr, mw, mp) in WORKFLOW_BUDGETS {
        let Some(w) = wfs.iter().find(|w| w["id"] == id) else {
            out.push(format!("missing workflow {id}"));
            continue;
        };
        cap(&mut out, id, "mcp_calls", num(w, "mcp_calls"), mc);
        cap(&mut out, id, "retries", num(w, "retries"), mr);
        cap(
            &mut out,
            id,
            "wire_bytes",
            num(w, "response_wire_bytes"),
            mw,
        );
        let p50 = ms(w, "service_p50_ms");
        if p50 > mp {
            out.push(format!("{id} service_p50_ms {p50:.2} > budget {mp:.2}"));
        }
    }
    check_correctness(c, &mut out);
    if out.is_empty() { Ok(()) } else { Err(out) }
}

fn check_correctness(c: &CorrectnessSummary, out: &mut Vec<String>) {
    let f = |out: &mut Vec<String>, ok: bool, msg: &str| {
        if !ok {
            out.push(msg.into());
        }
    };
    f(
        out,
        c.lost_directions == 0,
        &format!("lost_directions={}", c.lost_directions),
    );
    f(
        out,
        c.duplicate_effects == 0,
        &format!("duplicate_effects={}", c.duplicate_effects),
    );
    f(
        out,
        c.stale_conflict_prevented,
        "stale_conflict_prevented=false",
    );
    f(
        out,
        !c.preflight_mutated_state,
        "preflight_mutated_state=true",
    );
    f(
        out,
        c.review_completed_to_done,
        "review_completed_to_done=false",
    );
    f(out, c.all_steps_succeeded, "all_steps_succeeded=false");
}

fn slice(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn cap(out: &mut Vec<String>, target: &str, metric: &str, actual: u64, limit: u64) {
    if actual > limit {
        out.push(format!("{target} {metric} {actual} > budget {limit}"));
    }
}

pub(super) fn budgets_json(report: &Value) -> Value {
    let (disc_rows, wf_rows) = (slice(&report["discovery"]), slice(&report["workflows"]));
    let disc: Vec<Value> = DISCOVERY_BUDGETS
        .iter()
        .map(|&(role, mt, mw, mc)| {
            let a = disc_rows.iter().find(|d| d["role"] == role);
            json!({
                "role": role, "max_tools": mt, "max_deprecated_fields": 0, "max_wire_bytes": mw,
                "max_client_tools_bytes": mc, "measured_tools": a.map(|d| num(d, "tool_count")),
                "measured_deprecated_fields": a.map(|d| num(d, "deprecated_fields")),
                "measured_wire_bytes": a.map(|d| num(d, "response_wire_bytes")),
                "measured_client_tools_bytes": a.map(|d| num(d, "tools_array_bytes")),
            })
        })
        .collect();
    let wfs: Vec<Value> = WORKFLOW_BUDGETS
        .iter()
        .map(|&(id, mc, mr, mw, mp)| {
            let a = wf_rows.iter().find(|w| w["id"] == id);
            json!({
                "workflow": id, "baseline_equivalent": base_id(id), "max_mcp_calls": mc,
                "max_retries": mr, "max_wire_bytes": mw, "max_service_p50_ms": mp,
                "measured_mcp_calls": a.map(|w| num(w, "mcp_calls")),
                "measured_retries": a.map(|w| num(w, "retries")),
                "measured_wire_bytes": a.map(|w| num(w, "response_wire_bytes")),
                "measured_service_p50_ms": a.map(|w| ms(w, "service_p50_ms")),
            })
        })
        .collect();
    json!({"discovery": disc, "workflows": wfs})
}
