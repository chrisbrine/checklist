//! Shared structured checkpoint parsing, credential redaction, open-direction lookup,
//! and required dependency reads used by `work_checkpoint` (CL-644) and `work_resume` (CL-645).

mod messages;
mod parse;
mod queries;
pub use messages::hydrate_recent_messages;
pub use queries::{
    attach_checkpoint_summary, load_latest_checkpoint_record, load_open_directions,
    load_required_dependencies,
};

use crate::Fault;
use parse::{
    parse_evidence_refs, parse_handoff, parse_issues, parse_role, parse_steps, parse_waits,
};
use serde_json::{Map, Value, json};

const MAX_PROGRESS: usize = 32_000;
const MAX_NEXT_STEP: usize = 4_000;
const MAX_STEP_LEN: usize = 1_000;
const MAX_STEPS: usize = 50;
const MAX_ISSUES: usize = 50;
const MAX_WAITS: usize = 20;
const MAX_REFS: usize = 50;
const MAX_PATHS: usize = 100;
const ROLES: [&str; 4] = ["implementer", "reviewer", "coordinator", "owner"];
const WAIT_KINDS: [&str; 4] = ["resource", "human_request", "review", "external"];
const ISSUE_SEVERITIES: [&str; 2] = ["blocking", "non_blocking"];
const CREDENTIAL_KEYS: [&str; 10] = [
    "claim_token",
    "access_token",
    "refresh_token",
    "authorization",
    "bearer",
    "password",
    "secret",
    "api_key",
    "private_key",
    "token_verifier",
];

pub struct AttemptMeta<'a> {
    pub id: &'a str,
    pub session: Option<&'a str>,
    pub phase: &'a str,
    pub policy_revision: Option<i64>,
}

pub struct StructuredCheckpoint {
    pub report: Value,
    pub record: Value,
    pub waiting_for_resource: Option<String>,
    pub waits: Value,
    pub open_issues: Value,
    pub remaining_steps: Value,
    pub evidence_refs: Value,
    pub handoff: Value,
    pub next_step: Value,
    pub next_responsible_role: String,
}

pub fn parse_checkpoint(
    args: &Value,
    meta: AttemptMeta<'_>,
) -> Result<StructuredCheckpoint, Fault> {
    let token = args["claim_token"].as_str();
    let progress = clean_text(args.get("progress"), "progress", MAX_PROGRESS, token)?;
    let explicit_wait = parse_optional_text(
        args.get("waiting_for_resource"),
        "waiting_for_resource",
        200,
        token,
    )?;
    let next_step = parse_optional_text(args.get("next_step"), "next_step", MAX_NEXT_STEP, token)?;
    let next_responsible_role = parse_role(args.get("next_responsible_role"), meta.phase)?;
    let remaining_steps = parse_steps(args.get("remaining_steps"), token)?;
    let open_issues = parse_issues(args.get("open_issues"), token)?;
    let (waiting_for_resource, waits) = parse_waits(args.get("waits"), explicit_wait, token)?;
    let evidence_refs = parse_evidence_refs(args.get("evidence_refs"), token)?;
    let handoff = parse_handoff(args.get("handoff"), token)?;
    let next_step_val = next_step.map(Value::String).unwrap_or(Value::Null);
    let report = json!({
        "progress": progress,
        "waiting_for_resource": waiting_for_resource,
        "next_step": next_step_val,
        "next_responsible_role": next_responsible_role,
        "remaining_steps": remaining_steps,
        "open_issues": open_issues,
        "waits": waits,
        "evidence_refs": evidence_refs,
        "handoff": handoff
    });
    let record = json!({
        "attempt_id": meta.id,
        "session_id": meta.session,
        "phase": meta.phase,
        "policy_revision": meta.policy_revision,
        "progress": report["progress"],
        "waiting_for_resource": waiting_for_resource,
        "next_step": next_step_val,
        "next_responsible_role": next_responsible_role,
        "remaining_steps": remaining_steps,
        "open_issues": open_issues,
        "waits": waits,
        "evidence_refs": evidence_refs,
        "handoff": handoff,
        "direction_ids": args["direction_ids"]
    });
    Ok(StructuredCheckpoint {
        report,
        record,
        waiting_for_resource,
        waits,
        open_issues,
        remaining_steps,
        evidence_refs,
        handoff,
        next_step: next_step_val,
        next_responsible_role,
    })
}

/// Strip unchanged rules, historical reports, and credentials from ordinary checkpoint replies.
pub fn sanitize_ordinary_reply(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    for key in [
        "policy_snapshot",
        "pending_policy_snapshot",
        "final_report",
        "final_report_author",
        "final_report_origin",
        "final_report_sha256",
        "claim_token",
    ] {
        map.remove(key);
    }
}

/// Defensively strip credential-like keys from durable checkpoint or handoff JSON.
pub fn strip_credentials(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|k, _| {
                let lower = k.to_ascii_lowercase();
                !CREDENTIAL_KEYS.iter().any(|s| lower.contains(s))
            });
            for v in map.values_mut() {
                strip_credentials(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_credentials(item);
            }
        }
        _ => {}
    }
}

fn check_object<'a>(
    value: &'a Value,
    field: &str,
    allowed: &[&str],
) -> Result<&'a Map<String, Value>, Fault> {
    let obj = value
        .as_object()
        .ok_or_else(|| invalid(field, "expected JSON object"))?;
    for key in obj.keys() {
        let lower = key.to_ascii_lowercase();
        if CREDENTIAL_KEYS.iter().any(|k| lower.contains(k)) {
            return Err(credential_fault(field));
        }
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(field, &format!("unexpected property {key}")));
        }
    }
    Ok(obj)
}

fn parse_optional_text(
    value: Option<&Value>,
    field: &str,
    max: usize,
    token: Option<&str>,
) -> Result<Option<String>, Fault> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(clean_text(Some(v), field, max, token)?)),
    }
}

fn clean_text(
    value: Option<&Value>,
    field: &str,
    max: usize,
    token: Option<&str>,
) -> Result<String, Fault> {
    let raw = value
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(field, "non-empty string"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max || trimmed.contains('\0') {
        return Err(invalid(field, &format!("non-empty text up to {max} bytes")));
    }
    reject_credentials(trimmed, field, token)?;
    Ok(trimmed.to_owned())
}

fn reject_credentials(text: &str, field: &str, live_token: Option<&str>) -> Result<(), Fault> {
    if let Some(tok) = live_token.filter(|t| t.len() >= 16)
        && text.contains(tok)
    {
        return Err(credential_fault(field));
    }
    let lower = text.to_ascii_lowercase();
    for needle in [
        "agent.access.",
        "owner.access.",
        "bearer ",
        "-----begin ",
        "authorization:",
        "claim_token:",
        "claim_token=",
        "access_token:",
        "access_token=",
        "api_key:",
        "api_key=",
        "private_key:",
    ] {
        if lower.contains(needle) {
            return Err(credential_fault(field));
        }
    }
    Ok(())
}

fn credential_fault(field: &str) -> Fault {
    Fault::Rule(
        "INVALID_INPUT",
        json!({"field": field, "reason": "credentials_not_allowed_in_handoff"}),
    )
}

fn invalid(field: &str, expected: &str) -> Fault {
    Fault::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_live_claim_token_and_bearer_secrets_in_handoff() {
        let token = "a".repeat(64);
        assert!(reject_credentials("Normal handoff notes", "handoff", Some(&token)).is_ok());
        assert!(reject_credentials(&format!("token {token}"), "handoff", Some(&token)).is_err());
        assert!(reject_credentials("Authorization: Bearer xyz", "handoff", None).is_err());
        assert!(reject_credentials("agent.access.12345", "progress", None).is_err());
        let obj = json!({"summary": "ok", "claim_token": "secret"});
        assert!(parse_handoff(Some(&obj), None).is_err());
    }

    #[test]
    fn reconciles_resource_wait_and_clears_when_empty() {
        let (w, arr) = parse_waits(None, Some("gpu-slot".into()), None).unwrap();
        assert_eq!(w.as_deref(), Some("gpu-slot"));
        assert_eq!(arr, json!([{"kind": "resource", "label": "gpu-slot"}]));
        let (w2, arr2) = parse_waits(Some(&json!([])), None, None).unwrap();
        assert!(w2.is_none());
        assert_eq!(arr2, json!([]));
    }

    #[test]
    fn sanitize_ordinary_reply_removes_unchanged_rules_and_reports() {
        let mut reply = json!({
            "id": "att-1",
            "policy_revision": 3,
            "policy_snapshot": {"required_gates": ["review"]},
            "final_report": "old report",
            "progress": "ok"
        });
        sanitize_ordinary_reply(&mut reply);
        assert!(reply.get("policy_snapshot").is_none());
        assert!(reply.get("final_report").is_none());
        assert_eq!(reply["policy_revision"], 3);
        assert_eq!(reply["progress"], "ok");
    }
}
