//! Finish a re-enrollment of the same native conversation.
use checklist_store_core::Error;
use sqlx::PgConnection;

/// Record when the current generation enrolled, for the recovery summary,
/// and retire every token family of the earlier generation.
pub async fn finish_reenrollment(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.sessions SET details=details || jsonb_build_object(
           'reenrolled_at',clock_timestamp(),'reenrolled_generation',$2::bigint) WHERE id=$1",
    )
    .bind(session)
    .bind(generation)
    .execute(&mut *db)
    .await?;
    sqlx::query!(
        "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp()
             WHERE issuer_id=$1 AND revoked_at IS NULL",
        session,
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}
