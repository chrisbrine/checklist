use crate::{Res, unproved};
use checklist_object_operations::StorageError as Error;
use sqlx::{Postgres, Transaction};

pub struct DeltaFreeze {
    pub parent_backup_id: Option<String>,
    pub parent_proof_order: Option<i64>,
    pub objects: i64,
    pub logical_bytes: i64,
    pub projects: Vec<String>,
    pub pinned_unsealed: u64,
    pub presealed_added: u64,
    pub removed: u64,
    pub relocated: u64,
}

/// Freeze the incremental delta set for `backup_id` inside the caller's
/// snapshot transaction: pin ONLY unsealed live objects in
/// `backup_capture_locators` and record delta rows ONLY.
pub async fn freeze_incremental(
    tx: &mut Transaction<'_, Postgres>,
    backup_id: &str,
    managed_bucket: &str,
    max_objects: i64,
) -> Res<DeltaFreeze> {
    let (objects, logical_bytes, projects) =
        snapshot_bounds(tx, managed_bucket, max_objects).await?;
    ensure_no_retiring_live_objects(tx).await?;
    let parent: Option<(String, i64)> = sqlx::query_as(include_str!("latest_parent.sql"))
        .fetch_optional(&mut **tx)
        .await?;
    let (parent_backup_id, parent_proof_order) = match parent {
        Some((id, order)) => (Some(id), Some(order)),
        None => (None, None),
    };
    let pinned_unsealed = sqlx::query(include_str!("pin_unsealed.sql"))
        .bind(backup_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let presealed_added = adopt_presealed(tx, backup_id, parent_proof_order).await?;
    let (removed, relocated) = record_parent_deltas(tx, backup_id, parent_proof_order).await?;
    sqlx::query(
        "UPDATE checklist.backup_generations
         SET storage_format = 'incremental_v2', parent_backup_id = $2
         WHERE id = $1 AND state = 'capturing'",
    )
    .bind(backup_id)
    .bind(&parent_backup_id)
    .execute(&mut **tx)
    .await?;
    Ok(DeltaFreeze {
        parent_backup_id,
        parent_proof_order,
        objects,
        logical_bytes,
        projects,
        pinned_unsealed,
        presealed_added,
        removed,
        relocated,
    })
}

async fn adopt_presealed(
    tx: &mut Transaction<'_, Postgres>,
    backup_id: &str,
    parent_proof_order: Option<i64>,
) -> Res<u64> {
    let added = sqlx::query(include_str!("adopt_presealed.sql"))
        .bind(backup_id)
        .bind(parent_proof_order)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if added > 0 {
        sqlx::query(include_str!("adopt_presealed_objects.sql"))
            .bind(backup_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(added)
}

async fn record_parent_deltas(
    tx: &mut Transaction<'_, Postgres>,
    backup_id: &str,
    parent_proof_order: Option<i64>,
) -> Res<(u64, u64)> {
    let Some(order) = parent_proof_order else {
        return Ok((0, 0));
    };
    let rem = sqlx::query(include_str!("record_removed.sql"))
        .bind(backup_id)
        .bind(order)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let rel = sqlx::query(include_str!("record_relocated.sql"))
        .bind(backup_id)
        .bind(order)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok((rem, rel))
}

async fn snapshot_bounds(
    tx: &mut Transaction<'_, Postgres>,
    managed_bucket: &str,
    max_objects: i64,
) -> Res<(i64, i64, Vec<String>)> {
    let (objects, logical_bytes, invalid): (i64, i64, bool) =
        sqlx::query_as(include_str!("snapshot_bounds.sql"))
            .bind(managed_bucket)
            .bind(max_objects + 1)
            .fetch_one(&mut **tx)
            .await?;
    if objects > max_objects {
        return Err(Error::CaptureObjectCapacity);
    }
    if invalid {
        return Err(Error::Unproved);
    }
    let projects: Vec<String> =
        sqlx::query_scalar("SELECT id::text FROM checklist.projects ORDER BY id LIMIT 4097")
            .fetch_all(&mut **tx)
            .await?;
    if projects.len() > 4096
        || serde_json::to_vec(&projects).map_err(unproved)?.len() > 64 * 1024
    {
        return Err(Error::Unproved);
    }
    Ok((objects, logical_bytes, projects))
}

async fn ensure_no_retiring_live_objects(tx: &mut Transaction<'_, Postgres>) -> Res<()> {
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM checklist.objects o
             JOIN checklist.backup_sealed_objects s
               ON s.object_id = o.id AND s.sha256 = o.sha256
             WHERE o.bucket_role = 'managed'
               AND o.state IN ('available', 'trashed')
               AND s.retiring_by_backup_id IS NOT NULL
         )",
    )
    .fetch_one(&mut **tx)
    .await?;
    if blocked {
        return Err(Error::Busy);
    }
    Ok(())
}
