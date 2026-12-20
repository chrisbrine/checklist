//! Receipt projections that read removal fences and storage jobs, moved from
//! `checklist-store-identity-service` (CL-787). The caller authenticates the receipt first.

use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn lock_receipt_removal(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<(), Error> {
    sqlx::query_scalar::<_, i64>("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
        .fetch_one(&mut *db)
        .await?;
    if let Some(project) = project {
        sqlx::query_scalar::<_, i64>(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_one(db)
        .await?;
    }
    Ok(())
}

pub async fn deletion_wait(
    db: &mut PgConnection,
    operation: Uuid,
    project: &str,
) -> Result<Option<&'static str>, Error> {
    let (import, head): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$2 AND cause='media_round_delete'
             AND state IN ('preparing','deleting') AND summary->>'operation'=$1::uuid::text AND summary->>'phase'='recovery'),
           EXISTS(SELECT FROM checklist.operations h JOIN checklist.operations o ON o.id=$1
             WHERE h.project_id=$2 AND h.method='media_round_delete' AND h.state IN ('queued','running')
             AND (h.created_at,h.id)<(o.created_at,o.id))",
    ).bind(operation).bind(project).fetch_one(db).await?;
    Ok(if import {
        Some("media_import_recovery")
    } else if head {
        Some("media_deletion_project_head")
    } else {
        None
    })
}

pub async fn project_purge_receipt(
    db: &mut PgConnection,
    project: &str,
    data: &mut Value,
) -> Result<(), Error> {
    let Some(id) = data["byte_deletion_receipt_id"].as_str() else {
        return Ok(());
    };
    let task = data["task"]["id"].as_str().ok_or(Error::Conflict)?;
    let current: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'state',state,'cause',cause,'revision',revision,
              'project_id',project_id,'task_id',task_id,'not_before',details->'not_before',
              'selected_logical_original_bytes',selected_bytes,'retained_bytes',retained_bytes,
              'cleared_bytes',cleared_bytes,'summary',summary)
          FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2 AND task_id=$3 AND cause='task_purge'",
    ).bind(project).bind(id).bind(task).fetch_optional(db).await?.ok_or(Error::ResultExpired)?;
    data["managed_bytes_action"] = json!(if matches!(
        current["state"].as_str(),
        Some("queued" | "running")
    ) {
        "pending"
    } else {
        "completed"
    });
    data["byte_deletion"] = current;
    Ok(())
}
