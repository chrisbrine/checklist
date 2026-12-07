use super::lock;
use checklist_store_core::Error;
use serde_json::Value;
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

pub async fn status(db: &mut PgConnection) -> Result<Value, Error> {
    Ok(sqlx::query_scalar(include_str!("status.sql"))
        .fetch_one(db)
        .await?)
}
