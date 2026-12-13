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
    origin: Option<String>,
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
    let qualification = &published.intent["args"]["qualification_name"];
    let body = receipt(
        &published,
        operation_id,
        verified.manifest_sha256,
        qualification,
    )?;
    let (origin, session) = match published.origin.as_deref() {
        Some("agent") => ("agent", published.issuer.as_deref().ok_or(Error::Conflict)?),
        Some(origin @ ("human_ui" | "service")) => (origin, ""),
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
            "reason":published.intent["args"]["reason"],"qualification_name":qualification,
        }),
    );
    enqueue_retention(db, operation_id).await?;
    Ok((body, event))
}

fn receipt(
    published: &Published,
    operation_id: Uuid,
    manifest_sha256: Digest,
    qualification: &Value,
) -> Result<Value, Error> {
    let mut body = json!({
        "status":"complete","format":"checklist-store-snapshot","operation_id":operation_id,
        "backup_id":operation_id,"manifest_sha256":manifest_sha256,"restore_supported":true,
        "captured_at": published.created_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
        "verified_at": published.verified_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
    });
    if qualification.is_string() {
        body["qualification_name"] = qualification.clone();
    }
    Ok(body)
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
    let published: Option<Published> = sqlx::query_as(include_str!("publish_generation.sql"))
        .bind(operation_id)
        .bind(verified.manifest_object)
        .bind(verified.manifest_sha256.as_bytes())
        .bind(verified.object_count)
        .bind(verified.logical_bytes)
        .fetch_optional(&mut *db)
        .await?;
    let published = published.ok_or(Error::Conflict)?;
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers SET state='published' WHERE backup_id=$1",
    )
    .bind(operation_id.to_string())
    .execute(&mut *db)
    .await?;
    sqlx::query(include_str!("release_capture_locators.sql"))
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
