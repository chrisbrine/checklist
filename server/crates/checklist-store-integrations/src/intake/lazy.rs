//! Lazy Epic, per-provider plan Triage, and `source:<provider>` tag resolution (§4.2, §5).

use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, epics, new_id};
use checklist_store_triage::TriageWrite;
use serde_json::json;
use sqlx::PgConnection;

use crate::error::IntegrationStoreError;
use crate::types::{EpicMode, IntegrationLinkRecord};

/// Resolve or lazily create/unarchive the destination Epic for `link` inside the intake tx (§5).
pub(crate) async fn resolve_epic(
    db: &mut PgConnection,
    link: &IntegrationLinkRecord,
    default_name: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<String, IntegrationStoreError> {
    if let Some(eid) = link.epic_id.as_deref() {
        ensure_epic_unarchived(db, &link.project_id, eid, actor, events).await?;
        return Ok(eid.to_owned());
    }
    if link.epic_mode != EpicMode::CreateOnFirstItem {
        return Err(IntegrationStoreError::invalid(
            "link requires an existing epic_id",
        ));
    }
    let name = link
        .epic_name_template
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_name);
    let created = epics::write(
        db,
        &link.project_id,
        "epic_create",
        &json!({ "name": name, "brief": format!("External items for {}", link.scope_display) }),
        actor,
        events,
    )
    .await?;
    let epic_id = created["id"]
        .as_str()
        .ok_or_else(|| IntegrationStoreError::conflict("epic_create returned no id"))?
        .to_owned();
    sqlx::query(
        "UPDATE checklist.integration_links
         SET epic_id = $2, updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(&link.id)
    .bind(&epic_id)
    .execute(db)
    .await?;
    Ok(epic_id)
}

async fn ensure_epic_unarchived(
    db: &mut PgConnection,
    project_id: &str,
    epic_id: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), IntegrationStoreError> {
    let row: Option<(bool, i64)> = sqlx::query_as(
        "SELECT archived, revision::bigint FROM checklist.epics
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(epic_id)
    .fetch_optional(&mut *db)
    .await?;
    let (archived, rev) = row.ok_or(IntegrationStoreError::NotFound)?;
    if !archived {
        return Ok(());
    }
    sqlx::query(
        "UPDATE checklist.epics
         SET archived = false, revision = revision + 1, updated_at = statement_timestamp()
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(epic_id)
    .execute(&mut *db)
    .await?;
    events.push(actor.event(
        project_id,
        (epic_id, "epic"),
        "group_edited",
        rev + 1,
        json!({}),
    ));
    Ok(())
}

/// Resolve or lazily create/restore the unorchestrated per-provider plan Triage (§5).
/// Never adds tickets to an orchestrated Triage (`CL-780` boundary).
pub(crate) async fn resolve_plan_triage(
    db: &mut PgConnection,
    link: &IntegrationLinkRecord,
    default_triage_name: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<String, IntegrationStoreError> {
    if let Some(tid) = try_reuse_plan_triage(db, link, actor, events).await? {
        return Ok(tid);
    }
    let mut write = TriageWrite {
        project: &link.project_id,
        actor,
        events: Vec::new(),
    };
    let tid = write
        .create(
            db,
            default_triage_name,
            json!({"purpose": format!("Retrieved {default_triage_name}")}),
        )
        .await?;
    events.extend(write.events);
    sync_provider_triage(db, &link.project_id, &link.provider_id, &tid).await?;
    Ok(tid)
}

async fn try_reuse_plan_triage(
    db: &mut PgConnection,
    link: &IntegrationLinkRecord,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<Option<String>, IntegrationStoreError> {
    if let Some(tid) = link.triage_id.as_deref()
        && let Some(archived) = unorchestrated_triage_state(db, &link.project_id, tid).await?
    {
        if archived {
            unarchive_triage(db, &link.project_id, tid, actor, events).await?;
        }
        return Ok(Some(tid.to_owned()));
    }
    if let Some((tid, archived)) =
        find_sibling_plan_triage(db, &link.project_id, &link.provider_id).await?
    {
        if archived {
            unarchive_triage(db, &link.project_id, &tid, actor, events).await?;
        }
        sync_provider_triage(db, &link.project_id, &link.provider_id, &tid).await?;
        return Ok(Some(tid));
    }
    Ok(None)
}

async fn unorchestrated_triage_state(
    db: &mut PgConnection,
    project_id: &str,
    triage_id: &str,
) -> Result<Option<bool>, IntegrationStoreError> {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT t.archived,
                EXISTS (
                    SELECT 1 FROM checklist.triage_orchestrations o
                    WHERE o.project_id = t.project_id AND o.triage_id = t.id
                      AND o.ended_at IS NULL
                ) AS orchestrated
         FROM checklist.triages t
         WHERE t.project_id = $1 AND t.id = $2",
    )
    .bind(project_id)
    .bind(triage_id)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(archived, orchestrated)| (!orchestrated).then_some(archived)))
}

async fn find_sibling_plan_triage(
    db: &mut PgConnection,
    project_id: &str,
    provider_id: &str,
) -> Result<Option<(String, bool)>, IntegrationStoreError> {
    let candidate_ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT triage_id::text
         FROM checklist.integration_links
         WHERE project_id = $1 AND provider_id = $2
           AND removed_at IS NULL AND triage_id IS NOT NULL
         ORDER BY 1",
    )
    .bind(project_id)
    .bind(provider_id)
    .fetch_all(&mut *db)
    .await?;
    for tid in candidate_ids {
        if let Some(archived) = unorchestrated_triage_state(db, project_id, &tid).await? {
            return Ok(Some((tid, archived)));
        }
    }
    Ok(None)
}

async fn unarchive_triage(
    db: &mut PgConnection,
    project_id: &str,
    triage_id: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), IntegrationStoreError> {
    let rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.triages
         SET archived = false, revision = revision + 1, updated_at = statement_timestamp()
         WHERE project_id = $1 AND id = $2
         RETURNING revision::bigint",
    )
    .bind(project_id)
    .bind(triage_id)
    .fetch_one(db)
    .await?;
    events.push(actor.event(
        project_id,
        (triage_id, "group"),
        "group_edited",
        rev,
        json!({}),
    ));
    Ok(())
}

async fn sync_provider_triage(
    db: &mut PgConnection,
    project_id: &str,
    provider_id: &str,
    triage_id: &str,
) -> Result<(), IntegrationStoreError> {
    sqlx::query(
        "UPDATE checklist.integration_links
         SET triage_id = $3, updated_at = clock_timestamp()
         WHERE project_id = $1 AND provider_id = $2 AND removed_at IS NULL",
    )
    .bind(project_id)
    .bind(provider_id)
    .bind(triage_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Resolve or lazily create the `source:<provider>` tag in project taxonomy (§4.2).
pub(crate) async fn resolve_source_tag(
    db: &mut PgConnection,
    project_id: &str,
    provider_id: &str,
) -> Result<String, IntegrationStoreError> {
    let tag_name = format!("source:{provider_id}");
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT id::text FROM checklist.tags
         WHERE project_id = $1 AND NOT retired AND name = $2
         ORDER BY sort_order, id LIMIT 1",
    )
    .bind(project_id)
    .bind(&tag_name)
    .fetch_optional(&mut *db)
    .await?
    {
        return Ok(existing);
    }
    let tag_id = new_id();
    sqlx::query(
        "INSERT INTO checklist.tags (project_id, id, revision, name, color, sort_order, retired)
         VALUES ($1, $2, 1, $3, NULL, 0, false)",
    )
    .bind(project_id)
    .bind(&tag_id)
    .bind(&tag_name)
    .execute(db)
    .await?;
    Ok(tag_id)
}
