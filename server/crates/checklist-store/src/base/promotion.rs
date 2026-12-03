//! Durable cutover journal and explicit recovery.

use super::{Error, Identity, Store, begin_exclusive, check_identity};
use crate::admission::AdmissionKey;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Exact prevalidated operator proof of the approved snapshot, immutable
/// import verification and the durable source write/dispatch fence.
#[derive(Clone, Copy)]
pub struct CutoverProof {
    pub source_snapshot: [u8; 32],
    pub source_fence: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RollbackDecision {
    SourceMayReopen,
    KeepBothFenced,
}

/// Confirmation supplied by the trusted recovery controller after it has
/// independently fenced all old issuing paths and reconciled or quarantined
/// uncertain external effects. This is never derived from a client request.
pub struct RecoveryFence {
    pub previous: Identity,
}

impl Store {
    /// Stage the verified journal while the target is importing. An identical
    /// retry is safe. A second snapshot or source fence requires a fresh import.
    pub async fn stage_cutover(&self, proof: CutoverProof) -> Result<(), Error> {
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, None).await?;
        sqlx::query!(
            "INSERT INTO checklist.promotion_boundary
                (source_snapshot_id, source_fence_id, target_incarnation)
             SELECT $1, $2, $3 FROM checklist.installation WHERE admission_mode = 'importing'
             ON CONFLICT DO NOTHING",
            &proof.source_snapshot[..],
            proof.source_fence,
            self.identity.incarnation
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
            self.identity.incarnation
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

    pub async fn promote(&self, proof: CutoverProof) -> Result<(), Error> {
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, None).await?;
        let changed = sqlx::query!(
            "UPDATE checklist.promotion_boundary
             SET promoted_at = COALESCE(promoted_at, clock_timestamp())
             WHERE source_snapshot_id = $1 AND source_fence_id = $2 AND target_incarnation = $3
               AND EXISTS (SELECT FROM checklist.installation
                           WHERE admission_mode IN ('read_only','writable'))
               AND NOT EXISTS (SELECT FROM checklist.events_default)",
            &proof.source_snapshot[..],
            proof.source_fence,
            self.identity.incarnation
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

    pub async fn fence_for_rollback(&self, proof: CutoverProof) -> Result<RollbackDecision, Error> {
        self.block_primary();
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, None).await?;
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
        .bind(self.identity.incarnation)
        .fetch_one(&mut *tx)
        .await?;
        fence(&mut tx).await?;
        tx.commit().await?;
        if safe {
            Ok(RollbackDecision::SourceMayReopen)
        } else {
            Ok(RollbackDecision::KeepBothFenced)
        }
    }

    /// Same-incarnation switches are disabled. Block the old process gate and
    /// fence this candidate even if its visible event head appears sufficient.
    /// An operator must independently fence the old issuer before recovery.
    pub async fn reject_unproved_switch(&self, candidate: &PgPool) -> Result<(), Error> {
        self.block_primary();
        let mut tx = begin_exclusive(candidate).await?;
        check_identity(&mut tx, self.identity, None).await?;
        fence(&mut tx).await?;
        tx.commit().await?;
        Err(Error::ContinuityUnproved)
    }

    pub async fn fence(&self) -> Result<(), Error> {
        self.block_primary();
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, None).await?;
        fence(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rotate explicit recovery authority on a durably fenced candidate. The
    /// fresh key is supplied from outside PostgreSQL. Old pending dispatch is
    /// suspended, and affected operations remain available as typed status.
    pub async fn recover_fenced(
        &self,
        proof: &RecoveryFence,
        new_incarnation: Uuid,
        fresh_key: AdmissionKey,
    ) -> Result<Self, Error> {
        if proof.previous != self.identity
            || new_incarnation == self.identity.incarnation
            || fresh_key.same_key(&self.admission_key)
        {
            return Err(Error::ContinuityUnproved);
        }
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, None).await?;
        require_fenced(&mut tx).await?;
        crate::admission::restore_operations(&mut tx).await?;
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
        self.block_primary();
        Ok(Self::for_verified_primary(
            self.pool.clone(),
            Identity {
                server_id: self.identity.server_id,
                incarnation: new_incarnation,
            },
            fresh_key,
        ))
    }

    /// Allow enrollment setup under recovered authority. Writability is a
    /// separate operator decision after setup and all admission paths are ready.
    pub async fn allow_recovery_enrollment(&self, proof: &RecoveryFence) -> Result<(), Error> {
        self.set_recovery_mode(proof, "fenced", "read_only").await
    }

    pub async fn reopen_recovered(&self, proof: &RecoveryFence) -> Result<(), Error> {
        self.set_recovery_mode(proof, "read_only", "writable").await
    }

    async fn set_recovery_mode(
        &self,
        proof: &RecoveryFence,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        if proof.previous.server_id != self.identity.server_id
            || proof.previous.incarnation == self.identity.incarnation
            || self.blocked.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(Error::ContinuityUnproved);
        }
        let mut tx = begin_exclusive(&self.pool).await?;
        let installed = check_identity(&mut tx, self.identity, None).await?;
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
}

async fn fence(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!("UPDATE checklist.installation SET admission_mode = 'fenced'")
        .execute(db)
        .await?;
    Ok(())
}

async fn require_fenced(db: &mut PgConnection) -> Result<(), Error> {
    let mode = sqlx::query_scalar!("SELECT admission_mode FROM checklist.installation")
        .fetch_one(db)
        .await?;
    if mode != "fenced" {
        return Err(Error::Fenced);
    }
    Ok(())
}

pub(crate) async fn mark_semantic(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.promotion_boundary SET semantic_write_seen = true
         WHERE promoted_at IS NOT NULL AND NOT semantic_write_seen"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn mark_external(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.promotion_boundary SET external_effect_admitted = true
         WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted"
    )
    .execute(db)
    .await?;
    Ok(())
}
