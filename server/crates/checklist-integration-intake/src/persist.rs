//! Atomic single-transaction persistence for prepared Draft tickets, `external_items`
//! and managed attachments (`CL-748`).

mod attachments;

use checklist_store_core::{Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, IntakeOutcome, get_link, import_item_in_tx,
    lock_intake_order, lookup_latest_external_item,
};
use checklist_store_projects::{Actor, new_id};
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::types::{IntakeTxCommit, PreparedIntakeItem};
use attachments::persist_staged_attachments;

const TAXONOMY_SNAPSHOT_LIMIT: usize = 220_000;

/// Execute atomic Draft ticket creation, lazy Epic/Triage/tag resolution, `external_items`
/// persistence, and managed `checklist.attachments` writes inside ONE PostgreSQL transaction.
pub async fn commit_prepared_in_tx(
    db: &mut PgConnection,
    prepared: &PreparedIntakeItem,
) -> Result<IntakeTxCommit, IntakeError> {
    let mut atomic_input = prepared.atomic_input.clone();
    let mut extra_events = Vec::new();
    let requested_extra = filter_extra_tag_names(&prepared.provider_id, &prepared.extra_tag_names);
    if !requested_extra.is_empty() && should_materialize_ticket(db, prepared).await? {
        let extra_ids = resolve_extra_tags(
            db,
            (&prepared.project_id, &prepared.provider_id),
            &requested_extra,
            &mut extra_events,
        )
        .await?;
        append_unique_ids(&mut atomic_input.extra_tag_ids, extra_ids);
    }
    let mut tx_res = import_item_in_tx(db, &atomic_input).await?;
    extra_events.append(&mut tx_res.events);
    let attachments_persisted = match &tx_res.outcome {
        IntakeOutcome::Created { task_id, .. } => {
            persist_staged_attachments(
                db,
                &prepared.project_id,
                task_id,
                &prepared.provider_id,
                &prepared.staged_attachments,
            )
            .await?
        }
        _ => 0,
    };
    Ok(IntakeTxCommit {
        outcome: tx_res.outcome,
        attachments_persisted,
        events: extra_events,
    })
}

/// Open a verified-primary write transaction, commit the prepared Draft ticket + `external_items`
/// + managed attachments atomically, and flush events.
pub async fn commit_prepared_atomic(
    primary: &Primary,
    prepared: &PreparedIntakeItem,
) -> Result<(IntakeOutcome, usize), IntakeError> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let committed = commit_prepared_in_tx(&mut tx, prepared).await?;
    finish_transaction(tx, committed.events, false).await?;
    Ok((committed.outcome, committed.attachments_persisted))
}

fn append_unique_ids(target: &mut Vec<String>, extra: Vec<String>) {
    for id in extra {
        if !target.contains(&id) {
            target.push(id);
        }
    }
}

fn filter_extra_tag_names<'a>(provider_id: &str, tag_names: &'a [String]) -> Vec<&'a str> {
    let source_tag = format!("source:{provider_id}");
    tag_names
        .iter()
        .map(|s| s.trim())
        .filter(|name| !name.is_empty() && *name != source_tag)
        .collect()
}

async fn should_materialize_ticket(
    db: &mut PgConnection,
    prepared: &PreparedIntakeItem,
) -> Result<bool, IntakeError> {
    let link = get_link(db, &prepared.atomic_input.link_id).await?;
    lock_intake_order(db, &link.project_id).await?;
    let latest = lookup_latest_external_item(
        db,
        &link.provider_id,
        &link.host,
        &link.external_scope,
        &prepared.atomic_input.external_id,
    )
    .await?;
    Ok(disposition_creates_ticket(
        latest.as_ref(),
        prepared.atomic_input.regression_of_resolved,
    ))
}

fn disposition_creates_ticket(
    latest: Option<&ExternalItemRecord>,
    regression_of_resolved: bool,
) -> bool {
    let Some(existing) = latest else {
        return true;
    };
    match existing.disposition {
        ExternalItemDisposition::SkippedClosed | ExternalItemDisposition::ResolvedThenRegressed => {
            true
        }
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked => {
            regression_of_resolved && existing.checklist_resolved_at.is_some()
        }
        ExternalItemDisposition::TombstonePurged
        | ExternalItemDisposition::SkippedOnlyNew
        | ExternalItemDisposition::Unlinked => false,
    }
}

async fn resolve_extra_tags(
    db: &mut PgConnection,
    scope: (&str, &str),
    requested: &[&str],
    events: &mut Vec<EventDraft>,
) -> Result<Vec<String>, IntakeError> {
    let (project_id, provider_id) = scope;
    let mut ids = Vec::new();
    let mut created_ids = Vec::new();
    for &name in requested {
        let (tag_id, created) = find_or_insert_extra_tag(db, project_id, name).await?;
        if created {
            created_ids.push(tag_id.clone());
        }
        if !ids.contains(&tag_id) {
            ids.push(tag_id);
        }
    }
    if !created_ids.is_empty() {
        record_extra_tag_taxonomy(db, project_id, provider_id, &created_ids, events).await?;
    }
    Ok(ids)
}

async fn find_or_insert_extra_tag(
    db: &mut PgConnection,
    project_id: &str,
    name: &str,
) -> Result<(String, bool), IntakeError> {
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT id::text FROM checklist.tags
         WHERE project_id = $1 AND NOT retired AND name = $2
         ORDER BY sort_order, id LIMIT 1",
    )
    .bind(project_id)
    .bind(name)
    .fetch_optional(&mut *db)
    .await?
    {
        return Ok((existing, false));
    }
    let tag_id = new_id();
    sqlx::query(
        "INSERT INTO checklist.tags (project_id, id, revision, name, color, sort_order, retired)
         VALUES ($1, $2, 1, $3, NULL, 0, false)",
    )
    .bind(project_id)
    .bind(&tag_id)
    .bind(name)
    .execute(db)
    .await?;
    Ok((tag_id, true))
}

async fn record_extra_tag_taxonomy(
    db: &mut PgConnection,
    project_id: &str,
    provider_id: &str,
    created_ids: &[String],
    events: &mut Vec<EventDraft>,
) -> Result<(), IntakeError> {
    let next_taxonomy: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects
         SET revision = revision + 1,
             settings_revision = settings_revision + 1,
             taxonomy_revision = taxonomy_revision + 1,
             updated_at = statement_timestamp()
         WHERE id = $1
         RETURNING taxonomy_revision::bigint",
    )
    .bind(project_id)
    .fetch_one(&mut *db)
    .await?;
    write_taxonomy_revision_row(db, project_id, next_taxonomy).await?;
    let actor = service_tag_actor(provider_id);
    for tag_id in created_ids {
        events.push(actor.event(
            project_id,
            (tag_id, "tag"),
            "tag_updated",
            1,
            json!({"origin": actor.origin()}),
        ));
    }
    Ok(())
}

async fn write_taxonomy_revision_row(
    db: &mut PgConnection,
    project_id: &str,
    taxonomy_revision: i64,
) -> Result<(), IntakeError> {
    let snapshot_id = new_id();
    let payload: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'id', $2::text,
             'project_id', $1::text,
             'taxonomy_revision', $3::bigint,
             'revision', 1,
             'statuses', COALESCE((
                 SELECT jsonb_agg(to_jsonb(s) - 'storage_order' - 'updated_at' ORDER BY s.storage_order)
                 FROM (SELECT * FROM checklist.statuses WHERE project_id = $1 ORDER BY storage_order LIMIT 10001) s
             ), '[]'::jsonb),
             'tags', COALESCE((
                 SELECT jsonb_agg(to_jsonb(t) - 'storage_order' ORDER BY t.storage_order)
                 FROM (SELECT * FROM checklist.tags WHERE project_id = $1 ORDER BY storage_order LIMIT 10001) t
             ), '[]'::jsonb)
         )",
    )
    .bind(project_id)
    .bind(&snapshot_id)
    .bind(taxonomy_revision)
    .fetch_one(&mut *db)
    .await?;
    let encoded_bytes = serde_json::to_vec(&payload)
        .map_err(|_| IntakeError::invalid("taxonomy snapshot serialization failed"))?
        .len();
    if encoded_bytes > TAXONOMY_SNAPSHOT_LIMIT {
        return Err(IntakeError::invalid("taxonomy snapshot exceeds size cap"));
    }
    sqlx::query(
        "INSERT INTO checklist.project_revisions
             (project_id, id, family, revision, version, created_at, details)
         VALUES ($1, $2, 'taxonomy_revision', 1, $3, statement_timestamp(), $4)",
    )
    .bind(project_id)
    .bind(&snapshot_id)
    .bind(taxonomy_revision)
    .bind(payload)
    .execute(db)
    .await?;
    Ok(())
}

fn service_tag_actor(provider_id: &str) -> Actor {
    let principal = format!("service:integration-{provider_id}");
    Actor {
        principal: principal.clone(),
        issuer: principal,
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: new_id(),
    }
}
