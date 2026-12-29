use super::{
    types::{WAL_CHECKPOINT_FORMAT, WalCheckpoint, WalSnapshotConfig},
    verify_primary,
    wal_ledger::{BaseBounds, latest_base, wait_for_wal_seal},
};
use crate::Res;
use checklist_object_operations::StorageError as Error;
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub struct WalPin {
    system_identifier: String,
    timeline: i64,
    event_head: i64,
    authority_epoch: i64,
    ledger_sha256: String,
    base_backup: String,
    base_bounds: BaseBounds,
    end_lsn: String,
    restore_point: Option<String>,
    can_switch_wal: bool,
}

pub struct WalPoint {
    pub checkpoint: WalCheckpoint,
    pub wal_seal_ms: u64,
}

#[derive(sqlx::FromRow)]
struct DbWalState {
    system_identifier: String,
    timeline: i64,
    event_head: i64,
    authority_epoch: i64,
    ledger_sha256: String,
    can_restore_point: bool,
    can_switch_wal: bool,
}

/// Atomically pair a `REPEATABLE READ` snapshot on `db` with a matching WAL
/// restore point / LSN under a sub-millisecond `epic_reference_fence` hold so
/// physical recovery to `end_lsn` matches `event_head`, `authority_epoch`,
/// `ledger_sha256`, and the frozen managed-object inventory 100% exactly even
/// under continuous concurrent writes.
pub async fn pin_consistent_wal_snapshot<'a>(
    primary: &PgPool,
    db: &'a mut PgConnection,
    operation: Uuid,
    incarnation: Uuid,
    cfg: &WalSnapshotConfig,
) -> Res<(Transaction<'a, Postgres>, WalPin)> {
    if has_in_flight_removal(&mut *db).await? {
        return Err(Error::CaptureBlocked);
    }
    let mut fence = primary.begin().await?;
    let fenced = capture_under_fence(&mut fence, db, operation, incarnation).await;
    let _ = fence.rollback().await;
    let (tx, state, in_flight, end_lsn, restore_point) = fenced?;
    if in_flight {
        tx.rollback().await?;
        return Err(Error::CaptureBlocked);
    }
    let base = latest_base(&cfg.state_dir, &state.system_identifier, state.timeline).await?;
    let pin = WalPin {
        system_identifier: state.system_identifier,
        timeline: state.timeline,
        event_head: state.event_head,
        authority_epoch: state.authority_epoch,
        ledger_sha256: state.ledger_sha256,
        base_backup: base.name,
        base_bounds: base.bounds,
        end_lsn,
        restore_point,
        can_switch_wal: state.can_switch_wal,
    };
    Ok((tx, pin))
}

async fn capture_under_fence<'a>(
    fence: &mut Transaction<'_, Postgres>,
    db: &'a mut PgConnection,
    operation: Uuid,
    incarnation: Uuid,
) -> Res<(
    Transaction<'a, Postgres>,
    DbWalState,
    bool,
    String,
    Option<String>,
)> {
    verify_primary(fence, incarnation).await?;
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
        .execute(&mut **fence)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.installation WHERE singleton FOR SHARE")
        .execute(&mut **fence)
        .await?;
    let mut tx = db
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await?;
    verify_primary(&mut tx, incarnation).await?;
    let state: DbWalState = sqlx::query_as(include_str!("wal_state.sql"))
        .fetch_one(&mut *tx)
        .await?;
    let in_flight = has_in_flight_removal(&mut tx).await?;
    let (end_lsn, restore_point) =
        write_wal_marker(fence, operation, state.can_restore_point).await?;
    Ok((tx, state, in_flight, end_lsn, restore_point))
}

async fn has_in_flight_removal(db: &mut PgConnection) -> Res<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.object_removal_intents
                       WHERE state='admitted'
                          OR (release_verified_at IS NOT NULL AND released_at IS NULL))",
    )
    .fetch_one(db)
    .await?)
}

async fn write_wal_marker(
    db: &mut PgConnection,
    operation: Uuid,
    can_restore_point: bool,
) -> Res<(String, Option<String>)> {
    if can_restore_point {
        let name = format!("gen-{operation}");
        let lsn: String = sqlx::query_scalar("SELECT pg_create_restore_point($1)::text")
            .bind(&name)
            .fetch_one(db)
            .await?;
        Ok((lsn, Some(name)))
    } else {
        let lsn: String = sqlx::query_scalar("SELECT pg_current_wal_insert_lsn()::text")
            .fetch_one(db)
            .await?;
        Ok((lsn, None))
    }
}

/// Outside any long transaction: switch WAL if permitted and wait for the WAL
/// sealer ledger to cover `pin.end_lsn`.
pub async fn finish_wal_seal(
    db: &mut PgConnection,
    operation: Uuid,
    incarnation: Uuid,
    cfg: &WalSnapshotConfig,
    pin: WalPin,
) -> Res<WalPoint> {
    if pin.can_switch_wal {
        let _ = sqlx::query("SELECT pg_switch_wal()")
            .execute(&mut *db)
            .await;
    }
    let (wal_segment, wal_sealed_at, wal_seal_ms) = wait_for_wal_seal(
        cfg,
        pin.base_bounds,
        &pin.end_lsn,
        pin.timeline,
        &pin.system_identifier,
    )
    .await?;
    Ok(WalPoint {
        checkpoint: WalCheckpoint {
            format: WAL_CHECKPOINT_FORMAT.into(),
            generation: operation,
            incarnation,
            system_identifier: pin.system_identifier,
            timeline: pin.timeline,
            base_backup: pin.base_backup,
            end_lsn: pin.end_lsn,
            restore_point: pin.restore_point,
            event_head: pin.event_head,
            authority_epoch: Some(pin.authority_epoch),
            ledger_sha256: pin.ledger_sha256,
            object_manifest_digest: None,
            wal_segment,
            wal_sealed_at,
        },
        wal_seal_ms,
    })
}
