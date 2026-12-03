use super::{
    LIMIT, Ticket, bytes, digest, failure, preview_payloads, preview_refs, receipts, safe_ticket,
    ticket,
};
use crate::{Error, events::EventDraft, projects::Fault};
use checklist_domain::identity::Digest;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Owned {
    family: String,
    pub(super) id: String,
    alias: Option<String>,
    source_id: String,
    hash: String,
}

impl Owned {
    pub(super) fn is_exclusive(&self, shared: &HashSet<String>) -> bool {
        !shared.contains(&self.source_id)
    }
}

#[derive(Serialize, sqlx::FromRow, Eq, Ord, PartialEq, PartialOrd)]
struct Edge {
    source_id: String,
    project: Option<String>,
    target: String,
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
    ).bind(project).bind(&task.id).fetch_one(&mut *db).await?;
    if outstanding {
        return Err(failure("CLAIM_CONFLICT"));
    }
    let owned = owned_rows(db, project, &task.id).await?;
    let ignored = ignored_sources(db, project, &task.id).await?;
    let graph = references(db, project, &owned, Some(&task.id), &ignored).await?;
    let shared = &graph.shared;
    let own = Exclusive::from_rows(&owned, shared);
    let objects = bytes::inventory(
        db,
        project,
        &task.id,
        bytes::ByteScope::Ticket(Some(&own)),
        None,
        None,
    )
    .await?;
    let mut keys = own.ids;
    keys.push(task.id.clone());
    let history = sqlx::query_as::<_, History>(
        "SELECT seq,id::text,encode(sha256(convert_to(payload::text,'UTF8')),'hex') AS hash
         FROM checklist.events
         WHERE project_id=$1 AND (entity_id=ANY($2) OR checklist.retention_references(payload,$2))
         ORDER BY seq LIMIT $3",
    )
    .bind(project)
    .bind(&keys)
    .bind(LIMIT + 1)
    .fetch_all(&mut *db)
    .await?;
    if history.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    let receipts = receipts::select(db, project, &keys).await?;
    let (projections, snapshots) = receipts::projections(db, &keys, current_command).await?;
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
    .bind(&task.id)
    .bind(LIMIT + 1)
    .fetch_all(&mut *db)
    .await?;
    if relations.len() as i64 > LIMIT {
        return Err(failure("PURGE_LIMIT"));
    }
    let shared_count = owned
        .iter()
        .filter(|item| !item.is_exclusive(shared))
        .count();
    let mut owned_counts = BTreeMap::<&str, usize>::new();
    for item in owned.iter().filter(|item| item.is_exclusive(shared)) {
        *owned_counts
            .entry(display_family(&item.family))
            .or_default() += 1;
    }
    let managed: (i64, i64) = sqlx::query_as(
        "SELECT count(*),COALESCE(sum(size),0)::bigint FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND mode='managed'",
    )
    .bind(project)
    .bind(&task.id)
    .fetch_one(&mut *db)
    .await?;
    let impact = json!({
        "task_id":task.id, "project_id":project, "expected_revision":task.revision,
        "record_counts":owned_counts, "removed_record_count":owned.len()-shared_count,
        "shared_record_count":shared_count, "history_events":history.len(),
        "preserved_relation_count":relations.len(), "managed_attachment_count":managed.0,
        "managed_attachment_logical_bytes":managed.1,
        "managed_bytes_deleted":0, "managed_bytes_action":"post_commit_deletion",
        "byte_deletion":bytes::summarize(&objects), "byte_deletion_objects":objects, "known_backup_count":backups.len(),
        "known_backup_creation_times":backups.iter().map(|backup| &backup["created"]).collect::<Vec<_>>(),
        "known_backup_observed_times":backups.iter().filter_map(|backup| backup["verified"].as_str()).collect::<Vec<_>>()
    });
    let hash = digest(&(
        incarnation,
        &task.data,
        &impact,
        &owned,
        &graph.edges,
        graph.body_hashes.iter().collect::<Vec<_>>(),
        &history,
        &relations,
        &backup_observation,
    ))?;
    let removed = owned
        .into_iter()
        .filter(|item| item.is_exclusive(shared))
        .collect();
    Ok(Plan {
        ticket: task,
        digest: hash,
        impact,
        removed,
        history,
        receipts,
        projections,
        snapshots,
        objects,
        shared_count,
    })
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
    crate::project_transfer::retire_for_purged_ticket(db, project, task).await?;
    let removed_ids: Vec<_> = plan.removed.iter().map(|entry| entry.id.clone()).collect();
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
        "history_events":sequences.len(),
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

async fn remove_records(db: &mut PgConnection, p: &str, removed: &[Owned]) -> Result<(), Error> {
    let previews: Vec<_> = removed
        .iter()
        .filter(|entry| entry.family == "cleanup_preview")
        .map(|entry| entry.id.as_str())
        .collect();
    let payloads = preview_payloads::remove_previews(db, p, &previews).await?;
    // Immediate foreign keys are ordered here. The baseline already defers
    // the ticket/attempt/manifest/review cycle to transaction commit.
    for (family, sql) in [
        (
            "deliveries",
            "DELETE FROM checklist.delivery_effect_attempts WHERE project_id=$1 AND delivery_id=ANY($2)",
        ),
        (
            "deliveries",
            "DELETE FROM checklist.deliveries WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "directions",
            "DELETE FROM checklist.direction_dispositions WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "messages",
            "DELETE FROM checklist.messages WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "responses",
            "DELETE FROM checklist.request_responses WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "requests",
            "DELETE FROM checklist.human_requests WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "findings",
            "DELETE FROM checklist.findings WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "reviews",
            "DELETE FROM checklist.reviews WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "review_requests",
            "DELETE FROM checklist.review_requests WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "manifests",
            "DELETE FROM checklist.manifest_contributors WHERE project_id=$1 AND manifest_id=ANY($2)",
        ),
        (
            "manifests",
            "DELETE FROM checklist.manifests WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "handoffs",
            "DELETE FROM checklist.handoffs WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "attempts",
            "DELETE FROM checklist.historical_file_scopes WHERE project_id=$1 AND attempt_id=ANY($2)",
        ),
        (
            "attempts",
            "DELETE FROM checklist.reservations WHERE project_id=$1 AND attempt_id=ANY($2)",
        ),
        (
            "attempts",
            "DELETE FROM checklist.attempts WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "import",
            "DELETE FROM checklist.import_records WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "workflow",
            "DELETE FROM checklist.workflow_records WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "archive_job_pages",
            "DELETE FROM checklist.storage_job_descriptor_pages WHERE project_id=$1 AND page_id=ANY($2)",
        ),
        (
            "archive_jobs",
            "DELETE FROM checklist.storage_job_items i USING checklist.storage_jobs j
             WHERE j.project_id=$1 AND j.id=ANY($2) AND i.job_id=j.id",
        ),
        (
            "archive_jobs",
            "DELETE FROM checklist.storage_jobs WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "attachments",
            "DELETE FROM checklist.attachments WHERE project_id=$1 AND id=ANY($2)",
        ),
        (
            "relations",
            "DELETE FROM checklist.relations WHERE project_id=$1 AND id=ANY($2)",
        ),
    ] {
        let ids: Vec<_> = removed
            .iter()
            .filter(|entry| entry.family == family)
            .map(|entry| &entry.id)
            .collect();
        if !ids.is_empty() {
            sqlx::query(sql).bind(p).bind(ids).execute(&mut *db).await?;
        }
    }
    preview_payloads::discard_unowned(db, &payloads).await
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

pub(super) struct References {
    edges: Vec<Edge>,
    body_hashes: BTreeMap<(String, String), Digest>,
    pub(super) shared: HashSet<String>,
}

pub(super) async fn references(
    db: &mut PgConnection,
    project: &str,
    owned: &[Owned],
    task: Option<&str>,
    ignored: &HashSet<String>,
) -> Result<References, Fault> {
    let mut by_token = BTreeMap::<&str, Vec<&str>>::new();
    for row in owned {
        by_token.entry(&row.id).or_default().push(&row.source_id);
        if let Some(alias) = &row.alias
            && alias != &row.id
        {
            by_token.entry(alias).or_default().push(&row.source_id);
        }
    }
    let mut targets: HashSet<_> = by_token.keys().copied().collect();
    targets.extend(task);
    let keys: Vec<_> = targets.iter().copied().collect();
    let edge_limit = LIMIT * 8;
    let mut edges = sqlx::query_as::<_, Edge>(include_str!("purge_edges.sql"))
        .bind(&keys)
        .bind(edge_limit + 1)
        .fetch_all(&mut *db)
        .await?;
    if edges.len() as i64 > edge_limit {
        return Err(failure("PURGE_LIMIT"));
    }
    let unproved: bool = sqlx::query_scalar(
        "SELECT NOT index_ready OR EXISTS(SELECT FROM checklist.epic_unproven_sources
            WHERE source_kind='record' AND (reason<>'payload_too_large' OR source_project_id IS NULL))
         FROM checklist.epic_reference_fence WHERE singleton",
    ).fetch_one(&mut *db).await?;
    if unproved {
        return Err(failure("PURGE_LIMIT"));
    }
    let mut body_hashes = BTreeMap::new();
    let mut record_matches = |project: String, source: String, hash, matches: HashSet<&str>| {
        if (edges.len() + matches.len()) as i64 > edge_limit {
            return Err(failure("PURGE_LIMIT"));
        }
        edges.extend(matches.into_iter().map(|target| Edge {
            source_id: source.clone(),
            project: Some(project.clone()),
            target: target.into(),
        }));
        body_hashes.insert((project, source), hash);
        Ok(())
    };
    preview_refs::large_records(db, &targets, &mut record_matches).await?;
    preview_refs::matches(db, &targets, |_, _| false, record_matches).await?;
    edges.sort_unstable();

    let owned_sources: HashSet<_> = owned.iter().map(|item| item.source_id.as_str()).collect();
    let mut shared = HashSet::new();
    let mut outgoing = BTreeMap::<&str, Vec<&str>>::new();
    for edge in &edges {
        let local = edge.project.as_deref() == Some(project);
        let matched = by_token
            .get(edge.target.as_str())
            .into_iter()
            .flatten()
            .copied();
        if local && owned_sources.contains(edge.source_id.as_str()) {
            outgoing.entry(&edge.source_id).or_default().extend(matched);
        } else if !local || !ignored.contains(&edge.source_id) {
            shared.extend(matched);
        }
    }
    let mut pending: Vec<_> = shared.iter().copied().collect();
    while let Some(source) = pending.pop() {
        for &target in outgoing.get(source).into_iter().flatten() {
            if shared.insert(target) {
                pending.push(target);
            }
        }
    }
    let shared = shared.into_iter().map(str::to_owned).collect();
    Ok(References {
        edges,
        body_hashes,
        shared,
    })
}
