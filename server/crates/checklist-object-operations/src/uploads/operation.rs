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
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        operation: CommitOperation,
        proof_digest: &str,
    ) -> Result<Option<Commit>, Error> {
        let Some(pending) = pending(db, project, issuer, operation).await? else {
            return Ok(None);
        };
        if proof_digest != pending.proof_digest {
            return Err(Error::AdmissionRequired);
        }
        // Each drive stamps its start on the unleased job. Reclaim (CL-625) settles an
        // operation whose last drive started longer ago than any copy takes.
        sqlx::query(
            "WITH drive AS (
                 UPDATE checklist.worker_jobs SET available_at=clock_timestamp()
                 WHERE kind='operation' AND dedupe_key=$1::text AND target_id=$1::text
                     AND state='ready')
             UPDATE checklist.operations SET state='running',revision=revision+1,started_at=clock_timestamp()
             WHERE id=$1 AND state='queued'",
        )
        .bind(operation.id)
        .execute(&mut *db)
        .await?;
        match self
            .claim_commit(db, project, issuer, operation.upload, operation.command)
            .await
        {
            Ok(_) => {}
            Err(Error::InFlight) => return Ok(None),
            Err(error @ (Error::Conflict | Error::Missing | Error::Unavailable)) => {
                complete(db, &pending.principal, operation, Err(error)).await?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        self.prepare_commit(db, project, issuer, operation.upload, operation.command)
            .await
            .map(Some)
    }

    pub async fn finish_commit_operation(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        operation: CommitOperation,
        copied: CopyResult<'_>,
    ) -> Result<(), Error> {
        if !copied.matches(operation.upload, operation.command) {
            return Err(Error::Conflict);
        }
        let Some(pending) = pending(db, project, issuer, operation).await? else {
            return Ok(());
        };
        if !pending.running {
            return Ok(());
        }
        let outcome = match self.finish_commit(db, project, issuer, copied).await {
            Ok(CommitOutcome::Published(upload)) => {
                Ok(published_result(db, project, &upload, &pending).await?)
            }
            Ok(CommitOutcome::Rejected(reason)) => Err(reason.error()),
            Err(error) => return Err(error),
        };
        complete(db, &pending.principal, operation, outcome).await
    }
}

struct PendingOperation {
    principal: String,
    proof_digest: String,
    running: bool,
    attachment_add: bool,
    description: Option<String>,
}

async fn pending(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    operation: CommitOperation,
) -> Result<Option<PendingOperation>, Error> {
    lock_commit_scope(db, project).await?;
    let current = issuer.lock(db, project).await?;
    let pending = sqlx::query_as::<_, (String, bool, bool, Option<String>)>(
        "SELECT o.intent->>'proof_digest',o.state='running',c.method='attachment_add',o.intent->>'description'
         FROM checklist.commands c
         JOIN checklist.operations o USING(principal,command_id)
         JOIN checklist.internal_receipts a ON a.id='operation-authority:' || o.id::text
         JOIN checklist.project_removal_fences f ON f.project_id=o.project_id
         JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
             AND j.dedupe_key=j.target_id AND j.project_id=o.project_id
         WHERE o.id=$1 AND c.command_id=$2 AND c.principal=$3
           AND (c.method='upload_commit' OR (c.method='attachment_add' AND $12='attachment_add'))
           AND o.method=c.method
           AND c.project_id=$4 AND o.project_id=c.project_id
           AND c.receipt_kind='command' AND c.state='accepted'
           AND o.state IN ('queued','running') AND o.incarnation=$5 AND c.incarnation=o.incarnation
           AND o.intent_digest=c.digest AND o.intent->>'upload_id'=$6
           AND o.intent ? 'proof_digest' AND j.state IN ('ready','suspended')
           AND o.grant_generation=$7 AND o.captured_removal_epoch=f.epoch AND o.removal_scope='project'
           AND a.family='operation_authority' AND a.subject_id=o.id::text AND a.project_id=o.project_id
           AND a.details->'removes_content'='false'::jsonb
           AND a.details->'identity'=jsonb_build_object('issuer',$8::text,'generation',$9::bigint,
               'authority_epoch',$10::bigint,'kind',$11::text)
         FOR UPDATE OF c,o,j",
    )
    .bind(operation.id)
    .bind(operation.command.to_string())
    .bind(&current.principal)
    .bind(project)
    .bind(current.incarnation)
    .bind(operation.upload.to_string())
    .bind(current.grant_generation)
    .bind(issuer.id)
    .bind(current.issuer_generation)
    .bind(current.epoch)
    .bind(if issuer.owner { "owner_device" } else { "agent_session" })
    .bind(issuer.capability)
    .fetch_optional(db)
    .await?;
    Ok(pending.map(
        |(proof_digest, running, attachment_add, description)| PendingOperation {
            principal: current.principal,
            proof_digest,
            running,
            attachment_add,
            description,
        },
    ))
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
    let attachment = sqlx::query_scalar(
        "UPDATE checklist.attachments SET details=details||
            jsonb_build_object('description',COALESCE($3::text,''))
         WHERE project_id=$1 AND id=$2 AND mode='managed' AND availability='available'
         RETURNING jsonb_build_object(
             'id',id,'project_id',project_id,'task_id',task_id,'artifact_id',artifact_id,
             'name',name,'description',details->>'description','mode',mode,'availability',availability,
             'size',size,'sha256',encode(sha256,'hex'),'revision',revision,'keep_original',keep_original,
             'unlinked',unlinked,'author',details->>'author','origin',details->>'origin',
             'created_at',created_at,'object_version',$4::bigint,'object_id',$5::uuid)",
    )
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
            sqlx::query(
                "INSERT INTO checklist.commands
                    (principal,command_id,project_id,method,digest,incarnation,state,receipt_kind,
                     admitted_at,terminal_at,replay_until,outcome_code)
                 SELECT principal,$3,project_id,method,digest,incarnation,'failed','operation_error',
                        statement_timestamp(),statement_timestamp(),statement_timestamp()+interval '30 days',$4
                 FROM checklist.commands WHERE principal=$1 AND command_id=$2",
            )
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
