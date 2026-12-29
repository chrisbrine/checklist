use super::{Commit, CommitOutcome, CopyResult, Upload};
use crate::versions::{Error, Issuer, Objects, hash_text};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The request drives only the already admitted upload operation returned by
/// command admission. The upload's one-shot dispatch fences repeat drivers.
#[derive(Clone, Copy)]
pub struct CommitOperation {
    pub id: Uuid,
    pub command: Uuid,
    pub upload: Uuid,
}

/// Persist a one-way comparison value only after 2B verified the original proof.
/// The verifier cannot authorize a request in place of the proof.
pub fn commit_proof_digest(proof: &str) -> Option<String> {
    (proof.len() <= 512 && proof.is_ascii())
        .then(|| hash_text(digest(&SHA256, proof.as_bytes()).as_ref()))
}

/// Hold the same project removal fence as admission before locking authority or receipts.
pub async fn lock_commit_scope(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    let admitted: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared(4849322660381414401)")
            .fetch_one(&mut *db)
            .await?;
    if !admitted {
        return Err(Error::Forbidden);
    }
    sqlx::query_scalar::<_, i64>(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE",
    )
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Missing)?;
    Ok(())
}

impl Objects {
    pub async fn start_commit_operation(
        &self, db: &mut PgConnection, project: &str, issuer: &Issuer<'_>,
        operation: CommitOperation, proof_digest: &str,
    ) -> Result<Option<Commit>, Error> {
        let Some(pending) = pending(db, project, issuer, operation).await? else { return Ok(None); };
        let resumed = authorize_start(db, operation.id, &pending, proof_digest).await?;
        sqlx::query(
            "UPDATE checklist.operations SET state='running',revision=revision+1,started_at=clock_timestamp()
             WHERE id=$1 AND state='queued'",
        )
        .bind(operation.id).execute(&mut *db).await?;
        match self.claim_commit(db, project, issuer, operation.upload, operation.command).await {
            Ok(_) => {}
            Err(Error::InFlight) => return Ok(None),
            Err(error @ (Error::Conflict | Error::Missing | Error::Unavailable)) => {
                complete(db, &pending.principal, operation, Err(error)).await?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        sync_resumed_generation(db, resumed, operation, pending.issuer_generation).await?;
        self.prepare_commit(db, project, issuer, operation.upload, operation.command).await.map(Some)
    }

    pub async fn finish_commit_operation(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        operation: CommitOperation,
        copied: CopyResult<'_>,
    ) -> Result<Option<Upload>, Error> {
        if !copied.matches(operation.upload, operation.command) {
            return Err(Error::Conflict);
        }
        let Some(pending) = pending(db, project, issuer, operation).await? else {
            return Ok(None);
        };
        if !pending.running {
            return Ok(None);
        }
        let (published, outcome) = match self.finish_commit(db, project, issuer, copied).await {
            Ok(CommitOutcome::Published(upload)) => {
                let data = published_result(db, project, &upload, &pending).await?;
                (Some(upload), Ok(data))
            }
            Ok(CommitOutcome::Rejected(reason)) => (None, Err(reason.error())),
            Err(error) => return Err(error),
        };
        complete(db, &pending.principal, operation, outcome).await?;
        Ok(published)
    }
}

struct PendingOperation {
    principal: String, issuer_generation: i64, proof_digest: String,
    running: bool, attachment_add: bool, description: Option<String>,
}

async fn authorize_start(
    db: &mut PgConnection, op_id: Uuid, pending: &PendingOperation, proof_digest: &str,
) -> Result<bool, Error> {
    if proof_digest.is_empty() && pending.attachment_add {
        let readmitted: Option<bool> = sqlx::query_scalar(
            "SELECT (o.revision >= 3 AND COALESCE((a.details->>'proofless_readmit')::boolean, false))
             FROM checklist.operations o JOIN checklist.internal_receipts a ON a.id=$2
             WHERE o.id=$1 AND a.family='operation_authority' AND a.subject_id=$3",
        )
        .bind(op_id).bind(format!("operation-authority:{op_id}")).bind(op_id.to_string())
        .fetch_optional(db).await?;
        if readmitted == Some(true) { return Ok(true); }
    }
    if proof_digest != pending.proof_digest { return Err(Error::AdmissionRequired); }
    Ok(false)
}

async fn sync_resumed_generation(
    db: &mut PgConnection, resumed: bool, op: CommitOperation, generation: i64,
) -> Result<(), Error> {
    if !resumed { return Ok(()); }
    sqlx::query("UPDATE checklist.uploads SET issuer_generation=$2 WHERE id=$1 AND commit_command_id=$3 AND issuer_generation<$2")
        .bind(op.upload).bind(generation).bind(op.command).execute(db).await?;
    Ok(())
}

async fn pending(
    db: &mut PgConnection, project: &str, issuer: &Issuer<'_>, operation: CommitOperation,
) -> Result<Option<PendingOperation>, Error> {
    lock_commit_scope(db, project).await?;
    let current = issuer.lock(db, project).await?;
    let issuer_kind: String = if issuer.owner {
        sqlx::query_scalar("SELECT kind FROM checklist.issuer_bindings WHERE id=$1")
            .bind(issuer.id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Forbidden)?
    } else {
        "agent_session".to_owned()
    };
    let pending = sqlx::query_as::<_, (String, bool, bool, Option<String>)>(include_str!("pending_commit.sql"))
        .bind(operation.id).bind(operation.command.to_string()).bind(&current.principal).bind(project)
        .bind(current.incarnation).bind(operation.upload.to_string()).bind(current.grant_generation)
        .bind(issuer.id).bind(current.issuer_generation).bind(current.epoch)
        .bind(issuer_kind).bind(issuer.capability)
        .fetch_optional(db).await?;
    Ok(pending.map(|(proof_digest, running, attachment_add, description)| PendingOperation {
        principal: current.principal, issuer_generation: current.issuer_generation,
        proof_digest, running, attachment_add, description,
    }))
}

async fn complete(
    db: &mut PgConnection,
    principal: &str,
    operation: CommitOperation,
    outcome: Result<Value, Error>,
) -> Result<(), Error> {
    let (state, error_slot) = complete_receipt(db, principal, operation.command, outcome).await?;
    sqlx::query(
        "UPDATE checklist.operations
         SET state=$2,error_command_id=COALESCE($3,error_command_id),revision=revision+1,terminal_at=statement_timestamp(),
             recoverable=false,outcome_unknown=false
         WHERE id=$1",
    )
    .bind(operation.id)
    .bind(state)
    .bind(error_slot)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET state='complete',lease_owner=NULL,lease_until=NULL
         WHERE kind='operation' AND target_id=$1 AND state IN ('ready','suspended')",
    )
    .bind(operation.id.to_string())
    .execute(db)
    .await?;
    Ok(())
}

async fn published_result(
    db: &mut PgConnection,
    project: &str,
    upload: &Upload,
    pending: &PendingOperation,
) -> Result<Value, Error> {
    if !pending.attachment_add {
        return Ok(json!(upload));
    }
    let attachment = sqlx::query_scalar(include_str!("published_attachment.sql"))
    .bind(project)
    .bind(upload.object_series_id.to_string())
    .bind(pending.description.as_deref())
    .bind(upload.object_version)
    .bind(upload.object_id)
    .fetch_one(db)
    .await?;
    Ok(attachment)
}

async fn complete_receipt(
    db: &mut PgConnection,
    principal: &str,
    command: Uuid,
    outcome: Result<Value, Error>,
) -> Result<(&'static str, Option<String>), Error> {
    Ok(match outcome {
        Ok(data) => {
            sqlx::query(
                "UPDATE checklist.commands
                 SET state='succeeded',semantic_committed=true,result=$3,terminal_at=statement_timestamp(),
                     replay_until=statement_timestamp()+interval '30 days'
                 WHERE principal=$1 AND command_id=$2",
            )
            .bind(principal)
            .bind(command.to_string())
            .bind(data)
            .execute(&mut *db)
            .await?;
            sqlx::query(
                "UPDATE checklist.promotion_boundary SET semantic_write_seen=true
                 WHERE promoted_at IS NOT NULL AND NOT semantic_write_seen",
            )
            .execute(&mut *db)
            .await?;
            ("succeeded", None)
        }
        Err(error) => {
            let slot = Uuid::new_v4().to_string();
            sqlx::query(include_str!("complete_command_error.sql"))
            .bind(principal)
            .bind(command.to_string())
            .bind(&slot)
            .bind(error.code())
            .execute(&mut *db)
            .await?;
            ("failed", Some(slot))
        }
    })
}
