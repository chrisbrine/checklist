use crate::versions::Error;
use sqlx::PgConnection;
use uuid::Uuid;

/// End admissions for a reader hold after its caller has been authorized.
pub async fn close_reader(
    db: &mut PgConnection,
    id: &str,
    object: Option<Uuid>,
) -> Result<&'static str, Error> {
    sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR UPDATE")
        .bind(object)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.storage_holds WHERE id=$1 FOR UPDATE")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "UPDATE checklist.transfer_grants SET expires_at=created_at+interval '1 microsecond'
         WHERE hold_id=$1 AND expires_at > created_at+interval '1 microsecond'",
    )
    .bind(id)
    .execute(&mut *db)
    .await?;
    let active: bool = sqlx::query_scalar(include_str!("active_reader.sql"))
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
    let state = if active { "active" } else { "released" };
    sqlx::query(include_str!("close_reader.sql"))
        .bind(id)
        .bind(state)
        .execute(db)
        .await?;
    Ok(state)
}
