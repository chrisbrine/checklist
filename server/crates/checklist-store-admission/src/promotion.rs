//! Durable cutover journal and explicit recovery.

use checklist_store_core::{Error, Primary};
use sqlx::PgConnection;
#[cfg(feature = "difftest-fixture")]
use {
    crate::proof::AdmissionKey,
    checklist_store_core::{Identity, begin_exclusive, check_identity},
    sqlx::PgPool,
    uuid::Uuid,
};

/// Exact prevalidated operator proof of the approved snapshot, immutable
/// import verification and the durable source write/dispatch fence.
#[cfg(feature = "difftest-fixture")]
#[derive(Clone, Copy)]
pub struct CutoverProof {
    pub source_snapshot: [u8; 32],
    pub source_fence: Uuid,
}

/// Confirmation supplied by the trusted recovery controller after it has
/// independently fenced all old issuing paths and reconciled or quarantined
/// uncertain external effects. This is never derived from a client request.
#[cfg(feature = "difftest-fixture")]
pub struct RecoveryFence {
    pub previous: Identity,
}

#[cfg(feature = "difftest-fixture")]
pub async fn promote(primary: &Primary, proof: CutoverProof) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    let changed = sqlx::query!(
        "UPDATE checklist.promotion_boundary
             SET promoted_at = COALESCE(promoted_at, clock_timestamp())
             WHERE source_snapshot_id = $1 AND source_fence_id = $2 AND target_incarnation = $3
               AND EXISTS (SELECT FROM checklist.installation
                           WHERE admission_mode IN ('read_only','writable'))
               AND NOT EXISTS (SELECT FROM checklist.events_default)",
        &proof.source_snapshot[..],
        proof.source_fence,
        primary.identity().incarnation
    )
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::ContinuityUnproved);
    }
    sqlx::query!("UPDATE checklist.installation SET admission_mode = 'writable'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Same-incarnation switches are disabled. Block the old process gate and
/// fence this candidate even if its visible event head appears sufficient.
/// An operator must independently fence the old issuer before recovery.
#[cfg(feature = "difftest-fixture")]
pub async fn reject_unproved_switch(primary: &Primary, candidate: &PgPool) -> Result<(), Error> {
    primary.block();
    let mut tx = begin_exclusive(candidate).await?;
    check_identity(&mut tx, primary.identity(), None).await?;
    fence_database(&mut tx).await?;
    tx.commit().await?;
    Err(Error::ContinuityUnproved)
}

pub async fn fence(primary: &Primary) -> Result<(), Error> {
    primary.block();
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    fence_database(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Rotate explicit recovery authority on a durably fenced candidate. The
/// fresh key is supplied from outside PostgreSQL. Old pending dispatch is
/// suspended, and affected operations remain available as typed status.
#[cfg(feature = "difftest-fixture")]
pub async fn recover_fenced(
    primary: &Primary,
    current_key: &AdmissionKey,
    proof: &RecoveryFence,
    new_incarnation: Uuid,
    fresh_key: &AdmissionKey,
) -> Result<Primary, Error> {
    if proof.previous != primary.identity()
        || new_incarnation == primary.identity().incarnation
        || fresh_key.same_key(current_key)
    {
        return Err(Error::ContinuityUnproved);
    }
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    require_fenced(&mut tx).await?;
    crate::restore_operations(&mut tx).await?;
    sqlx::query!(
        "UPDATE checklist.worker_jobs
             SET state = 'suspended', lease_owner = NULL, lease_until = NULL,
                 last_error_code = 'STORE_RECOVERED'
             WHERE state IN ('ready','leased')"
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "UPDATE checklist.issuer_bindings SET revoked_at = clock_timestamp()
             WHERE revoked_at IS NULL"
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "UPDATE checklist.installation
             SET incarnation = $1, authority_epoch = authority_epoch + 1,
                 event_window_epoch = event_window_epoch + 1",
        new_incarnation
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    primary.block();
    let identity = Identity {
        server_id: primary.identity().server_id,
        incarnation: new_incarnation,
    };
    Ok(primary.with_recovered_identity(identity))
}

/// Allow enrollment setup under recovered authority. Writability is a
/// separate operator decision after setup and all admission paths are ready.
#[cfg(feature = "difftest-fixture")]
pub async fn allow_recovery_enrollment(
    primary: &Primary,
    proof: &RecoveryFence,
) -> Result<(), Error> {
    set_recovery_mode(primary, proof, "fenced", "read_only").await
}

#[cfg(feature = "difftest-fixture")]
pub async fn reopen_recovered(primary: &Primary, proof: &RecoveryFence) -> Result<(), Error> {
    set_recovery_mode(primary, proof, "read_only", "writable").await
}

#[cfg(feature = "difftest-fixture")]
async fn set_recovery_mode(
    primary: &Primary,
    proof: &RecoveryFence,
    from: &str,
    to: &str,
) -> Result<(), Error> {
    if proof.previous.server_id != primary.identity().server_id
        || proof.previous.incarnation == primary.identity().incarnation
        || primary.is_blocked()
    {
        return Err(Error::ContinuityUnproved);
    }
    let (mut tx, installed) = primary.begin_maintenance(None).await?;
    if installed.authority_epoch <= 1 {
        return Err(Error::ContinuityUnproved);
    }
    let changed = sqlx::query!(
        "UPDATE checklist.installation SET admission_mode = $2
             WHERE admission_mode = $1 AND NOT EXISTS (SELECT FROM checklist.events_default)",
        from,
        to
    )
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Fenced);
    }
    tx.commit().await?;
    Ok(())
}

async fn fence_database(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!("UPDATE checklist.installation SET admission_mode = 'fenced'")
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(feature = "difftest-fixture")]
async fn require_fenced(db: &mut PgConnection) -> Result<(), Error> {
    let mode = sqlx::query_scalar!("SELECT admission_mode FROM checklist.installation")
        .fetch_one(db)
        .await?;
    if mode != "fenced" {
        return Err(Error::Fenced);
    }
    Ok(())
}
