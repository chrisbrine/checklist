//! Editable handoff preparation from authoritative ticket or Triage facts (`work_handoff_prepare`, CL-656).

mod db;
mod db_triage;
mod format;

use checklist_domain::identity::identifier_valid;
use checklist_store_projects::{
    ReadError,
    checkpoint::reject_credentials_in_text,
    waits::load_task_waits,
};
use db::{load_target_session, load_ticket_facts};
use db_triage::load_triage_facts;
use format::{SummaryOverrides, assemble_ticket_handoff, assemble_triage_handoff};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Prepare an editable, credential-free handoff preview for one ticket OR one Triage.
/// Transfers ticket authority and Triage orchestration separately and mutates nothing.
pub async fn read_handoff_prepare(
    db: &mut PgConnection,
    caller: (bool, &str),
    project: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let (scope, target_id, overrides) = parse_handoff_inputs(args)?;
    let settings = checklist_store_projects::project(db, project).await?;
    let target = match target_id {
        Some(sid) => Some(load_target_session(db, project, sid).await?),
        None => None,
    };
    match scope {
        HandoffScope::Ticket(tid) => {
            let facts = load_ticket_facts(db, project, tid, &settings, caller).await?;
            let waits = load_task_waits(db, project, tid).await?;
            assemble_ticket_handoff(caller.1, project, &facts, &waits, target.as_ref(), &overrides)
        }
        HandoffScope::Triage(tr) => {
            let facts = load_triage_facts(db, project, tr, &settings, caller).await?;
            assemble_triage_handoff(caller.1, project, &facts, target.as_ref(), &overrides)
        }
    }
}

enum HandoffScope<'a> {
    Ticket(&'a str),
    Triage(&'a str),
}

fn parse_handoff_inputs(args: &Value) -> Result<(HandoffScope<'_>, Option<&str>, SummaryOverrides), ReadError> {
    let scope = match (optional_id(args, "task_id")?, optional_id(args, "triage_id")?) {
        (Some(tid), None) => HandoffScope::Ticket(tid),
        (None, Some(tr)) => HandoffScope::Triage(tr),
        _ => return Err(ReadError::Rule("INVALID_INPUT", json!({"field": "task_id", "expected": "exactly one of task_id or triage_id"}))),
    };
    let target_id = optional_id(args, "target_session_id")?;
    let overrides = parse_overrides(args.get("summary_overrides"))?;
    Ok((scope, target_id, overrides))
}

fn parse_overrides(raw: Option<&Value>) -> Result<SummaryOverrides, ReadError> {
    let Some(val) = raw.filter(|v| !v.is_null()) else { return Ok(SummaryOverrides::default()); };
    let obj = val.as_object().ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": "summary_overrides", "expected": "JSON object"})))?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "summary" | "completed_work" | "remaining_steps" | "context_notes") {
            return Err(ReadError::Rule("INVALID_INPUT", json!({"field": "summary_overrides", "expected": "summary, completed_work, remaining_steps, or context_notes"})));
        }
    }
    let summary = optional_clean_text(obj.get("summary"), "summary_overrides.summary", 16_000)?;
    let completed_work = optional_clean_text(obj.get("completed_work"), "summary_overrides.completed_work", 8_000)?;
    let context_notes = optional_clean_text(obj.get("context_notes"), "summary_overrides.context_notes", 8_000)?;
    let remaining_steps = parse_steps(obj.get("remaining_steps"))?;
    let edited = summary.is_some() || completed_work.is_some() || remaining_steps.is_some() || context_notes.is_some();
    Ok(SummaryOverrides { edited, summary, completed_work, remaining_steps, context_notes })
}

fn parse_steps(raw: Option<&Value>) -> Result<Option<Vec<String>>, ReadError> {
    let Some(val) = raw.filter(|v| !v.is_null()) else { return Ok(None); };
    let arr = val.as_array().filter(|a| a.len() <= 50).ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": "summary_overrides.remaining_steps", "expected": "array of up to 50 strings"})))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 1000 && !s.contains('\0')).ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": "summary_overrides.remaining_steps", "expected": "non-empty strings up to 1000 bytes"})))?;
        reject_credentials_in_text(s, "summary_overrides.remaining_steps")?;
        out.push(s.to_owned());
    }
    Ok(Some(out))
}

fn optional_clean_text(val: Option<&Value>, field: &str, limit: usize) -> Result<Option<String>, ReadError> {
    let Some(v) = val.filter(|v| !v.is_null()) else { return Ok(None); };
    let s = v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= limit && !s.contains('\0')).ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": field, "expected": format!("non-empty text up to {limit} bytes")})))?;
    reject_credentials_in_text(s, field)?;
    Ok(Some(s.to_owned()))
}

fn optional_id<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, ReadError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().filter(|s| identifier_valid(s)).map(Some).ok_or_else(|| ReadError::Rule("INVALID_INPUT", json!({"field": field, "expected": "valid identifier"}))),
    }
}
