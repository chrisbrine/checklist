use super::lock;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn dismiss(db: &mut PgConnection, failure: &str, proof: Uuid) -> Result<bool, Error> {
    lock(db).await?;
    let changed = sqlx::query(
                        "UPDATE checklist.backup_generations SET revision=revision+1,
                           details=details || jsonb_build_object('attention_dismissed_at',clock_timestamp(),
                                                               'attention_owner_proof_id',$2::uuid)
                         WHERE id=$1 AND id=(
                           SELECT id FROM checklist.backup_generations
                           WHERE (state='incomplete' AND details->>'failure_code'='NOT_FOUND')
                              OR (state='complete' AND verified_at IS NOT NULL)
                           ORDER BY created_at DESC,id DESC LIMIT 1
                         ) AND state='incomplete' AND NOT (details ? 'attention_dismissed_at')",
                    ).bind(failure).bind(proof).execute(db).await?;
    Ok(changed.rows_affected() != 0)
}

pub async fn status(db: &mut PgConnection) -> Result<Value, Error> {
    let latest: Option<Value> = sqlx::query_scalar(
                "SELECT jsonb_build_object('backup_id',id,'state',state,'revision',revision,'verified_at',verified_at,
                    'failure_code',details->'failure_code','attention_dismissed_at',details->'attention_dismissed_at')
                 FROM checklist.backup_generations WHERE state IN ('incomplete','complete')
                 ORDER BY created_at DESC,id DESC LIMIT 1",
            ).fetch_optional(db).await?;
    Ok(json!({"latest":latest}))
}
