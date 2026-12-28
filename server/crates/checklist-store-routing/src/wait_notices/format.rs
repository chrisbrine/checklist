//! Input validation, grouping, and formatting helpers for `wait_notice_prepare` / `wait_notice_send` (CL-652).

use super::db::{DestinationTarget, PlannedDestination, ReadyDestination, SourceMeta};
use crate::routing::ReplyGrant;
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_projects::{
    Fault,
    checkpoint::{invalid, reject_credentials_in_text},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub struct NoticeActor<'a> {
    pub principal: &'a str,
    pub session: Option<&'a str>,
    pub generation: Option<i64>,
    pub grant: Option<ReplyGrant>,
    pub proof: Option<Uuid>,
}

pub(super) struct PrepareInput {
    pub source_kind: &'static str,
    pub source_id: String,
    pub event_kind: &'static str,
    pub event_id: Option<String>,
    pub result_summary: Option<String>,
    pub evidence_refs: Vec<Value>,
    pub wait_ids: Vec<String>,
    pub next_step: Option<String>,
}

pub(super) struct DestinationGroup {
    pub target: DestinationTarget,
    pub reasons: Vec<String>,
}

pub(super) fn parse_prepare_input(args: &Value) -> Result<PrepareInput, Fault> {
    let (source_kind, source_id) = match (opt_id(args, "source_task_id")?, opt_id(args, "source_triage_id")?) {
        (Some(tid), None) => ("ticket", tid.to_owned()),
        (None, Some(tr)) => ("triage", tr.to_owned()),
        _ => return Err(invalid("source_task_id", "exactly one of source_task_id or source_triage_id")),
    };
    let event_kind = parse_event_kind(args.get("event_kind"))?;
    let event_id = opt_clean_text(args.get("event_id"), "event_id", 200, false)?;
    let result_summary = opt_clean_text(args.get("result_summary"), "result_summary", 4000, true)?;
    let next_step = opt_clean_text(args.get("next_step"), "next_step", 1000, true)?;
    let evidence_refs = parse_evidence_refs(args.get("evidence_refs"))?;
    let wait_ids = parse_wait_ids(args.get("wait_ids"))?;
    Ok(PrepareInput {
        source_kind, source_id, event_kind, event_id, result_summary, evidence_refs, wait_ids, next_step,
    })
}

fn parse_event_kind(raw: Option<&Value>) -> Result<&'static str, Fault> {
    match raw.and_then(Value::as_str) {
        Some("blocker_change") => Ok("blocker_change"),
        Some("handoff") => Ok("handoff"),
        Some("decision") => Ok("decision"),
        Some("completion") => Ok("completion"),
        Some("review_verdict") => Ok("review_verdict"),
        _ => Err(invalid("event_kind", "blocker_change, handoff, decision, completion, or review_verdict")),
    }
}

pub(super) fn group_waits_by_destination(waits: &[Value]) -> Vec<DestinationGroup> {
    let mut map: BTreeMap<String, DestinationGroup> = BTreeMap::new();
    for w in waits {
        let Some(wid) = w["id"].as_str() else { continue; };
        let is_exact = w["waiter"]["kind"] == "session";
        let task_id = w["waiter"]["task_id"].as_str().map(str::to_owned);
        let sess_id = w["waiter"]["session_id"].as_str().map(str::to_owned);
        let bound_gen = w["waiter"]["bound_generation"].as_i64();
        let dkey = destination_key(is_exact, task_id.as_deref(), sess_id.as_deref(), bound_gen, wid);
        let entry = map.entry(dkey.clone()).or_insert_with(|| DestinationGroup {
            target: DestinationTarget {
                destination_key: dkey,
                destination_kind: if is_exact { "exact_session".into() } else { "ticket_handler".into() },
                waiting_task_id: task_id,
                waiting_task_key: w["waiter"]["key"].as_str().map(str::to_owned),
                waiting_task_title: w["waiter"]["title"].as_str().map(str::to_owned),
                exact_session_id: if is_exact { sess_id } else { None },
                exact_session_generation: bound_gen,
                wait_ids: Vec::new(),
                wait_state: BTreeMap::new(),
            },
            reasons: Vec::new(),
        });
        entry.target.wait_ids.push(wid.to_owned());
        entry.target.wait_state.insert(wid.to_owned(), wait_state(w));
        if let Some(reason) = w["reason"].as_str() {
            entry.reasons.push(reason.to_owned());
        }
    }
    map.into_values().collect()
}

pub(super) fn wait_state(wait: &Value) -> Value {
    json!({
        "revision":wait["revision"], "release_event":wait["release_event"], "reason":wait["reason"],
        "met":wait["release_condition_met"], "target_status":wait["target"]["status_category"]
    })
}

fn destination_key(is_exact: bool, task: Option<&str>, sess: Option<&str>, bound_gen: Option<i64>, wid: &str) -> String {
    if is_exact {
        return match (sess, bound_gen, task) {
            (Some(s), Some(g), Some(t)) => format!("session:{s}:gen:{g}:task:{t}"),
            (Some(s), Some(g), None) => format!("session:{s}:gen:{g}"),
            (Some(s), None, Some(t)) => format!("session:{s}:task:{t}"),
            (Some(s), None, None) => format!("session:{s}"),
            _ => format!("wait:{wid}"),
        };
    }
    task.map_or_else(|| format!("wait:{wid}"), |t| format!("ticket:{t}"))
}

fn event_purpose(event: &str, waits: &BTreeMap<String, Value>) -> &'static str {
    match event {
        "handoff" => "handoff",
        "decision" | "review_verdict" => "decision",
        "blocker_change" => "blocker",
        "completion" if waits.values().any(|w| w["met"] == true && w["target_status"] == "done") => "dependency_ready",
        _ => "status_update",
    }
}

pub(super) fn build_planned_destination(
    (source, input, summary): (&SourceMeta, &PrepareInput, &str),
    (group, ready, dedup_key): (&DestinationGroup, ReadyDestination, String),
) -> PlannedDestination {
    let purpose = event_purpose(input.event_kind, &group.target.wait_state);
    let next_text = input
        .next_step
        .clone()
        .or_else(|| ready.next_allowed_step["summary"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "Inspect updated context and continue authorized work.".to_owned());
    let target_label = ready
        .waiting_task_key
        .as_deref()
        .map_or("waiting session", |k| k);
    let body = format!(
        "Coordination notice ({}) for {}: {} \"{}\" — {}. Next allowed step: {}",
        input.event_kind, target_label, source.key, source.title, summary, next_text
    );
    let related_task_ids = if source.kind == "ticket" && group.target.waiting_task_id.as_deref() != Some(source.id.as_str()) {
        vec![source.id.clone()]
    } else {
        Vec::new()
    };
    let mut target = group.target.clone();
    target.waiting_task_key = ready.waiting_task_key;
    target.waiting_task_title = ready.waiting_task_title;
    PlannedDestination {
        target,
        current_recipients: ready.recipients,
        recipient_snapshot_digest: ready.snapshot_digest,
        no_current_handler: ready.no_current_handler,
        expected_delivery_status: ready.expected_delivery_status.to_owned(),
        next_allowed_step: ready.next_allowed_step,
        purpose: purpose.to_owned(),
        action_requested: next_text,
        related_task_ids,
        body,
        dedup_key,
    }
}

pub(super) fn planned_to_preview_json(p: &PlannedDestination, existing: Option<&Value>) -> Value {
    json!({
        "destination_key": p.target.destination_key,
        "destination_kind": p.target.destination_kind,
        "waiting_task_id": p.target.waiting_task_id,
        "waiting_task_key": p.target.waiting_task_key,
        "waiting_task_title": p.target.waiting_task_title,
        "exact_session_id": p.target.exact_session_id,
        "wait_ids": p.target.wait_ids,
        "wait_conditions": p.target.wait_state,
        "current_recipients": p.current_recipients,
        "no_current_handler": p.no_current_handler,
        "expected_delivery_status": p.expected_delivery_status,
        "next_allowed_step": p.next_allowed_step,
        "purpose": p.purpose,
        "body_preview": p.body,
        "dedup_key": p.dedup_key,
        "already_sent": existing.is_some(),
        "existing_message_id": existing.and_then(|e| e["message_id"].as_str())
    })
}

pub(super) fn snapshot_digest(destination_key: &str, recipients: &[Value], no_handler: bool) -> Result<String, Fault> {
    let mut keys: Vec<Value> = recipients
        .iter()
        .map(|r| json!([r["session_id"], r["authorization_generation"], r["attempt_id"], r["role"]]))
        .collect();
    keys.sort_by_key(Value::to_string);
    let payload = json!(["wait_notice_recipients:v1", destination_key, no_handler, keys]);
    Ok(Digest::canonical(&payload)?.to_string())
}

pub(super) fn synthesis_summary(source: &SourceMeta, event_kind: &str) -> String {
    format!("{} \"{}\" reported {} (status: {}).", source.key, source.title, event_kind, source.status_name)
}

pub fn parse_destination_filter(args: &Value) -> Result<Option<BTreeSet<String>>, Fault> {
    let Some(val) = args.get("destination_keys").filter(|v| !v.is_null()) else { return Ok(None); };
    let arr = val.as_array().filter(|a| !a.is_empty() && a.len() <= 50)
        .ok_or_else(|| invalid("destination_keys", "1 to 50 destination keys"))?;
    let mut set = BTreeSet::new();
    for item in arr {
        let s = item.as_str().filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or_else(|| invalid("destination_keys", "non-empty destination key strings"))?;
        set.insert(s.to_owned());
    }
    Ok(Some(set))
}

pub fn parse_body_overrides(args: &Value) -> Result<BTreeMap<String, String>, Fault> {
    let Some(val) = args.get("body_overrides").filter(|v| !v.is_null()) else { return Ok(BTreeMap::new()); };
    let obj = val.as_object().ok_or_else(|| invalid("body_overrides", "JSON object"))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let s = v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 16_000 && !s.contains('\0'))
            .ok_or_else(|| invalid("body_overrides", "non-empty text up to 16000 bytes"))?;
        reject_credentials_in_text(s, "body_overrides")?;
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn parse_evidence_refs(raw: Option<&Value>) -> Result<Vec<Value>, Fault> {
    let Some(val) = raw.filter(|v| !v.is_null()) else { return Ok(Vec::new()); };
    let arr = val.as_array().filter(|a| a.len() <= 20)
        .ok_or_else(|| invalid("evidence_refs", "array of at most 20 evidence refs"))?;
    arr.iter().map(validate_evidence_ref).collect()
}

fn validate_evidence_ref(v: &Value) -> Result<Value, Fault> {
    let obj = v.as_object().ok_or_else(|| invalid("evidence_refs", "evidence ref object"))?;
    let kind = clean_non_empty(obj.get("kind"), 64, "evidence_refs.kind")?;
    let mut out = json!({"kind": kind});
    for (f, max) in [("id", 512usize), ("name", 256)] {
        if let Some(val) = obj.get(f).filter(|x| !x.is_null()) {
            out[f] = json!(clean_non_empty(Some(val), max, "evidence_refs")?);
        }
    }
    if let Some(sha) = obj.get("sha256").filter(|x| !x.is_null()) {
        out["sha256"] = json!(validate_sha256(sha)?);
    }
    Ok(out)
}

fn clean_non_empty<'a>(raw: Option<&'a Value>, max: usize, field: &str) -> Result<&'a str, Fault> {
    raw.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= max && !s.contains('\0'))
        .ok_or_else(|| invalid(field, "valid non-empty string"))
}

fn validate_sha256(sha: &Value) -> Result<String, Fault> {
    let s = sha
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("evidence_refs.sha256", "64-hex SHA-256"))?;
    Ok(s.to_ascii_lowercase())
}

fn parse_wait_ids(raw: Option<&Value>) -> Result<Vec<String>, Fault> {
    let Some(val) = raw.filter(|v| !v.is_null()) else { return Ok(Vec::new()); };
    let arr = val.as_array().filter(|a| a.len() <= 50)
        .ok_or_else(|| invalid("wait_ids", "array of at most 50 wait IDs"))?;
    arr.iter().map(|v| {
        v.as_str().filter(|s| identifier_valid(s)).map(str::to_owned)
            .ok_or_else(|| invalid("wait_ids", "valid wait IDs"))
    }).collect()
}

fn opt_id<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, Fault> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().filter(|s| identifier_valid(s)).map(Some).ok_or_else(|| invalid(field, "valid identifier")),
    }
}

fn opt_clean_text(raw: Option<&Value>, field: &str, max: usize, scan_creds: bool) -> Result<Option<String>, Fault> {
    let Some(v) = raw.filter(|x| !x.is_null()) else { return Ok(None); };
    let s = v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= max && !s.contains('\0'))
        .ok_or_else(|| invalid(field, &format!("non-empty text up to {max} bytes")))?;
    if scan_creds { reject_credentials_in_text(s, field)?; }
    Ok(Some(s.to_owned()))
}

#[cfg(test)]
mod purpose_tests {
    use super::*;

    #[test]
    fn only_verified_completion_reports_dependency_ready() {
        let mut waits = BTreeMap::new();
        assert_eq!(event_purpose("completion", &waits), "status_update");
        waits.insert("one".into(), json!({"met":true,"target_status":"done"}));
        assert_eq!(event_purpose("completion", &waits), "dependency_ready");
        assert_eq!(event_purpose("review_verdict", &waits), "decision");
        assert_eq!(event_purpose("blocker_change", &waits), "blocker");
    }
}
