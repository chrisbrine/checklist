use super::{event, lock};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_queues::{Job, enqueue_job};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub const RETENTION_JOB_KIND: &str = "automatic_backup_retention";

#[derive(sqlx::FromRow)]
struct Published {
    created_at: OffsetDateTime,
    verified_at: OffsetDateTime,
    project: Option<String>,
    principal: String,
    command_id: String,
    intent: Value,
    issuer: Option<String>,
    issuer_kind: Option<String>,
}

pub struct VerifiedBackup {
    pub manifest_object: Uuid,
    pub manifest_sha256: Digest,
    pub object_count: i64,
    pub logical_bytes: i64,
    pub captured_project_ids: Vec<String>,
}

/// Called in Store::finish_operation after independent verification and durable
/// publication. This binds the generation, receipt, and protection atomically.
pub async fn publish_verified_backup(
    db: &mut PgConnection,
    operation_id: Uuid,
    verified: VerifiedBackup,
) -> Result<(Value, EventDraft), Error> {
    lock(db).await?;
    let projects: BTreeSet<_> = verified
        .captured_project_ids
        .iter()
        .map(String::as_str)
        .collect();
    if verified.object_count < 0
        || verified.logical_bytes < 0
        || projects
            .iter()
            .any(|id| !checklist_domain::identity::identifier_valid(id))
        || serde_json::to_vec(&projects)
            .map_err(|_| Error::InvalidInput)?
            .len()
            > 64 * 1024
    {
        return Err(Error::InvalidInput);
    }
    let published = publish_generation(db, operation_id, &verified).await?;
    let body = json!({
        "status":"complete","format":"checklist-store-snapshot","operation_id":operation_id,
        "backup_id":operation_id,"manifest_sha256":verified.manifest_sha256,"restore_supported":true,
        "captured_at": published.created_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
        "verified_at": published.verified_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
    });
    let (origin, session) = match published.issuer_kind.as_deref() {
        Some("agent_session") => ("agent", published.issuer.as_deref().ok_or(Error::Conflict)?),
        Some("owner_device") => ("human_ui", ""),
        _ => return Err(Error::Conflict),
    };
    let proof = published.intent["owner_proof_id"]
        .as_str()
        .and_then(|raw| raw.parse().ok());
    let event = event(
        published.project.as_deref(),
        None,
        &published.principal,
        "backup_created",
        proof,
        json!({
            "origin":origin,"session_id":session,"project_ids":if published.project.is_none() { Some(projects) } else { None },
            "operation_id":operation_id,"command_id":published.command_id,"manifest_sha256":verified.manifest_sha256,
            "captured_at":published.created_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
            "verified_at":published.verified_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
            "reason":published.intent["args"]["reason"],
        }),
    );
    enqueue_retention(db, operation_id).await?;
    Ok((body, event))
}

pub async fn enqueue_retention(db: &mut PgConnection, trigger: Uuid) -> Result<(), Error> {
    let trigger = trigger.to_string();
    enqueue_job(
        db,
        &Job {
            kind: RETENTION_JOB_KIND,
            dedupe_key: &trigger,
            project_id: None,
            machine_id: None,
            target_id: &trigger,
            target_generation: None,
        },
    )
    .await?;
    Ok(())
}

async fn publish_generation(
    db: &mut PgConnection,
    operation_id: Uuid,
    verified: &VerifiedBackup,
) -> Result<Published, Error> {
    let published: Option<Published> = sqlx::query_as(
        "UPDATE checklist.backup_generations g SET state='complete',revision=g.revision+1,
            completed_at=clock_timestamp(),verified_at=clock_timestamp(),manifest_object=$2,manifest_sha256=$3,
            applied_event_head=b.source_head,cleanup_proof_order=nextval('checklist.cleanup_backup_proof_order'),
            object_count=$4,logical_bytes=$5,receipt_principal=o.principal,receipt_command_id=o.command_id
         FROM checklist.operations o
         JOIN checklist.installation i ON i.incarnation=o.incarnation
         JOIN checklist.backup_capture_barriers b ON b.backup_id=o.id::text AND b.state='capturing'
         JOIN checklist.internal_receipts r ON r.id='operation-authority:' || o.id::text
               AND r.family='operation_authority'
         JOIN checklist.objects m ON m.id=$2 AND m.bucket_role='operator_recovery'
               AND m.state='available' AND m.sha256=$3
         WHERE o.id=$1 AND o.method='backup_create' AND o.state='running'
           AND g.id=b.backup_id AND g.state='capturing' AND b.source_snapshot_digest IS NOT NULL
         RETURNING g.created_at,g.verified_at,o.project_id::text AS project,o.principal::text,o.command_id::text,
                   o.intent,r.details#>>'{identity,issuer}' AS issuer,r.details#>>'{identity,kind}' AS issuer_kind",
    ).bind(operation_id).bind(verified.manifest_object).bind(verified.manifest_sha256.as_bytes())
        .bind(verified.object_count).bind(verified.logical_bytes).fetch_optional(&mut *db).await?;
    let published = published.ok_or(Error::Conflict)?;
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers SET state='published' WHERE backup_id=$1",
    )
    .bind(operation_id.to_string())
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.backup_capture_locators SET released_at=clock_timestamp()
         WHERE backup_id=$1 AND released_at IS NULL",
    )
    .bind(operation_id.to_string())
    .execute(&mut *db)
    .await?;
    Ok(published)
}

pub fn retention_completed_event(mut payload: Value, operation: String) -> EventDraft {
    payload["origin"] = json!(RETENTION_JOB_KIND);
    payload["trigger_operation_id"] = json!(operation);
    EventDraft {
        id: Uuid::new_v4(),
        project_id: None,
        entity_id: None,
        actor: "system:backup_retention".into(),
        kind: "backup_pruned".into(),
        entity_kind: Some("backup".into()),
        entity_revision: None,
        visibility: "owner".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}
