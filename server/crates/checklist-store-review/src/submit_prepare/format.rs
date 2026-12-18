//! Response formatting and attachment limit summaries for `work_submit_prepare` (CL-658).
mod summary;
pub(crate) use summary::extract_prior_history;
pub(super) use summary::{CheckpointFacts, extract_checkpoint_facts, record_uncertain_candidates};

use super::assemble::{Assembled, AttemptSnapshot};
use super::db::BlockersData;
use serde_json::{Map, Value, json};

const MANAGED_MAX_BYTES: u64 = 500 * 1024 * 1024;
const REPORT_TEXT_MAX_BYTES: u64 = 65_536;
const EXTERNAL_REF_MAX_URI_BYTES: u64 = 4_000;

pub(super) fn render(
    project: &str, ticket: &Value, attempt: &AttemptSnapshot,
    assembled: &Assembled, blockers: &BlockersData, direction_cursor: String,
) -> Value {
    let (task_id, revision, acceptance_revision) = (
        ticket["id"].as_str().unwrap_or_default(),
        ticket["revision"].as_i64().unwrap_or(1),
        ticket["acceptance_revision"].as_i64().unwrap_or(1),
    );
    let policy_blockers = collect_policy_blockers(&attempt.details);
    let council = attempt.details.get("council");
    let profile = checklist_domain::council::requirement(ticket);
    let ready = council.is_none() && profile.is_none() && is_ready_to_submit(assembled, blockers, &policy_blockers);
    let target = json!({
        "project_id": project, "task_id": task_id, "task_key": ticket["key"].as_str().unwrap_or_default(),
        "attempt_id": attempt.id, "expected_revision": revision,
        "acceptance_revision": acceptance_revision, "direction_cursor": direction_cursor,
    });
    let draft_submission = json!({
        "project_id": project, "attempt_id": attempt.id,
        "expected_revision": revision, "acceptance_revision": acceptance_revision,
        "direction_cursor": direction_cursor,
        "evidence_manifest": build_manifest_draft(assembled),
        "acceptance_evidence": assembled.draft_acceptance_evidence,
    });
    let mut reply = json!({
        "read_only": true, "submission_effect": false, "claim_token_omitted": true,
        "ready_to_submit": ready, "target": target, "draft_submission": draft_submission,
        "acceptance_items": assembled.acceptance_items_summary,
        "available_evidence": format_available_evidence(assembled),
        "evidence_summary": {
            "newly_run_checks": assembled.newly_run_checks, "carried_passes": assembled.carried_passes,
            "limitations": assembled.limitations, "owner_approval_verified": assembled.owner_approval_verified,
        },
        "uncertain_matches": assembled.uncertain_matches, "stale_evidence": assembled.stale_evidence,
        "missing_proof": assembled.missing_proof, "blockers": format_blockers(blockers, policy_blockers),
        "attachment_modes_and_limits": attachment_modes_and_limits(),
    });
    if council.is_some() || profile.is_some() {
        reply["council"] = json!({"round":council, "required_profile":profile,
            "next_step":"Use the pinned round_id or resolve a pending request with work_checkpoint. Add council results and artifact_refs to evidence_manifest."});
    }
    reply
}

fn is_ready_to_submit(assembled: &Assembled, blockers: &BlockersData, policy_blockers: &[Value]) -> bool {
    assembled.manifest_ready && assembled.missing_proof.is_empty()
        && blockers.unresolved_directions.is_empty() && blockers.blocking_requests.is_empty()
        && blockers.writable_descendants.is_empty() && blockers.active_source_executions.is_empty()
        && policy_blockers.is_empty()
}

fn build_manifest_draft(assembled: &Assembled) -> Value {
    let mut manifest = Map::new();
    manifest.insert("kind".into(), json!(assembled.manifest_kind));
    if let Some(capture) = &assembled.selected_capture {
        manifest.insert("source_capture".into(), json!({ "capture_id": capture.id, "sha256": capture.sha256 }));
    }
    manifest.insert("checks".into(), json!([]));
    if assembled.manifest_kind != "decision" {
        let artifact_refs: Vec<Value> = assembled.managed_attachments.iter()
            .map(|a| json!({ "artifact_id": a.id, "sha256": a.sha256 })).collect();
        manifest.insert("artifact_refs".into(), Value::Array(artifact_refs));
    }
    if let Some(build_id) = &assembled.installed_build_id { manifest.insert("installed_build_id".into(), json!(build_id)); }
    Value::Object(manifest)
}

fn format_available_evidence(assembled: &Assembled) -> Value {
    let captures: Vec<Value> = assembled.fresh_captures.iter().map(|c| {
        json!({ "capture_id": c.id, "sha256": c.sha256, "native": c.is_native, "created_at": c.created_at })
    }).collect();
    let managed: Vec<Value> = assembled.managed_attachments.iter().map(|a| {
        json!({ "attachment_id": a.id, "artifact_id": a.id, "name": a.name, "sha256": a.sha256, "size": a.size, "evidence_class": a.evidence_class })
    }).collect();
    let reports: Vec<Value> = assembled.check_runner_reports.iter().map(|r| {
        json!({ "attachment_id": r.id, "name": r.name, "sha256": r.sha256, "build_id": r.build_id, "publisher_session_id": r.session, "publisher_principal": r.principal })
    }).collect();
    json!({
        "source_captures": captures, "managed_attachments": managed,
        "check_runner_reports": reports, "external_references": assembled.external_references,
    })
}

fn format_blockers(blockers: &BlockersData, policy_blockers: Vec<Value>) -> Value {
    let requests: Vec<Value> = blockers.blocking_requests.iter().map(|r| {
        json!({ "request_id": r.id, "state": r.state, "revision": r.revision, "title": r.title, "created_at": r.created_at })
    }).collect();
    let descendants: Vec<Value> = blockers.writable_descendants.iter().map(|d| {
        json!({ "attempt_id": d.id, "session_id": d.session_id, "principal": d.principal, "parent_attempt_id": d.parent_attempt_id })
    }).collect();
    let executions: Vec<Value> = blockers.active_source_executions.iter()
        .map(|e| json!({ "execution_id": e.id, "attempt_id": e.parent_id, "state": e.state })).collect();
    json!({
        "unresolved_directions": blockers.unresolved_directions, "blocking_requests": requests,
        "writable_descendants": descendants, "active_source_executions": executions, "policy_blockers": policy_blockers,
    })
}

fn collect_policy_blockers(attempt_details: &Value) -> Vec<Value> {
    let mut blockers = Vec::new();
    if attempt_details["policy_authority_revoked"] == true {
        blockers.push(json!({
            "code": "POLICY_DENIED", "reason": "policy_authority_revoked",
            "next_step": "Project policy removed this provider's authority on the active claim.",
        }));
    }
    if !attempt_details["pending_policy_revision"].is_null() {
        let next_tool = if attempt_details["last_checkpoint"].is_null()
            || attempt_details["last_checkpoint"] == attempt_details["pending_policy_checkpoint"]
        { "work_checkpoint" } else { "policy_acknowledge" };
        blockers.push(json!({
            "code": "POLICY_ACK_REQUIRED", "policy_revision": attempt_details["pending_policy_revision"],
            "next_tool": next_tool, "acknowledgment_tool": "policy_acknowledge",
        }));
    }
    blockers
}

fn attachment_modes_and_limits() -> Value {
    json!({
        "managed": { "max_bytes": MANAGED_MAX_BYTES, "description": "Managed hashed file copy up to 500 MiB; eligible for evidence_manifest.artifact_refs and acceptance_evidence." },
        "report_text": { "max_bytes": REPORT_TEXT_MAX_BYTES, "description": "Inline text report body limit (65,536 bytes; review_evidence_add and final_report allow up to 64,000 UTF-8 bytes)." },
        "external_reference": { "max_uri_bytes": EXTERNAL_REF_MAX_URI_BYTES, "description": "External reference metadata link (CL-607); not stored as managed bytes and not eligible as a managed artifact_ref." },
    })
}
