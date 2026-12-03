use super::{PruneError, Retirement, Selection, lock, scan_prune_preview, stage_prune};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Persist the original reviewed selection before any private byte effect.
pub async fn stage_prune_batch(
    db: &mut PgConnection,
    batch: Uuid,
    selection: Selection,
    reviewed: Option<Digest>,
) -> Result<(), PruneError> {
    lock(db).await?;
    let key = batch_key(batch);
    let staged: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.internal_receipts
                       WHERE id=$1 AND family='backup_prune_batch')",
    )
    .bind(&key)
    .fetch_one(&mut *db)
    .await?;
    if staged {
        return Ok(());
    }
    let summary = scan_prune_preview(db, selection, async |_, _| Ok(())).await?;
    let digest: Digest =
        serde_json::from_value(summary["preview_sha256"].clone()).map_err(|_| Error::Conflict)?;
    let mut ordinal = 0_i64;
    stage_prune(db, selection, reviewed.unwrap_or(digest), async |db, member| {
        let member_key = format!("{key}:{ordinal:012}");
        sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,family,subject_id,revision,state,created_at,details)
             VALUES($1,'backup_prune_member',$2,1,'pending',clock_timestamp(),
                    jsonb_build_object('batch',$3::uuid,'ordinal',$4::bigint))",
        )
        .bind(member_key)
        .bind(member.backup_id)
        .bind(batch)
        .bind(ordinal)
        .execute(db)
        .await?;
        ordinal += 1;
        Ok(())
    }).await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,state,created_at,details)
         VALUES($1,'backup_prune_batch',1,'staged',clock_timestamp(),$2)",
    )
    .bind(key)
    .bind(json!({
        "retained_count":summary["retained_count"],
        "moved_count":ordinal,
        "physical_space_freed":null,
        "status":"complete",
    }))
    .execute(db)
    .await?;
    Ok(())
}

pub async fn next_prune_member(
    db: &mut PgConnection,
    batch: Uuid,
) -> Result<Result<Value, Retirement>, Error> {
    let key = batch_key(batch);
    let pending: Option<String> = sqlx::query_scalar(
        "SELECT subject_id::text FROM checklist.internal_receipts
         WHERE id > $1 AND id < $1 || ';' AND family='backup_prune_member' AND state='pending'
           AND details->>'batch'=$2::uuid::text ORDER BY id LIMIT 1",
    )
    .bind(&key)
    .bind(batch)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(pending) = pending {
        return Ok(Err(super::retiring(db, &pending)
            .await?
            .ok_or(Error::RetentionUnproved)?));
    }
    let result = sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.internal_receipts
         WHERE id=$1 AND family='backup_prune_batch' AND state='staged'",
    )
    .bind(key)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(Ok(result))
}

/// Share the exact transaction with the verified generation tombstone.
pub async fn complete_prune_member(
    db: &mut PgConnection,
    batch: Uuid,
    generation: Uuid,
) -> Result<(), Error> {
    let key = batch_key(batch);
    let completed = sqlx::query(
        "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1
         WHERE id>$1 AND id<$1 || ';' AND family='backup_prune_member' AND state='pending'
           AND subject_id=$2::uuid::text AND details->>'batch'=$3::uuid::text",
    )
    .bind(key)
    .bind(generation)
    .bind(batch)
    .execute(db)
    .await?;
    if completed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn batch_key(batch: Uuid) -> String {
    format!("backup-prune:{batch}")
}
