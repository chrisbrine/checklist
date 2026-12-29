//! Optional structured message semantics (`purpose`, `action_requested`, `related_task_ids`,
//! `evidence_refs`) with non-authoritative provenance for ordinary notes (CL-647).

use super::persist::Note;
use crate::write::Write;
pub(super) use checklist_domain::communication::semantics_validation::EvidenceRef;
use checklist_domain::communication::{
    message_semantics::{MessagePurpose, text_fallback},
    semantics_validation::{parse_action, parse_purpose, validate_evidence_refs},
};
use checklist_store_projects::{Fault, id};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

const MAX_RELATED_TASKS: usize = 20;

pub(super) struct SemanticsInput<'a> {
    pub(super) purpose: Option<&'a str>,
    pub(super) action_requested: Option<&'a str>,
    pub(super) related_task_ids: &'a [String],
    pub(super) evidence_refs: &'a [EvidenceRef],
}

pub(super) async fn attach(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: SemanticsInput<'_>,
    note: &mut Note<'_>,
) -> Result<(), Fault> {
    let invalid = |field: &'static str| Fault::Rule("INVALID_INPUT", json!({"field": field}));
    let purpose = parse_purpose(input.purpose).map_err(invalid)?;
    let action = parse_action(input.action_requested).map_err(invalid)?;
    let related = resolve_related_tickets(db, work.project, input.related_task_ids).await?;
    let evidence = validate_evidence_refs(input.evidence_refs).map_err(invalid)?;
    if purpose.is_none() && action.is_none() && related.is_empty() && evidence.is_empty() {
        return Ok(());
    }
    write_semantics_fields(work, note, (purpose, action, related, evidence));
    Ok(())
}

fn write_semantics_fields(
    work: &Write<'_>,
    note: &mut Note<'_>,
    (purpose, action, related, evidence): (
        Option<MessagePurpose>,
        Option<&str>,
        Vec<Value>,
        Vec<Value>,
    ),
) {
    if let Some(p) = purpose {
        note.details["purpose"] = json!(p.wire());
        note.details["purpose_label"] = json!(p.label());
    }
    if let Some(act) = action {
        note.details["action_requested"] = json!(act);
    }
    if !related.is_empty() {
        note.details["related_tickets"] = json!(related);
    }
    if !evidence.is_empty() {
        note.details["evidence_refs"] = json!(evidence);
    }
    note.details["text_fallback"] = json!(text_fallback(purpose, action, note.body));
    let wire_origin = match work.actor.origin() {
        "owner_verified" => "human_ui",
        other => other,
    };
    // Structured labels on notes are informational only; agent notes never mint authority.
    note.details["grants_authority"] = json!(false);
    note.details["provenance"] = json!({
        "author_kind": work.actor.kind,
        "origin": wire_origin,
        "author_session_id": work.actor.session,
        "grants_authority": false,
    });
}

async fn resolve_related_tickets(
    db: &mut PgConnection,
    project: &str,
    ids: &[String],
) -> Result<Vec<Value>, Fault> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if ids.len() > MAX_RELATED_TASKS {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "related_task_ids"}),
        ));
    }
    let mut unique = BTreeSet::new();
    for raw in ids {
        let value = json!(raw);
        let valid = id(&value)?;
        unique.insert(valid.to_owned());
    }
    let requested: Vec<String> = unique.iter().cloned().collect();
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id::text, key, title FROM checklist.tickets
         WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged AND NOT trashed
         ORDER BY key, id",
    )
    .bind(project)
    .bind(&requested)
    .fetch_all(db)
    .await?;
    if rows.len() != unique.len() {
        return Err(Fault::Rule(
            "NOT_FOUND",
            json!({"field": "related_task_ids"}),
        ));
    }
    Ok(rows
        .into_iter()
        .map(|(task_id, key, title)| json!({"task_id": task_id, "key": key, "title": title}))
        .collect())
}
