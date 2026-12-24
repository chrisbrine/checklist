//! Query parsing and reply assembly helpers for `changes_list` (CL-642, CL-720).

use crate::changes::{
    ChangesAnchor, ChangesAnchorError, ChangesReadQuery, ChangesScopeTarget, ParsedChangesQuery,
    ResolvedAnchorInfo,
};
use crate::changes_guidance::{anchor_metadata, refresh_hint_block};
use checklist_domain::identity::identifier_valid;
use serde_json::{Value, json};

fn bad_input(field: &str, expected: Value) -> ChangesAnchorError {
    ChangesAnchorError::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected}),
    )
}

/// Validate `changes_list` scope, selector, limit, cursor, and `start_from` anchor parameters.
pub fn parse_changes_query(
    query: ChangesReadQuery<'_>,
) -> Result<ParsedChangesQuery<'_>, ChangesAnchorError> {
    if query.task.is_some() && query.triage.is_some() {
        return Err(bad_input(
            "task_id",
            json!("at most one of task_id or triage_id"),
        ));
    }
    if query.project.is_some_and(|p| !identifier_valid(p)) {
        return Err(bad_input("project_id", json!("valid project identifier")));
    }
    let mode = resolve_mode(query)?;
    if matches!(mode, "task" | "triage") && query.project.is_none() {
        return Err(bad_input(
            "project_id",
            json!("required for task_id or triage_id"),
        ));
    }
    if query.limit.is_some_and(|n| n < 1) {
        return Err(bad_input("limit", json!("positive integer")));
    }
    let start_from = parse_start_from(query.start_from, query.cursor.is_some())?;
    Ok(ParsedChangesQuery {
        mode,
        project: query.project,
        selector: query.task.or(query.triage),
        cursor: query.cursor,
        start_from,
        limit: query.limit,
    })
}

fn parse_start_from(
    raw: Option<&str>,
    has_cursor: bool,
) -> Result<Option<ChangesAnchor>, ChangesAnchorError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let anchor = ChangesAnchor::parse(raw)
        .ok_or_else(|| bad_input("start_from", json!(ChangesAnchor::ALL)))?;
    if has_cursor && anchor != ChangesAnchor::LastResume {
        return Err(bad_input(
            "start_from",
            json!(
                "omit cursor when starting from current_snapshot, latest_checkpoint, or beginning_of_history"
            ),
        ));
    }
    Ok(Some(anchor))
}

fn resolve_mode(query: ChangesReadQuery<'_>) -> Result<&'static str, ChangesAnchorError> {
    match (query.scope, query.task.is_some(), query.triage.is_some()) {
        (Some("task") | None, true, false) => Ok("task"),
        (Some("triage") | None, false, true) => Ok("triage"),
        (Some("my_work") | None, false, false) => Ok("my_work"),
        (Some("task"), false, _) => Err(bad_input("task_id", json!("required when scope is task"))),
        (Some("triage"), _, false) => Err(bad_input(
            "triage_id",
            json!("required when scope is triage"),
        )),
        _ => Err(bad_input("scope", json!(["task", "triage", "my_work"]))),
    }
}

/// Compute the next strictly monotonic cursor sequence without gaps at pagination boundaries.
pub fn next_cursor_seq(
    after_seq: i64,
    head: i64,
    last_emitted: Option<(i64, i64)>,
    last_raw_seq: Option<i64>,
    (emitted_truncated, raw_hit_cap): (bool, bool),
) -> i64 {
    if emitted_truncated {
        last_emitted.map_or(after_seq, |(seq, _)| seq)
    } else if raw_hit_cap {
        last_raw_seq.unwrap_or(after_seq)
    } else {
        after_seq.max(head)
    }
}

/// Assemble the standard `changes_list` response payload without exposing internal sequences.
pub fn build_changes_reply(
    scope_summary: &Value,
    target: ChangesScopeTarget<'_>,
    anchor_info: &ResolvedAnchorInfo,
    changes: Vec<Value>,
    (has_more, next_cursor): (bool, String),
) -> Value {
    let actionable_count = changes
        .iter()
        .filter(|item| item["actionable"] == true)
        .count();
    json!({
        "scope": scope_summary,
        "anchor": anchor_metadata(anchor_info),
        "changes": changes,
        "count": changes.len(),
        "actionable_count": actionable_count,
        "has_more": has_more,
        "next_cursor": next_cursor,
        "refresh_hint": refresh_hint_block(target)
    })
}
