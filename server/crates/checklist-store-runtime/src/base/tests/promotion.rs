//! Protected administrative operations used only by disposable store fixtures.
use crate::base::{CutoverProof, Store};
use checklist_store_core::{Error, Primary};
use sqlx::PgConnection;

impl Store {
    pub(crate) async fn promote(&self, proof: CutoverProof) -> Result<(), Error> {
        checklist_store_admission::promotion::promote(&self.primary, proof).await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RollbackDecision {
    SourceMayReopen,
    KeepBothFenced,
}

/// Stage the verified journal while the target is importing. An identical
/// retry is safe. A second snapshot or source fence requires a fresh import.
pub(super) async fn stage_cutover(primary: &Primary, proof: CutoverProof) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    sqlx::query!(
        "INSERT INTO checklist.promotion_boundary
                (source_snapshot_id, source_fence_id, target_incarnation)
             SELECT $1, $2, $3 FROM checklist.installation WHERE admission_mode = 'importing'
             ON CONFLICT DO NOTHING",
        &proof.source_snapshot[..],
        proof.source_fence,
        primary.identity().incarnation
    )
    .execute(&mut *tx)
    .await?;
    let matched = sqlx::query_scalar!(
        r#"SELECT EXISTS (
                   SELECT FROM checklist.promotion_boundary
                   WHERE source_snapshot_id = $1 AND source_fence_id = $2
                     AND target_incarnation = $3 AND promoted_at IS NULL
               ) AS "matched!""#,
        &proof.source_snapshot[..],
        proof.source_fence,
        primary.identity().incarnation
    )
    .fetch_one(&mut *tx)
    .await?;
    if !matched {
        return Err(Error::ContinuityUnproved);
    }
    sqlx::query!(
        "UPDATE checklist.installation SET admission_mode = 'read_only'
             WHERE admission_mode = 'importing'"
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn fence_for_rollback(
    primary: &Primary,
    proof: CutoverProof,
) -> Result<RollbackDecision, Error> {
    primary.block();
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    let safe: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                   SELECT FROM checklist.promotion_boundary
                   WHERE source_snapshot_id = $1 AND source_fence_id = $2 AND target_incarnation = $3
                     AND NOT semantic_write_seen AND NOT external_effect_admitted
               ) AND NOT EXISTS (
                   SELECT FROM checklist.delivery_effect_attempts WHERE outcome = 'unknown'
               ) AND NOT EXISTS (
                   SELECT FROM checklist.deliveries WHERE state='quarantined' AND external_outcome='unknown'
               )",
        )
        .bind(&proof.source_snapshot[..])
        .bind(proof.source_fence)
        .bind(primary.identity().incarnation)
        .fetch_one(&mut *tx)
        .await?;
    fence_database(&mut tx).await?;
    tx.commit().await?;
    if safe {
        Ok(RollbackDecision::SourceMayReopen)
    } else {
        Ok(RollbackDecision::KeepBothFenced)
    }
}

async fn fence_database(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!("UPDATE checklist.installation SET admission_mode = 'fenced'")
        .execute(db)
        .await?;
    Ok(())
}
