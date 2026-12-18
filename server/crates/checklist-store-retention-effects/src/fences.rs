use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn lock_corpus(db: &mut PgConnection) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    )
    .fetch_one(db)
    .await?)
}

pub async fn lock_project_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(())
}

pub async fn lock_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    lock_project_removal(db, project).await
}

/// Shared with the round deletion component. Call with store then project
/// removal locks held, in the same transaction as private visibility retirement.
pub async fn advance_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("UPDATE checklist.store_removal_fence SET epoch=epoch+1 WHERE singleton")
        .execute(&mut *db)
        .await?;
    let result = sqlx::query(
        "UPDATE checklist.project_removal_fences SET epoch=epoch+1 WHERE project_id=$1",
    )
    .bind(project)
    .execute(&mut *db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::NotFound);
    }
    sqlx::query(
        "UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1 WHERE singleton",
    )
    .execute(&mut *db)
    .await?;

    Ok(())
}
