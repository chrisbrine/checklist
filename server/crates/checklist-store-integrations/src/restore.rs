//! Post-restore / new-incarnation link pause and owner confirmation resume (§2.3, §7.2).

use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::IntegrationStoreError;
use crate::links::{LinkRow, decode_link_row, link_columns};
use crate::types::IntegrationLinkRecord;

const INCARNATION_RECEIPT_ID: &str = "integration-incarnation";
const INCARNATION_RECEIPT_FAMILY: &str = "integration_incarnation";

/// Summary returned when pausing integration state after a restore or incarnation switch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestorePauseOutcome {
    pub paused_links: u64,
    pub failed_runs: u64,
    pub failed_observers: u64,
}

/// Summary returned when reconciling startup incarnation state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IncarnationReconcileOutcome {
    pub incarnation_changed: bool,
    pub pause: RestorePauseOutcome,
}

/// Stamp the current installation incarnation into `checklist.internal_receipts` when absent.
/// Called when the first link is created so any later restore/incarnation switch is detected.
pub(crate) async fn stamp_incarnation_if_absent(
    db: &mut PgConnection,
) -> Result<(), IntegrationStoreError> {
    let incarnation: Uuid =
        sqlx::query_scalar("SELECT incarnation FROM checklist.installation WHERE singleton")
            .fetch_one(&mut *db)
            .await?;
    upsert_incarnation_receipt(db, incarnation, false).await
}

/// Pause all active integration links (`paused_restore`, `last_error_code = 'paused_after_restore'`)
/// and fail any in-flight check runs and their unfinished observer operations (§2.3).
pub async fn pause_all_links_after_restore(
    db: &mut PgConnection,
) -> Result<RestorePauseOutcome, IntegrationStoreError> {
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
        let incarnation: Uuid =
            sqlx::query_scalar("SELECT incarnation FROM checklist.installation WHERE singleton")
                .fetch_one(&mut *db)
                .await?;
        upsert_incarnation_receipt(db, incarnation, true).await?;
    }

    Ok(RestorePauseOutcome {
        paused_links,
        failed_runs,
        failed_observers,
    })
}

/// Reconcile integration state against `current_incarnation` during server startup (§2.3).
/// If the store booted with a new incarnation (including WAL PITR / host restore), pauses
/// every active link and fails in-flight check runs. On a same-incarnation restart, keeps
/// active links active while failing orphaned in-flight check runs from the stopped process.
pub async fn reconcile_incarnation(
    db: &mut PgConnection,
    current_incarnation: Uuid,
) -> Result<IncarnationReconcileOutcome, IntegrationStoreError> {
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

    let expected = current_incarnation.to_string();
    if recorded.as_deref() == Some(expected.as_str()) {
        let (failed_runs, failed_observers) =
            fail_inflight_runs(db, "OPERATION_INTERRUPTED").await?;
        return Ok(IncarnationReconcileOutcome {
            incarnation_changed: false,
            pause: RestorePauseOutcome {
                paused_links: 0,
                failed_runs,
                failed_observers,
            },
        });
    }

    let has_integration_state: bool = sqlx::query_scalar(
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

    if recorded.is_none() && !has_integration_state {
        return Ok(IncarnationReconcileOutcome {
            incarnation_changed: false,
            pause: RestorePauseOutcome {
                paused_links: 0,
                failed_runs: 0,
                failed_observers: 0,
            },
        });
    }

    let pause = pause_all_links_after_restore(db).await?;
    Ok(IncarnationReconcileOutcome {
        incarnation_changed: true,
        pause,
    })
}

/// Resume one `paused_restore` link (or all paused links when `link_id` is `None`) after
/// explicit owner confirmation (`integration_links_resume`, §2.3, §7.2).
pub async fn resume_paused_links(
    db: &mut PgConnection,
    link_id: Option<&str>,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    let rows = match link_id {
        Some(id) => {
            sqlx::query_as::<_, LinkRow>(concat!(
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
            sqlx::query_as::<_, LinkRow>(concat!(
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
    rows.into_iter().map(decode_link_row).collect()
}

async fn fail_inflight_runs(
    db: &mut PgConnection,
    interruption_code: &str,
) -> Result<(u64, u64), IntegrationStoreError> {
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

    let failed_observers = sqlx::query(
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
    .bind(interruption_code)
    .execute(&mut *db)
    .await?
    .rows_affected();

    Ok((run_ids.len() as u64, failed_observers))
}

async fn upsert_incarnation_receipt(
    db: &mut PgConnection,
    incarnation: Uuid,
    overwrite: bool,
) -> Result<(), IntegrationStoreError> {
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
