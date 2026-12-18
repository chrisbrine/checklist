use super::{
    budgets::{WORKFLOW_BUDGETS, base_id, budgets_json},
    v2_runner::CorrectnessSummary,
};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug)]
pub(super) struct PairDelta {
    pub(super) baseline_id: String,
    pub(super) current_id: String,
    pub(super) role: String,
    pub(super) before: Value,
    pub(super) after: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RegressionFinding {
    pub(super) scope: String,
    pub(super) subject: String,
    pub(super) metric: String,
    pub(super) before: f64,
    pub(super) after: f64,
    pub(super) delta_pct: f64,
    pub(super) explanation: String,
}

pub(super) struct ComparisonReport {
    pub(super) baseline_meta: Value,
    pub(super) post_meta: Value,
    pub(super) scenario_inputs: Value,
    pub(super) discovery: Vec<PairDelta>,
    pub(super) legacy_compatible: Vec<PairDelta>,
    pub(super) post_overhaul: Vec<PairDelta>,
    pub(super) correctness: CorrectnessSummary,
    pub(super) regressions: Vec<RegressionFinding>,
    pub(super) budgets: Value,
    pub(super) raw_v2_json: Value,
}

pub(super) fn pct_delta(before: f64, after: f64) -> f64 {
    if before == 0.0 {
        return if after == 0.0 { 0.0 } else { 100.0 };
    }
    (((after - before) / before) * 1000.0).round() / 10.0
}

pub(super) fn num(v: &Value, key: &str) -> u64 {
    v[key].as_u64().unwrap_or(0)
}

pub(super) fn ms(v: &Value, key: &str) -> f64 {
    v["timing"][key].as_f64().unwrap_or(0.0)
}

pub(super) fn build_comparison(
    baseline: &Value,
    legacy_after: &Value,
    v2_json: Value,
    correctness: CorrectnessSummary,
) -> ComparisonReport {
    let b_disc = baseline["discovery"].as_array().expect("base disc");
    let b_wfs = baseline["workflows"].as_array().expect("base wfs");
    let l_wfs = legacy_after["workflows"].as_array().expect("legacy wfs");
    let v_disc = v2_json["discovery"].as_array().expect("v2 disc");
    let v_wfs = v2_json["workflows"].as_array().expect("v2 wfs");
    let discovery = pair_by_key(b_disc, v_disc, "role");
    let legacy_compatible = pair_by_key(b_wfs, l_wfs, "id");
    let post_overhaul = pair_v2(b_wfs, v_wfs);
    let regressions = detect_regressions(&discovery, &legacy_compatible, &post_overhaul);
    let budgets = budgets_json(&v2_json);
    ComparisonReport {
        baseline_meta: baseline["metadata"].clone(),
        post_meta: v2_json["metadata"].clone(),
        scenario_inputs: v2_json["scenario_inputs"].clone(),
        discovery,
        legacy_compatible,
        post_overhaul,
        correctness,
        regressions,
        budgets,
        raw_v2_json: v2_json,
    }
}

pub(super) fn detect_regressions(
    disc: &[PairDelta],
    legacy: &[PairDelta],
    v2: &[PairDelta],
) -> Vec<RegressionFinding> {
    let mut out = Vec::new();
    let wf_keys = ["mcp_calls", "retries", "response_wire_bytes"];
    scan(
        &mut out,
        "discovery",
        disc,
        &["tool_count", "response_wire_bytes"],
    );
    scan(&mut out, "legacy_compatible", legacy, &wf_keys);
    scan(&mut out, "post_overhaul", v2, &wf_keys);
    out
}

fn scan(out: &mut Vec<RegressionFinding>, scope: &str, rows: &[PairDelta], keys: &[&str]) {
    for r in rows {
        for &k in keys {
            let (b, a) = (num(&r.before, k) as f64, num(&r.after, k) as f64);
            push_reg(out, (scope, &r.current_id, k), (b, a));
        }
        let (b, a) = (
            ms(&r.before, "service_p50_ms"),
            ms(&r.after, "service_p50_ms"),
        );
        push_reg(out, (scope, &r.current_id, "service_p50_ms"), (b, a));
    }
}

fn push_reg(
    out: &mut Vec<RegressionFinding>,
    (sc, subj, m): (&str, &str, &str),
    (b, a): (f64, f64),
) {
    let limit = if m == "service_p50_ms" { 10.0 } else { 0.0 };
    let delta_pct = pct_delta(b, a);
    if a > b && delta_pct > limit {
        out.push(RegressionFinding {
            scope: sc.into(),
            subject: subj.into(),
            metric: m.into(),
            before: b,
            after: a,
            delta_pct,
            explanation: explain(sc, subj, m),
        });
    }
}

fn explain(scope: &str, subject: &str, metric: &str) -> String {
    match (scope, subject, metric) {
        ("discovery", _, "tool_count") => "Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer).",
        ("discovery", "reviewer", "response_wire_bytes") => "Adding 14 new tools (+25.5%) onto reviewer's smaller 55-tool catalog exceeded CL-638's 47-field cleanup; reviewer discovery service p50 still dropped.",
        ("post_overhaul", "submission_v2", "mcp_calls") => "Intentionally adds read-only work_validate preflight before work_submit (+1 call) to catch missing proof or blockers before mutating state.",
        ("post_overhaul", "triage_planning_v2", "response_wire_bytes") => "Atomic task_bulk_edit audit rows + triage_overview + Pass 35 reconciliation blocks (+1.5 KB/write) add ~17 KB while cutting calls (-10.0%) and lowering service p50.",
        (_, "pickup_conflict_retry" | "pickup_conflict_retry_v2" | "resume_worker" | "message_and_reply" | "submission" | "submission_v2", "response_wire_bytes") => "CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (one ~212 B AEAD notification_ref each since CL-735, in text+structuredContent) plus Pass 35 reconciliation/recovery blocks.",
        (_, _, "response_wire_bytes") => "Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata.",
        (_, "submission" | "submission_v2", "service_p50_ms") => "attachment_add stalled-PUT verification/recovery checks (CL-571/CL-573) plus work_submit_prepare and work_validate preflight in submission_v2 (debug build).",
        (_, "resume_worker" | "resume_worker_v2", "service_p50_ms") => "Per-reply AEAD sealing for 8 _checklist.pending_notes pointers (CL-650), changes_since_prior scanning (CL-644), and addressed-direction evidence checks in debug build.",
        (_, "review" | "review_v2", "service_p50_ms") => "Pass 34-35 review contract/evidence checks and closeout/reconciliation assembly (plus read-only work_validate preflight in review_v2) in debug build.",
        (_, "resume_coordinator", "service_p50_ms") => "Pass 34-35 service_info skill/contract metadata, triage_orchestrate checkpoint reconciliation/recovery assembly, and session_inbox delivery checks on the legacy 4-call sequence in debug build.",
        (_, "ticket_creation", "service_p50_ms") => "Pass 34-35 atomic task_create validation/reconciliation and permission checks on the legacy 4-call sequence in debug build.",
        _ => "Unclassified regression: inspect per-step timings and payloads before accepting.",
    }
    .into()
}

fn find_row<'a>(rows: &'a [Value], key: &str, val: &str) -> &'a Value {
    rows.iter()
        .find(|r| r[key] == val)
        .unwrap_or_else(|| panic!("missing {key}={val}"))
}

fn pair_by_key(before: &[Value], after: &[Value], key: &str) -> Vec<PairDelta> {
    before
        .iter()
        .map(|b| {
            let id = b[key].as_str().unwrap_or_default();
            let a = find_row(after, key, id);
            let role = a["primary_role"].as_str().unwrap_or(id).into();
            PairDelta {
                baseline_id: id.into(),
                current_id: id.into(),
                role,
                before: b.clone(),
                after: a.clone(),
            }
        })
        .collect()
}

fn pair_v2(before: &[Value], after: &[Value]) -> Vec<PairDelta> {
    WORKFLOW_BUDGETS
        .iter()
        .map(|&(v2_id, ..)| {
            let b_id = base_id(v2_id);
            let (b, a) = (find_row(before, "id", b_id), find_row(after, "id", v2_id));
            let role = a["primary_role"].as_str().unwrap_or_default().into();
            PairDelta {
                baseline_id: b_id.into(),
                current_id: v2_id.into(),
                role,
                before: b.clone(),
                after: a.clone(),
            }
        })
        .collect()
}

pub(super) fn pair_delta_json(d: &PairDelta, int_keys: &[&str]) -> Value {
    let mut deltas = Map::new();
    for &k in int_keys {
        let pct = pct_delta(num(&d.before, k) as f64, num(&d.after, k) as f64);
        deltas.insert(k.into(), json!(pct));
    }
    for k in ["service_p50_ms", "client_p50_ms"] {
        deltas.insert(
            k.into(),
            json!(pct_delta(ms(&d.before, k), ms(&d.after, k))),
        );
    }
    json!({
        "baseline_id": d.baseline_id, "current_id": d.current_id, "role": d.role,
        "baseline": d.before, "post_overhaul": d.after, "delta_pct": Value::Object(deltas),
    })
}
