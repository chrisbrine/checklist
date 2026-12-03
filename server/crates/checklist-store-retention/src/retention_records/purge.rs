mod graph;
mod planning;
mod removal;

pub(super) use graph::references;
use removal::remove_records;

use super::{LIMIT, Ticket, bytes, digest, failure, receipts, safe_ticket, ticket};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Owned {
    family: String,
    pub id: String,
    alias: Option<String>,
    source_id: String,
    hash: String,
}

impl Owned {
    pub(super) fn is_exclusive(&self, shared: &HashSet<String>) -> bool {
        !shared.contains(&self.source_id)
    }
}

#[derive(Serialize, sqlx::FromRow)]
struct History {
    seq: i64,
    id: String,
    hash: String,
}

pub(super) struct Plan {
    pub ticket: Ticket,
    pub digest: String,
    pub impact: Value,
    removed: Vec<Owned>,
    history: Vec<History>,
    receipts: Vec<receipts::Candidate>,
    projections: Vec<Uuid>,
    snapshots: Vec<Uuid>,
    objects: Vec<bytes::CleanupTarget>,
    shared_count: usize,
}

pub(super) async fn plan(
    db: &mut PgConnection,
    project: &str,
    lookup: &str,
    incarnation: Uuid,
    automatic: bool,
    current_command: Option<(&str, &str)>,
) -> Result<Plan, Fault> {
    let task = ticket(db, project, lookup).await?;
    safe_ticket(db, project, &task, true).await?;
    if !automatic && task.data["trashed"] != true {
        return Err(failure("TRASH_REQUIRED"));
    }
    require_settled_work(db, project, &task.id).await?;
    let selection = planning::select(db, project, &task, current_command).await?;
    let shared = &selection.graph.shared;
    let counts = selection.counts()?;
    let shared_count = counts.shared_count;
    let managed = managed_inventory(db, project, &task.id).await?;
    let impact = selection.impact(project, &task, &counts, managed);
    drop(counts);
    let hash = digest(&(
        incarnation,
        &task.data,
        &impact,
        &selection.owned,
        &selection.graph.edges,
        selection.graph.body_hashes.iter().collect::<Vec<_>>(),
        &selection.history,
        &selection.relations,
        &selection.backup_observation,
    ))?;
    let removed = selection
        .owned
        .into_iter()
        .filter(|item| item.is_exclusive(shared))
        .collect();
    Ok(Plan {
        ticket: task,
        digest: hash,
        impact,
        removed,
        history: selection.history,
        receipts: selection.receipts,
        projections: selection.projections,
        snapshots: selection.snapshots,
        objects: selection.objects,
        shared_count,
    })
}

async fn require_settled_work(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Fault> {
    let outstanding: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.storage_jobs
            WHERE project_id=$1 AND task_id=$2 AND state IN ('queued','pending','running','leased','suspended')
            AND kind<>'ticket_object_delete')
         OR EXISTS (SELECT FROM checklist.storage_jobs j
            JOIN checklist.storage_job_items i ON i.job_id=j.id
            JOIN checklist.object_removal_intents r ON r.object_id=i.object_id AND r.state='admitted'
            WHERE j.project_id=$1 AND j.task_id=$2 AND i.state NOT IN ('removed','already_missing','retained','canceled'))
         OR EXISTS (SELECT FROM checklist.deliveries d
            JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
            WHERE m.project_id=$1 AND m.task_id=$2
              AND (d.external_outcome='unknown' OR EXISTS (
                SELECT FROM checklist.delivery_effect_attempts effect
                WHERE (effect.project_id,effect.delivery_id)=(d.project_id,d.id) AND effect.outcome='unknown')))",
    ).bind(project).bind(task).fetch_one(db).await?;
    if outstanding {
        return Err(failure("CLAIM_CONFLICT"));
    }
    Ok(())
}

async fn event_history(
    db: &mut PgConnection,
    project: &str,
    keys: &[String],
) -> Result<Vec<History>, Fault> {
    let history = sqlx::query_as::<_, History>(
        "SELECT seq,id::text,encode(sha256(convert_to(payload::text,'UTF8')),'hex') AS hash
         FROM checklist.events
         WHERE project_id=$1 AND (entity_id=ANY($2) OR checklist.retention_references(payload,$2))
         ORDER BY seq LIMIT $3",
    )
    .bind(project)
    .bind(keys)
    .bind(LIMIT + 1)
    .fetch_all(db)
    .await?;
    if history.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(history)
}

async fn preserved_history(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(Value, Vec<(String, i64)>), Fault> {
    let backup_observation: Value = sqlx::query_scalar(
        "SELECT COALESCE(jsonb_agg(jsonb_build_object('id',id,'created',created_at,'verified',verified_at)
                     ORDER BY id),'[]'::jsonb)
         FROM (SELECT id,created_at,verified_at FROM checklist.backup_generations
               WHERE state='complete' ORDER BY id LIMIT 1025) generations",
    ).fetch_one(&mut *db).await?;
    let backups = backup_observation.as_array().ok_or(Error::Conflict)?;
    if backups.len() > 1024 {
        return Err(failure("PURGE_LIMIT"));
    }
    let relations: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.relations
         WHERE project_id=$1 AND target_task_id=$2 ORDER BY id LIMIT $3",
    )
    .bind(project)
    .bind(task)
    .bind(LIMIT + 1)
    .fetch_all(&mut *db)
    .await?;
    if relations.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok((backup_observation, relations))
}

async fn managed_inventory(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(i64, i64), Fault> {
    Ok(sqlx::query_as(
        "SELECT count(*),COALESCE(sum(size),0)::bigint FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND mode='managed'",
    )
    .bind(project)
    .bind(task)
    .fetch_one(db)
    .await?)
}

fn display_family(table: &str) -> &str {
    match table {
        "archive_jobs" => "cleanup_job",
        "archive_job_pages" => "storage_job",
        "attachments" => "attachment",
        "attempts" => "attempt",
        "directions" => "direction_disposition",
        "findings" => "finding",
        "handoffs" => "handoff",
        "manifests" => "manifest",
        "messages" => "note",
        "relations" => "relation",
        "requests" => "request",
        "responses" => "request_response",
        "reviews" => "review",
        "review_requests" => "review_request",
        "workflow" => "workflow_record",
        other => other,
    }
}

/// These normalized membership and object pointers either leave with the
/// ticket or retain the exact indexed byte version separately. They are not
/// shared content owners. Other references, including foreign ones, count.
async fn ignored_sources(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<HashSet<String>, Fault> {
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT checklist.epic_reference_source_id(family,'record',doc)::text
         FROM (
           SELECT 'tickets' AS family,to_jsonb(t) AS doc FROM checklist.tickets t WHERE project_id=$1 AND id=$2
           UNION ALL SELECT 'ticket_tags',to_jsonb(t) FROM checklist.ticket_tags t WHERE project_id=$1 AND ticket_id=$2
           UNION ALL SELECT 'triage_memberships',to_jsonb(t) FROM checklist.triage_memberships t WHERE project_id=$1 AND task_id=$2
           UNION ALL SELECT 'batch_members',to_jsonb(t) FROM checklist.batch_members t WHERE project_id=$1 AND task_id=$2
           UNION ALL SELECT 'objects',to_jsonb(o) FROM checklist.objects o WHERE project_id=$1 AND ticket_id=$2
           UNION ALL SELECT 'object_references',to_jsonb(r) FROM checklist.object_references r
               WHERE project_id=$1 AND ticket_id=$2 AND
                   (NOT active OR (ref_kind='attachment' AND EXISTS (
                       SELECT FROM checklist.objects own WHERE own.id=r.object_id
                         AND own.project_id=$1 AND own.ticket_id=$2 AND own.bucket_role='managed')))
         ) pointers LIMIT $3",
    ).bind(project).bind(task).bind(LIMIT + 1).fetch_all(db).await?;
    if sources.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(sources.into_iter().collect())
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
    actor: &str,
    proof: Option<Uuid>,
) -> Result<(Value, EventDraft, bool), Fault> {
    let task = &plan.ticket.id;
    let expired = receipts::retire(db, &plan.receipts, &plan.projections, &plan.snapshots).await?;
    receipts::advance_removal(db, project).await?;
    checklist_store_project_transfer::history::retire_for_purged_ticket(db, project, task).await?;
    // The original ownership proof is in exact object descriptors. A large
    // inventory of removed record IDs is unnecessary after leaving that graph.
    let receipt = bytes::enqueue(
        db,
        project,
        task,
        "task_purge",
        json!({"cleanup_policy_version":2}),
        &plan.objects,
    )
    .await?;
    let pending = receipt["state"] == "queued";
    let scrubbed = scrub_ticket_records(db, project, plan).await?;
    let purged: Value = sqlx::query_scalar(
        "UPDATE checklist.tickets SET title='Purged ticket',brief=NULL,kind=NULL,readiness=NULL,
            priority=NULL,sort_order=NULL,epic_id=NULL,status_id=NULL,active_attempt_id=NULL,
            current_manifest_id=NULL,assigned_session_id=NULL,assigned_owner=false,
            archived=true,trashed=true,purged=true,revision=revision+1,created_at=NULL,updated_at=NULL,
            closed_at=NULL,close_activity_at=NULL,health_due_at=NULL,purged_at=clock_timestamp(),
            details=jsonb_build_object('purged_by',$4::text)
         WHERE project_id=$1 AND id=$2 AND revision=$3 AND NOT purged
         RETURNING jsonb_build_object('id',id,'project_id',project_id,'key',key,'title',title,
             'revision',revision,'purged',purged,'purged_at',purged_at,'purged_by',$4::text,
             'archived',archived,'trashed',trashed)",
    ).bind(project).bind(task).bind(plan.ticket.revision).bind(actor).fetch_optional(db).await?
        .ok_or_else(|| failure("PURGE_PREVIEW_STALE"))?;
    let count = json!({
        "removed_records":plan.removed.len(), "retained_shared_records":plan.shared_count,
        "history_events":scrubbed,
        "expired_commands":expired, "managed_bytes_deleted":0
    });
    let audit = EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(task.clone()),
        actor: actor.into(),
        kind: "task_purged".into(),
        entity_kind: Some("task".into()),
        entity_revision: purged["revision"].as_i64(),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: proof,
        payload: count.clone(),
    };
    Ok((
        json!({
            "task":purged,"counts":count,"byte_deletion_receipt_id":receipt["id"],"byte_deletion":receipt,
            "managed_bytes_action":if pending {"pending"} else {"completed"},
        }),
        audit,
        pending,
    ))
}

async fn scrub_ticket_records(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
) -> Result<usize, Fault> {
    let task = &plan.ticket.id;
    let removed_ids: Vec<_> = plan.removed.iter().map(|entry| entry.id.clone()).collect();
    sqlx::query(
        "UPDATE checklist.object_references SET active=false WHERE project_id=$1 AND ticket_id=$2
           AND ref_id=ANY($3) AND active",
    )
    .bind(project)
    .bind(task)
    .bind(&removed_ids)
    .execute(&mut *db)
    .await?;
    // Typed containers retain their own history and other members.
    for sql in [
        "DELETE FROM checklist.triage_memberships WHERE project_id=$1 AND task_id=$2",
        "DELETE FROM checklist.batch_members WHERE project_id=$1 AND task_id=$2",
        "DELETE FROM checklist.ticket_tags WHERE project_id=$1 AND ticket_id=$2",
        "DELETE FROM checklist.ticket_search_grams WHERE project_id=$1 AND source_id=$2 AND source_kind IN ('worker_ticket','owner_ticket')",
    ] {
        sqlx::query(sql)
            .bind(project)
            .bind(task)
            .execute(&mut *db)
            .await?;
    }
    remove_records(db, project, &plan.removed).await?;
    let sequences: Vec<_> = plan.history.iter().map(|row| row.seq).collect();
    let scrubbed = sqlx::query(
        "UPDATE checklist.events SET payload='{}',visibility='purged',visibility_key=NULL,owner_proof_id=NULL
         WHERE project_id=$1 AND seq=ANY($2)",
    ).bind(project).bind(&sequences).execute(&mut *db).await?;
    if scrubbed.rows_affected() != sequences.len() as u64 {
        return Err(Error::Conflict.into());
    }
    Ok(sequences.len())
}

pub(super) struct Exclusive {
    pub ids: Vec<String>,
    pub sources: Vec<String>,
    pub previews: HashSet<String>,
}

impl Exclusive {
    fn from_rows(owned: &[Owned], shared: &HashSet<String>) -> Self {
        let (ids, sources) = owned
            .iter()
            .filter(|item| item.is_exclusive(shared))
            .map(|item| (item.id.clone(), item.source_id.clone()))
            .unzip();
        let previews = owned
            .iter()
            .filter(|item| item.family == "cleanup_preview" && item.is_exclusive(shared))
            .map(|item| item.source_id.clone())
            .collect();
        Self {
            ids,
            sources,
            previews,
        }
    }
}

pub(super) async fn exclusive(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Exclusive, Fault> {
    let owned = owned_rows(db, project, task).await?;
    let ignored = ignored_sources(db, project, task).await?;
    let graph = references(db, project, &owned, Some(task), &ignored).await?;
    Ok(Exclusive::from_rows(&owned, &graph.shared))
}

async fn owned_rows(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<Owned>, Fault> {
    let owned = sqlx::query_as::<_, Owned>(include_str!("owned.sql"))
        .bind(project)
        .bind(task)
        .bind(LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    if owned.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    Ok(owned)
}
