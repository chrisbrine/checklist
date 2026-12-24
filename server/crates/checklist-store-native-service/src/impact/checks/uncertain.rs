//! Uncertain-coverage explanations for `work_impact_preview` (CL-726).

use crate::impact::model::MISSING_OR_STALE;
use crate::impact::paths::ProposedPath;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn build_uncertain_coverage(
    paths: &[ProposedPath],
    (mapped_paths, has_recorded): (&BTreeSet<String>, bool),
    gaps: (&[Value], &[Value], &[Value]),
    truncated: (bool, bool),
    src: &Value,
) -> Vec<Value> {
    let mut out = Vec::new();
    for p in paths {
        if mapped_paths.contains(&p.relative) {
            continue;
        }
        let why = if has_recorded {
            format!(
                "No static modular check target maps to '{}'; only inferred recorded checks were found.",
                p.relative
            )
        } else {
            format!(
                "No modular build or test target maps to '{}' and no overlapping manifest records a covering check.",
                p.relative
            )
        };
        let b = json!({"kind": "unmapped_path", "path": p.relative});
        out.push(row(
            "unmapped_path_no_check_target",
            &why,
            b,
            src,
            Some(&p.relative),
        ));
    }
    push_gaps(gaps, truncated, src, &mut out);
    out
}

fn push_gaps(
    (missing, stale, no_paths): (&[Value], &[Value], &[Value]),
    (pool_trunc, scope_trunc): (bool, bool),
    src: &Value,
    out: &mut Vec<Value>,
) {
    let mut push = |k, why: &str, b| out.push(row(k, why, b, src, None));
    if !missing.is_empty() {
        let w = format!(
            "{} active attempt(s) or batch member(s) lack declared file_scopes; conflict coverage is incomplete.",
            missing.len()
        );
        push(
            "active_work_missing_file_scopes",
            &w,
            json!({"kind": "missing_scope_data", "count": missing.len()}),
        );
    }
    if !stale.is_empty() {
        let w = "Caller-supplied expected_task_revisions drifted from live revisions; refresh task_context before acting.";
        push(
            "stale_caller_revisions",
            w,
            json!({"kind": "stale_inputs", "count": stale.len()}),
        );
    }
    if !no_paths.is_empty() {
        let w = format!(
            "{} impacted manifest(s) lack captured file-path metadata; evidence staleness is inferred.",
            no_paths.len()
        );
        push(
            "manifest_missing_path_metadata",
            &w,
            json!({"kind": "manifest_without_paths", "manifests": no_paths}),
        );
    }
    if pool_trunc {
        let w = "Candidate discovery reached its 200-ticket cap; narrow paths or add triage_id/keywords.";
        let b = json!({"kind": "bounded_scan", "cap": 200});
        push("candidate_pool_truncated", w, b);
    }
    if scope_trunc {
        let w = "Scope/workflow discovery hit its scan cap; older scopes, checkpoints, or captures may be omitted.";
        let b = json!({"kind": "bounded_scope_scan"});
        push("scope_discovery_truncated", w, b);
    }
}

fn row(kind: &str, reason: &str, basis: Value, src: &Value, path: Option<&str>) -> Value {
    let mut item = json!({
        "kind": kind, "confidence": MISSING_OR_STALE,
        "reason": reason, "basis": basis, "source_ref": src
    });
    if let Some(p) = path {
        item["path"] = json!(p);
    }
    item
}
