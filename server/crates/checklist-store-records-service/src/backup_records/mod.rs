//! Backup records and operator-worker boundaries. Object I/O belongs to 4B.

pub mod consent;
mod restore;

pub use checklist_store_records::backup_records::reconcile_captured_backup_operations;
pub use checklist_store_records::backup_records::validation::{prune_args, restore_args, validate};
pub use checklist_store_records::backup_records::{
    PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedBackup, admit_prune,
    complete_prune_member, finish_retirement, lock, next_prune_member, prune_preview,
    require_worker_storage_policy, retiring, scan_prune_preview, stage_prune, stage_prune_batch,
};
use checklist_store_records::backup_records::{
    attention, generations,
    validation::{decode, flag, id},
};
pub use restore::{
    PreviewProject, PreviewSummary, RestoreResult, RestoreSelection, UnavailableContent,
    VerifiedRestore, begin_restore, finish_restore, release_restore_hold, verify_isolated_restore,
};

use checklist_domain::backup_records::Method;
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn worker_command(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    method: Method,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if method == Method::ApplyAnswer {
        return consent::refuse_answer(
            db,
            project,
            id(args, "request_id")?,
            id(args, "response_id")?,
        )
        .await;
    }
    require_worker_storage_policy(db, project).await?;
    Ok(queue(method, args, None))
}

pub async fn owner_command(
    db: &mut PgConnection,
    method: Method,
    args: &Value,
    proof: Uuid,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    match method {
        Method::RetentionSet => consent::set(db, decode(args)?, proof).await,
        Method::Pin => Ok(success(
            generations::pin(
                db,
                id(args, "backup_id")?,
                flag(args, "pinned")?,
                flag(args, "retire_upgrade_protection")?,
            )
            .await?,
        )),
        Method::RestoreCreate | Method::RestorePreview => {
            if let Err(refusal) =
                restore::preflight_source(db, &restore_args(method, args)?).await?
            {
                return Ok(TransactionWork::new(CommandOutcome::Complete(refusal)));
            }
            Ok(queue(method, args, Some(proof)))
        }
        _ => Ok(queue(method, args, Some(proof))),
    }
}

fn queue(method: Method, args: &Value, proof: Option<Uuid>) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({
            "method":method.name(),"args":args,"owner_proof_id":proof,
        })),
    })
}

fn success(data: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

fn terminal_success(data: Value) -> TransactionWork<Terminal> {
    TransactionWork::new(Terminal::Success(ReceiptBody::Inline(data)))
}

/// Bind the verified generation, receipt, and protection atomically.
pub async fn publish_verified_backup(
    db: &mut PgConnection,
    operation_id: Uuid,
    verified: VerifiedBackup,
) -> Result<TransactionWork<Terminal>, Error> {
    let (body, event) = checklist_store_records::backup_records::publish_verified_backup(
        db,
        operation_id,
        verified,
    )
    .await?;
    let mut work = terminal_success(body);
    work.events.push(event);
    work.events.push(attention::changed());
    work.protected_refcount = 1;
    work.wake_jobs = true;
    Ok(work)
}

use checklist_store_records::backup_records::event;

pub async fn dismiss_attention(
    db: &mut PgConnection,
    failure: &str,
    principal: &str,
    proof: Uuid,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if !attention::dismiss(db, failure, proof).await? {
        return Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: "BACKUP_ATTENTION_CHANGED".into(),
                body: None,
            },
        )));
    }
    let mut result = success(json!({"failure_id":failure,"dismissed":true}));
    result.events.push(event(
        None,
        None,
        principal,
        "backup_attention_dismissed",
        Some(proof),
        json!({"failure_id":failure}),
    ));
    result.events.push(attention::changed());
    Ok(result)
}

mod access;
pub use access::owner_read;

mod authenticated;
pub use authenticated::BackupRecords;
