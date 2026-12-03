use crate::Error;
use sqlx::PgConnection;

pub async fn mark_semantic(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.promotion_boundary SET semantic_write_seen = true
         WHERE promoted_at IS NOT NULL AND NOT semantic_write_seen"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn mark_external(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.promotion_boundary SET external_effect_admitted = true
         WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted"
    )
    .execute(db)
    .await?;
    Ok(())
}
