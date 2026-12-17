//! Meaningful change classification, low-value edit grouping, and source refs (CL-642).

mod kinds;
#[cfg(test)]
mod tests;

pub(super) use kinds::summarize_delta;
use super::queries::{HydratedContext, MessageMeta, RawEvent};
use kinds::{classify_kind, is_meaningful_project_event};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Semantic change category exposed by `changes_list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChangeCategory {
    Ownership,
    Direction,
    Answer,
    Blocker,
    Outcome,
    Evidence,
    Membership,
    Note,
    LowValueEdit,
}

impl ChangeCategory {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Ownership => "ownership",
            Self::Direction => "direction",
            Self::Answer => "answer",
            Self::Blocker => "blocker",
            Self::Outcome => "outcome",
            Self::Evidence => "evidence",
            Self::Membership => "membership",
            Self::Note => "note",
            Self::LowValueEdit => "low_value_edit",
        }
    }

    pub(super) fn actionable(self) -> bool {
        !matches!(self, Self::LowValueEdit | Self::Note)
    }
}

struct PendingGroup {
    subject_key: String,
    subject: Value,
    project_id: String,
    first_occurred_at: String,
    last_occurred_at: String,
    last_seq: i64,
    last_epoch: i64,
    actors: Vec<String>,
    kinds: Vec<String>,
    source_refs: Vec<Value>,
}

/// Transform raw events into classified, grouped meaningful changes up to `limit`.
/// Returns `(changes, last_emitted_seq_and_epoch, truncated)`.
pub(super) fn build_page(
    rows: Vec<RawEvent>,
    scope_subjects: &BTreeMap<String, Value>,
    hydrated: &HydratedContext,
    caller_session: &str,
    owner: bool,
    limit: usize,
) -> (Vec<Value>, Option<(i64, i64)>, bool) {
    let mut out = Vec::new();
    let mut pending: Option<PendingGroup> = None;
    let mut last_emitted: Option<(i64, i64)> = None;
    let mut truncated = false;

    for row in rows {
        let Some((category, msg)) = classify_event(&row, hydrated, caller_session, owner) else {
            continue;
        };
        let subject = resolve_subject(&row, msg, scope_subjects, &hydrated.subjects);
        if !step_page_row(
            &mut pending,
            &mut out,
            &mut last_emitted,
            limit,
            (&row, category, msg, subject),
        ) {
            truncated = true;
            break;
        }
    }
    if !truncated && !flush_group(&mut pending, &mut out, &mut last_emitted, limit) {
        truncated = true;
    }
    (out, last_emitted, truncated)
}

fn step_page_row(
    pending: &mut Option<PendingGroup>,
    out: &mut Vec<Value>,
    last_emitted: &mut Option<(i64, i64)>,
    limit: usize,
    (row, category, msg, subject): (&RawEvent, ChangeCategory, Option<&MessageMeta>, Value),
) -> bool {
    let subject_key = format!(
        "{}:{}",
        row.project_id,
        subject["id"].as_str().unwrap_or(&row.entity_id)
    );
    if category == ChangeCategory::LowValueEdit {
        return push_low_value(pending, out, last_emitted, limit, (row, subject, subject_key));
    }
    if !flush_group(pending, out, last_emitted, limit) || out.len() >= limit {
        return false;
    }
    let item = build_change_item(row, category, msg, subject);
    *last_emitted = Some((row.seq, row.occurred_epoch));
    out.push(item);
    true
}

fn push_low_value(
    pending: &mut Option<PendingGroup>,
    out: &mut Vec<Value>,
    last_emitted: &mut Option<(i64, i64)>,
    limit: usize,
    (row, subject, subject_key): (&RawEvent, Value, String),
) -> bool {
    if let Some(group) = pending.as_mut()
        && group.subject_key == subject_key
    {
        group.last_occurred_at = row.occurred_at.clone();
        group.last_seq = row.seq;
        group.last_epoch = row.occurred_epoch;
        if !group.actors.contains(&row.actor) {
            group.actors.push(row.actor.clone());
        }
        if !group.kinds.contains(&row.kind) {
            group.kinds.push(row.kind.clone());
        }
        group.source_refs.push(source_ref(row, None));
        return true;
    }
    if !flush_group(pending, out, last_emitted, limit) {
        return false;
    }
    *pending = Some(PendingGroup {
        subject_key,
        subject,
        project_id: row.project_id.clone(),
        first_occurred_at: row.occurred_at.clone(),
        last_occurred_at: row.occurred_at.clone(),
        last_seq: row.seq,
        last_epoch: row.occurred_epoch,
        actors: vec![row.actor.clone()],
        kinds: vec![row.kind.clone()],
        source_refs: vec![source_ref(row, None)],
    });
    true
}

fn flush_group(
    pending: &mut Option<PendingGroup>,
    out: &mut Vec<Value>,
    last_emitted: &mut Option<(i64, i64)>,
    limit: usize,
) -> bool {
    if pending.is_none() {
        return true;
    }
    if out.len() >= limit {
        return false;
    }
    let group = pending.take().expect("checked");
    let count = group.source_refs.len();
    *last_emitted = Some((group.last_seq, group.last_epoch));
    out.push(json!({
        "id": group.source_refs.last().and_then(|r| r["event_id"].as_str()).unwrap_or_default(),
        "category": "edit_group",
        "kind": "grouped_edits",
        "actionable": false,
        "grouped_count": count,
        "first_occurred_at": group.first_occurred_at,
        "occurred_at": group.last_occurred_at,
        "project_id": group.project_id,
        "actors": group.actors,
        "event_kinds": group.kinds,
        "subject": group.subject,
        "summary": format!("{count} routine edit(s) grouped"),
        "source_refs": group.source_refs
    }));
    true
}

fn classify_event<'a>(
    row: &RawEvent,
    hydrated: &'a HydratedContext,
    _caller: &str,
    _owner: bool,
) -> Option<(ChangeCategory, Option<&'a MessageMeta>)> {
    if row.entity_kind == "project" && !is_meaningful_project_event(&row.kind) {
        return None;
    }
    if row.kind == "message_saved" || row.entity_kind == "message" {
        let msg = hydrated.messages.get(&row.entity_id).or_else(|| {
            row.payload["message_id"]
                .as_str()
                .and_then(|id| hydrated.messages.get(id))
        })?;
        let cat = if msg.origin == "human_ui" || msg.kind == "direction" || msg.requires_action {
            ChangeCategory::Direction
        } else {
            ChangeCategory::Note
        };
        return Some((cat, Some(msg)));
    }
    let cat = classify_kind(row.kind.as_str(), &row.payload)?;
    Some((cat, None))
}

fn resolve_subject(
    row: &RawEvent,
    msg: Option<&MessageMeta>,
    scope_subjects: &BTreeMap<String, Value>,
    hydrated_subjects: &BTreeMap<String, Value>,
) -> Value {
    let target_id = msg
        .and_then(|m| m.task_id.as_deref().or(m.triage_id.as_deref()))
        .or_else(|| row.payload["task_id"].as_str())
        .or_else(|| row.payload["triage_id"].as_str())
        .unwrap_or(&row.entity_id);
    scope_subjects
        .get(target_id)
        .or_else(|| hydrated_subjects.get(target_id))
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "kind": if row.entity_kind.is_empty() { "entity" } else { &row.entity_kind },
                "id": target_id,
                "project_id": row.project_id
            })
        })
}

fn build_change_item(
    row: &RawEvent,
    category: ChangeCategory,
    msg: Option<&MessageMeta>,
    subject: Value,
) -> Value {
    let mut item = json!({
        "id": row.id,
        "category": category.as_str(),
        "kind": row.kind,
        "actionable": category.actionable() || msg.is_some_and(|m| m.requires_action),
        "occurred_at": row.occurred_at,
        "project_id": row.project_id,
        "actor": row.actor,
        "subject": subject,
        "summary": describe_change(row, category, msg),
        "source_ref": source_ref(row, msg)
    });
    if let Some(m) = msg {
        item["message"] = json!({
            "id": m.id,
            "origin": m.origin,
            "kind": m.kind,
            "requires_action": m.requires_action,
            "excerpt": m.body_excerpt
        });
    }
    item
}

fn source_ref(row: &RawEvent, msg: Option<&MessageMeta>) -> Value {
    let mut reference = json!({
        "event_id": row.id,
        "entity_kind": row.entity_kind,
        "entity_id": row.entity_id,
        "project_id": row.project_id
    });
    if let Some(m) = msg {
        reference["message_id"] = json!(m.id);
    }
    for key in [
        "attempt_id",
        "request_id",
        "review_id",
        "review_request_id",
        "attachment_id",
        "relation_id",
        "manifest_id",
        "task_id",
        "triage_id",
    ] {
        if let Some(val) = row.payload[key].as_str() {
            reference[key] = json!(val);
        }
    }
    reference
}

fn describe_change(row: &RawEvent, category: ChangeCategory, msg: Option<&MessageMeta>) -> String {
    if let Some(m) = msg {
        return match category {
            ChangeCategory::Direction => format!(
                "Owner/actionable direction ({}): {}",
                m.origin, m.body_excerpt
            ),
            _ => format!("Note ({}): {}", m.origin, m.body_excerpt),
        };
    }
    format!("{}: {}", category.as_str(), row.kind.replace('_', " "))
}
