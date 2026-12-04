use crate::importer::{Digest, Error, Importer, Result, canonical, digest, digest_text};
use sqlx::PgConnection;
use uuid::Uuid;

fn verification_binding(
    projected: &[u8],
    namespace: Uuid,
    run: Uuid,
    build: Digest,
) -> Result<Digest> {
    if run.is_nil() || build == [0; 32] || projected.len() != 32 {
        return Err(Error::Unproved("verification run or build identity"));
    }
    Ok(digest(&canonical(&(
        "checklist-move-verification-binding-v1",
        projected,
        digest(namespace.as_bytes()),
        run,
        build,
    ))?))
}

const RUN_ID: &str = "move-independent-verification";

impl Importer {
    /// Invalidate an older verification before rereading a read-only import.
    /// An independent signature and the owner's approval are still required.
    pub async fn begin_verification(&self, build: Digest) -> Result<(Uuid, Digest)> {
        let run = Uuid::new_v4();
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        if mode != "read_only" {
            return Err(Error::Fenced);
        }
        let (projected, namespace): (Vec<u8>, Uuid) = sqlx::query_as(
            "SELECT projected_digest::bytea,namespace_token FROM checklist.move_import
             WHERE approved_evidence IS NULL AND namespace_verified FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        let binding = verification_binding(&projected, namespace, run, build)?;
        let changed = sqlx::query(
            "INSERT INTO checklist.internal_receipts (id,family,revision,details)
             VALUES ($1,'move_verification',1,$2)
             ON CONFLICT (id) DO UPDATE SET details=EXCLUDED.details
             WHERE internal_receipts.family=EXCLUDED.family",
        )
        .bind(RUN_ID)
        .bind(serde_json::json!({"run_id":run,"verifier_build":crate::importer::hex(&build)}))
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict("verification identity marker"));
        }
        self.fence.recheck()?;
        tx.commit().await?;
        Ok((run, binding))
    }
}

pub(super) struct VerificationTarget {
    pub(super) binding: Digest,
    pub(super) approved: Option<Vec<u8>>,
}

pub(super) async fn verification_target(db: &mut PgConnection) -> Result<VerificationTarget> {
    let (projected, approved, namespace): (Vec<u8>, Option<Vec<u8>>, Uuid) = sqlx::query_as(
        "SELECT projected_digest::bytea,approved_evidence::bytea,namespace_token
         FROM checklist.move_import WHERE namespace_verified FOR UPDATE",
    )
    .fetch_one(&mut *db)
    .await?;
    let (run, build): (Uuid, String) = sqlx::query_as(
        "SELECT (details->>'run_id')::uuid,details->>'verifier_build'
         FROM checklist.internal_receipts WHERE id=$1 AND family='move_verification'
           AND details ? 'verifier_build' FOR UPDATE",
    )
    .bind(RUN_ID)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("current independent verification run"))?;
    Ok(VerificationTarget {
        binding: verification_binding(&projected, namespace, run, digest_text(&build)?)?,
        approved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_binding_changes_with_run_namespace_build_and_projection() {
        let namespace = Uuid::new_v4();
        let run = Uuid::new_v4();
        let basis = verification_binding(&[1; 32], namespace, run, [2; 32]).unwrap();
        for other in [
            verification_binding(&[3; 32], namespace, run, [2; 32]),
            verification_binding(&[1; 32], Uuid::new_v4(), run, [2; 32]),
            verification_binding(&[1; 32], namespace, Uuid::new_v4(), [2; 32]),
            verification_binding(&[1; 32], namespace, run, [3; 32]),
        ] {
            assert_ne!(other.unwrap(), basis);
        }
        assert!(verification_binding(&[1; 32], namespace, Uuid::nil(), [2; 32]).is_err());
    }
}
