use super::{event, lock};
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn dismiss(db: &mut PgConnection, failure: &str, proof: Uuid) -> Result<bool, Error> {
    lock(db).await?;
    let changed = sqlx::query(include_str!("dismiss.sql"))
        .bind(failure)
        .bind(proof)
        .execute(db)
        .await?;
    Ok(changed.rows_affected() != 0)
}

pub fn changed() -> EventDraft {
    event(
        None,
        None,
        "system",
        "backup_attention_changed",
        None,
        json!({}),
    )
}

pub async fn record_generation_failure(
    db: &mut PgConnection,
    operation: Uuid,
    code: &str,
    failed_source: Option<Uuid>,
) -> Result<Option<EventDraft>, Error> {
    lock(db).await?;
    let changed_rows = sqlx::query(include_str!("record_failure.sql"))
        .bind(operation.to_string())
        .bind(code)
        .bind(failed_source)
        .execute(db)
        .await?
        .rows_affected();
    Ok((changed_rows != 0).then(changed))
}

pub async fn record_capture_failure(
    db: &mut PgConnection,
    operation: Uuid,
    code: &'static str,
    failed_source: Option<Uuid>,
) -> Result<TransactionWork<Terminal>, Error> {
    let attention_event = record_generation_failure(db, operation, code, failed_source).await?;
    let mut work = TransactionWork::new(Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(json!({"failure_id":operation}))),
    });
    if let Some(event) = attention_event {
        work.events.push(event);
    }
    Ok(work)
}

pub async fn status(db: &mut PgConnection, owner_device: &str) -> Result<Value, Error> {
    Ok(sqlx::query_scalar(include_str!("status.sql"))
        .bind(owner_device)
        .fetch_one(db)
        .await?)
}
