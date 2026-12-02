use super::{RETENTION_JOB_KIND, generations, success};
use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork},
    identity::VerifiedOwner,
};
use checklist_domain::backup_records::RetentionSettings;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn keep_count(db: &mut PgConnection) -> Result<i32, Error> {
    Ok(
        sqlx::query_scalar("SELECT backup_keep_count FROM checklist.installation WHERE singleton")
            .fetch_one(db)
            .await?,
    )
}

pub(super) async fn status(db: &mut PgConnection) -> Result<Value, Error> {
    let backup_keep_count = keep_count(db).await?;
    let pins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_generations WHERE pinned AND state<>'retired'",
    )
    .fetch_one(&mut *db)
    .await?;
    let (ready, leased): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM checklist.worker_jobs WHERE kind=$1 AND state='ready'),
                EXISTS(SELECT FROM checklist.worker_jobs WHERE kind=$1 AND state='leased')",
    )
    .bind(RETENTION_JOB_KIND)
    .fetch_one(&mut *db)
    .await?;
    let history: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object(
            'status',payload->'status','moved_count',payload->'moved_count','retained_count',payload->'retained_count',
            'error_code',payload->'error_code','posix_errno',payload->'posix_errno',
            'trigger_operation_id',payload->'trigger_operation_id','occurred_at',occurred_at))
         FROM checklist.events
         WHERE kind IN ('backup_pruned','backup_retention_deferred') AND project_id IS NULL
           AND payload->>'origin'='automatic_backup_retention'
         ORDER BY seq DESC LIMIT 20",
    ).fetch_all(db).await?;
    let last = history.first();
    Ok(json!({
        "backup_keep_count":backup_keep_count,"automatic_prune":true,"pin_count":pins,
        "last_result":last,"last_error":last.and_then(|result| result.get("error_code")),
        "moved_count":last.and_then(|result| result.get("moved_count")),
        "retry_due":ready,"prune_pending":leased,"history":history,
    }))
}

pub(super) async fn set(
    db: &mut PgConnection,
    settings: RetentionSettings,
    owner: &VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    super::lock(db).await?;
    let before = keep_count(db).await?;
    let after = settings.backup_keep_count;
    if before != after {
        sqlx::query("UPDATE checklist.installation SET backup_keep_count=$1 WHERE singleton")
            .bind(after)
            .execute(&mut *db)
            .await?;
    }
    if after < before {
        generations::enqueue_retention(db, owner.proof_id()).await?;
    }
    let mut work = success(status(db).await?);
    work.wake_jobs = after < before;
    Ok(work)
}

// A legacy answer can still receive a scoped refusal. It cannot change settings.
pub(super) async fn refuse_answer(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    response: &str,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let has_local_proof: Option<bool> = sqlx::query_scalar(
        "SELECT a.origin='owner_verified' AND p.challenge_id IS NOT NULL
         FROM checklist.request_responses a
         CROSS JOIN checklist.installation i
         LEFT JOIN checklist.owner_proofs p ON p.challenge_id=a.proof_id AND p.project_id=a.project_id
             AND p.action='human_request_answer' AND p.incarnation=i.incarnation
             AND p.signed_envelope->>'server_id'=i.server_id::text
         WHERE a.project_id=$1 AND a.request_id=$2 AND a.id=$3",
    )
    .bind(project)
    .bind(request)
    .bind(response)
    .fetch_optional(db)
    .await?;
    let reason = match has_local_proof {
        Some(false) => "answer_from_other_installation",
        Some(true) => "owner_settings_required",
        None => "response_not_on_request",
    };
    Ok(TransactionWork::new(CommandOutcome::Complete(
        Terminal::Failure {
            code: "BACKUP_RETENTION_ANSWER_REFUSED".into(),
            body: Some(ReceiptBody::Inline(json!({
                "message":"Backup retention is set in owner Settings.",
                "details":{"reason":reason},
            }))),
        },
    )))
}
