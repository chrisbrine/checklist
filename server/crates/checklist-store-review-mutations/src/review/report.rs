use super::{Prepared, Review, actor, command_tasks, evidence, lock_ticket, report_input, targets};
use checklist_store_admission::TransactionWork;
use checklist_store_authority::Subject;
use checklist_store_projects::{Fault, ReadError};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

/// Publish an exact review report after 4A finalizes a managed upload. The
/// adapter passes the upload ID from its trusted operation, never from tool args.
pub async fn attach_uploaded_report(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: Subject<'_>,
    upload: Uuid,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    let mut transaction = db.begin().await?;
    let result = attach_report(&mut transaction, prepared, args, &subject, upload).await;
    match result {
        Ok(output) => {
            transaction.commit().await?;
            Ok(output)
        }
        Err(error) => {
            transaction.rollback().await?;
            Err(error.into())
        }
    }
}

pub async fn report_target(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<String, ReadError> {
    let tasks = command_tasks(db, &prepared.project, "review_evidence_add", args).await?;
    if tasks != prepared.tasks || tasks.len() != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH").into());
    }
    let task = &tasks[0];
    lock_ticket(db, &prepared.project, task).await?;
    let mut work = Review::load(db, &prepared.project, task, actor(subject)).await?;
    work.archives = prepared.archives.clone();
    targets::review_claim(db, &work, args, false).await?;
    report_input(args)?;
    Ok(task.to_owned())
}

async fn attach_report(
    db: &mut PgConnection,
    prepared: &Prepared,
    args: &Value,
    subject: &Subject<'_>,
    upload: Uuid,
) -> super::Result<TransactionWork<Value>> {
    let tasks = command_tasks(db, &prepared.project, "review_evidence_add", args).await?;
    if tasks != prepared.tasks || tasks.len() != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let task = &tasks[0];
    lock_ticket(db, &prepared.project, task).await?;
    let mut work = Review::load(db, &prepared.project, task, actor(subject)).await?;
    work.write = true;
    work.archives = prepared.archives.clone();
    let output = evidence::add_report(db, &mut work, args, upload).await?;
    let mut result = TransactionWork::new(output);
    result.events = work.events;
    Ok(result)
}
