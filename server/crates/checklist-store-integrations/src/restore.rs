//! Post-restore / new-incarnation link pause and owner confirmation resume (§2.3, §7.2).
use crate::{
    error::IntegrationStoreError, links::link_columns, pending::record_integration_work_mutation,
    types::IntegrationLinkRecord,
};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;
const INCARNATION_RECEIPT_ID: &str = "integration-incarnation";
const INCARNATION_RECEIPT_FAMILY: &str = "integration_incarnation";
type StoreRes<T> = Result<T, IntegrationStoreError>;
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RestorePauseOutcome {
    pub paused_links: u64,
    pub failed_runs: u64,
    pub failed_observers: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IncarnationReconcileOutcome {
    pub incarnation_changed: bool,
    pub pause: RestorePauseOutcome,
}
pub(crate) async fn stamp_incarnation_if_absent(db: &mut PgConnection) -> StoreRes<()> {
    let inc: Uuid =
        sqlx::query_scalar("SELECT incarnation FROM checklist.installation WHERE singleton")
            .fetch_one(&mut *db)
            .await?;
    upsert_incarnation_receipt(db, inc, false).await
}
pub async fn pause_all_links_after_restore(db: &mut PgConnection) -> StoreRes<RestorePauseOutcome> {
    let paused_links = sqlx::query(
        "UPDATE checklist.integration_links
         SET state = 'paused_restore',
             last_error_code = 'paused_after_restore',
             revision = revision + 1,
             updated_at = clock_timestamp()
         WHERE state = 'active' AND removed_at IS NULL",
    )
    .execute(&mut *db)
    .await?
    .rows_affected();
    let (failed_runs, failed_observers) = fail_inflight_runs(db, "OPERATION_RESTORED").await?;
    let has_receipt: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM checklist.internal_receipts
             WHERE id = $1 AND family = $2
         )",
    )
    .bind(INCARNATION_RECEIPT_ID)
    .bind(INCARNATION_RECEIPT_FAMILY)
    .fetch_one(&mut *db)
    .await?;
    if paused_links > 0 || failed_runs > 0 || has_receipt {
        let inc: Uuid =
            sqlx::query_scalar("SELECT incarnation FROM checklist.installation WHERE singleton")
                .fetch_one(&mut *db)
                .await?;
        upsert_incarnation_receipt(db, inc, true).await?;
    }
    Ok(RestorePauseOutcome {
        paused_links,
        failed_runs,
        failed_observers,
    })
}
pub async fn reconcile_incarnation(
    db: &mut PgConnection,
    current_incarnation: Uuid,
) -> StoreRes<IncarnationReconcileOutcome> {
    let recorded: Option<String> = sqlx::query_scalar(
        "SELECT details->>'incarnation'
         FROM checklist.internal_receipts
         WHERE id = $1 AND family = $2
         FOR UPDATE",
    )
    .bind(INCARNATION_RECEIPT_ID)
    .bind(INCARNATION_RECEIPT_FAMILY)
    .fetch_optional(&mut *db)
    .await?;
    if recorded.as_deref() == Some(current_incarnation.to_string().as_str()) {
        let (failed_runs, failed_observers) =
            fail_inflight_runs(db, "OPERATION_INTERRUPTED").await?;
        let pause = RestorePauseOutcome {
            failed_runs,
            failed_observers,
            ..Default::default()
        };
        return Ok(IncarnationReconcileOutcome {
            incarnation_changed: false,
            pause,
        });
    }
    let has_state: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM checklist.integration_links
             WHERE state = 'active' AND removed_at IS NULL
         ) OR EXISTS (
             SELECT 1 FROM checklist.integration_check_runs
             WHERE state IN ('queued', 'waiting', 'running')
         )",
    )
    .fetch_one(&mut *db)
    .await?;
    if recorded.is_none() && !has_state {
        return Ok(IncarnationReconcileOutcome {
            incarnation_changed: false,
            pause: RestorePauseOutcome::default(),
        });
    }
    let pause = pause_all_links_after_restore(db).await?;
    Ok(IncarnationReconcileOutcome {
        incarnation_changed: true,
        pause,
    })
}
pub async fn resume_paused_links(
    db: &mut PgConnection,
    link_id: Option<&str>,
) -> StoreRes<Vec<IntegrationLinkRecord>> {
    let rows = match link_id {
        Some(id) => {
            sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
                "UPDATE checklist.integration_links
                 SET state = 'active',
                     last_error_code = CASE
                         WHEN last_error_code = 'paused_after_restore' THEN NULL
                         ELSE last_error_code
                     END,
                     revision = revision + 1,
                     updated_at = clock_timestamp()
                 WHERE id = $1 AND state = 'paused_restore' AND removed_at IS NULL
                 RETURNING ",
                link_columns!()
            ))
            .bind(id)
            .fetch_all(db)
            .await?
        }
        None => {
            sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
                "UPDATE checklist.integration_links
                 SET state = 'active',
                     last_error_code = CASE
                         WHEN last_error_code = 'paused_after_restore' THEN NULL
                         ELSE last_error_code
                     END,
                     revision = revision + 1,
                     updated_at = clock_timestamp()
                 WHERE state = 'paused_restore' AND removed_at IS NULL
                 RETURNING ",
                link_columns!()
            ))
            .fetch_all(db)
            .await?
        }
    };
    if !rows.is_empty() {
        record_integration_work_mutation();
    }
    Ok(rows)
}
async fn fail_inflight_runs(db: &mut PgConnection, code: &str) -> StoreRes<(u64, u64)> {
    let run_ids: Vec<String> = sqlx::query_scalar(
        "UPDATE checklist.integration_check_runs
         SET state = 'failed',
             wait_reason = NULL,
             finished_at = clock_timestamp()
         WHERE state IN ('queued', 'waiting', 'running')
         RETURNING id::text",
    )
    .fetch_all(&mut *db)
    .await?;
    if run_ids.is_empty() {
        return Ok((0, 0));
    }
    let failed_obs = sqlx::query(
        "UPDATE checklist.operations op
         SET state = 'failed',
             recoverable = false,
             interruption_code = $2,
             terminal_at = clock_timestamp(),
             interruption_replay_until = clock_timestamp() + interval '30 days',
             revision = op.revision + 1
         FROM checklist.integration_check_run_observers o
         WHERE o.run_id = ANY($1::text[])
           AND o.operation_id = op.id
           AND op.state IN ('queued', 'running')",
    )
    .bind(&run_ids)
    .bind(code)
    .execute(&mut *db)
    .await?
    .rows_affected();
    Ok((run_ids.len() as u64, failed_obs))
}
async fn upsert_incarnation_receipt(
    db: &mut PgConnection,
    incarnation: Uuid,
    overwrite: bool,
) -> StoreRes<()> {
    let details = json!({ "incarnation": incarnation.to_string() });
    if overwrite {
        sqlx::query(
            "INSERT INTO checklist.internal_receipts
                 (id, family, revision, state, created_at, details)
             VALUES ($1, $2, 1, 'active', clock_timestamp(), $3)
             ON CONFLICT (id) DO UPDATE
             SET revision = checklist.internal_receipts.revision + 1,
                 details = EXCLUDED.details",
        )
        .bind(INCARNATION_RECEIPT_ID)
        .bind(INCARNATION_RECEIPT_FAMILY)
        .bind(details)
        .execute(db)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO checklist.internal_receipts
                 (id, family, revision, state, created_at, details)
             VALUES ($1, $2, 1, 'active', clock_timestamp(), $3)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(INCARNATION_RECEIPT_ID)
        .bind(INCARNATION_RECEIPT_FAMILY)
        .bind(details)
        .execute(db)
        .await?;
    }
    Ok(())
}
