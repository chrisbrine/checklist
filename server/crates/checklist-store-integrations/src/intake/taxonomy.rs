//! Lazy `source:<provider>` tag creation with full project taxonomy revision tracking (§4.2).

use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, new_id};
use serde_json::{Value, json};
use sqlx::PgConnection;

use crate::error::IntegrationStoreError;

const TAXONOMY_SNAPSHOT_MAX_BYTES: usize = 220_000;

/// Resolve or lazily create the `source:<provider>` tag in project taxonomy (§4.2).
/// When inserting a new tag, advances `projects.taxonomy_revision` (plus `revision` and
/// `settings_revision`), writes the `taxonomy_revision` snapshot to `checklist.project_revisions`,
/// and pushes the `tag_updated` event in the same transaction.
pub(crate) async fn resolve_source_tag(
    db: &mut PgConnection,
    project_id: &str,
    provider_id: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<String, IntegrationStoreError> {
    let tag_name = format!("source:{provider_id}");
    if let Some(existing) = lookup_active_tag_id(db, project_id, &tag_name).await? {
        return Ok(existing);
    }
    let tag_id = insert_source_tag(db, project_id, &tag_name).await?;
    record_taxonomy_snapshot(db, project_id).await?;
    events.push(actor.event(
        project_id,
        (&tag_id, "tag"),
        "tag_updated",
        1,
        json!({"origin": actor.origin()}),
    ));
    Ok(tag_id)
}

async fn lookup_active_tag_id(
    db: &mut PgConnection,
    project_id: &str,
    tag_name: &str,
) -> Result<Option<String>, IntegrationStoreError> {
    let row = sqlx::query_scalar::<_, String>(
        "SELECT id::text FROM checklist.tags
         WHERE project_id = $1 AND name = $2 AND NOT retired
         ORDER BY sort_order, id LIMIT 1",
    )
    .bind(project_id)
    .bind(tag_name)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

async fn insert_source_tag(
    db: &mut PgConnection,
    project_id: &str,
    tag_name: &str,
) -> Result<String, IntegrationStoreError> {
    let tag_id = new_id();
    sqlx::query(
        "INSERT INTO checklist.tags (project_id, id, revision, name, color, sort_order, retired)
         VALUES ($1, $2, 1, $3, NULL, 0, false)",
    )
    .bind(project_id)
    .bind(&tag_id)
    .bind(tag_name)
    .execute(db)
    .await?;
    Ok(tag_id)
}

async fn load_taxonomy_rows(
    db: &mut PgConnection,
    project_id: &str,
) -> Result<(Vec<Value>, Vec<Value>), IntegrationStoreError> {
    let statuses: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(t) - 'storage_order' - 'updated_at'
         FROM checklist.statuses t
         WHERE project_id = $1 ORDER BY storage_order LIMIT 10001",
    )
    .bind(project_id)
    .fetch_all(&mut *db)
    .await?;
    let tags: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(t) - 'storage_order'
         FROM checklist.tags t
         WHERE project_id = $1 ORDER BY storage_order LIMIT 10001",
    )
    .bind(project_id)
    .fetch_all(db)
    .await?;
    Ok((statuses, tags))
}

async fn record_taxonomy_snapshot(
    db: &mut PgConnection,
    project_id: &str,
) -> Result<(), IntegrationStoreError> {
    let taxonomy: i64 = sqlx::query_scalar(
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
    let (statuses, tags) = load_taxonomy_rows(db, project_id).await?;
    let snap_id = new_id();
    let snapshot = json!({
        "id": snap_id,
        "project_id": project_id,
        "taxonomy_revision": taxonomy,
        "statuses": statuses,
        "tags": tags,
        "revision": 1,
    });
    let encoded_len = serde_json::to_vec(&snapshot)
        .map_err(|_| IntegrationStoreError::conflict("failed to serialize taxonomy snapshot"))?
        .len();
    if encoded_len > TAXONOMY_SNAPSHOT_MAX_BYTES {
        return Err(IntegrationStoreError::conflict(
            "taxonomy snapshot exceeds maximum size",
        ));
    }
    sqlx::query(
        "INSERT INTO checklist.project_revisions
             (project_id, id, family, revision, version, created_at, details)
         VALUES ($1, $2, 'taxonomy_revision', 1, $3, statement_timestamp(), $4)",
    )
    .bind(project_id)
    .bind(&snap_id)
    .bind(taxonomy)
    .bind(snapshot)
    .execute(db)
    .await?;
    Ok(())
}
