//! Caller-scoped check-run observer attachment and scope-projected settlement (§2.1 #5, §3.2).

use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

use crate::codec::{col_enum, enum_from_wire, enum_to_wire};
use crate::error::IntegrationStoreError;
use crate::types::{CheckRunCounts, CheckRunLinkResult, CheckRunObserverRecord, CheckRunScopeKind};

impl<'r> FromRow<'r, PgRow> for CheckRunObserverRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            run_id: r.try_get("run_id")?,
            operation_id: r.try_get("operation_id")?,
            scope_kind: col_enum(r, "scope_kind")?,
            project_id: r.try_get("project_id")?,
            joined: r.try_get("joined")?,
            created_at: r.try_get("created_at")?,
        })
    }
}

#[derive(FromRow)]
struct ObserverOperationRow {
    operation_id: Uuid,
    principal: String,
    command_id: String,
    scope_kind: String,
    project_id: Option<String>,
}

pub(crate) struct AttachObserver<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) operation_id: Uuid,
    pub(crate) scope_kind: CheckRunScopeKind,
    pub(crate) project_id: Option<&'a str>,
    pub(crate) joined: bool,
    pub(crate) run_already_running: bool,
}

pub(crate) async fn attach_observer(
    db: &mut PgConnection,
    args: AttachObserver<'_>,
) -> Result<CheckRunObserverRecord, IntegrationStoreError> {
    let rec = sqlx::query_as::<_, CheckRunObserverRecord>(
        "INSERT INTO checklist.integration_check_run_observers
             (run_id, operation_id, scope_kind, project_id, joined, created_at)
         VALUES ($1, $2, $3, $4, $5, clock_timestamp())
         RETURNING run_id::text, operation_id, scope_kind, project_id::text, joined, created_at",
    )
    .bind(args.run_id)
    .bind(args.operation_id)
    .bind(enum_to_wire(&args.scope_kind)?)
    .bind(args.project_id)
    .bind(args.joined)
    .fetch_one(&mut *db)
    .await?;
    if args.run_already_running {
        sqlx::query(
            "UPDATE checklist.operations
             SET state = 'running', started_at = COALESCE(started_at, clock_timestamp()),
                 revision = revision + 1
             WHERE id = $1 AND state = 'queued'",
        )
        .bind(args.operation_id)
        .execute(&mut *db)
        .await?;
    }
    Ok(rec)
}

pub(crate) async fn start_run_observers(
    db: &mut PgConnection,
    run_id: &str,
) -> Result<u64, IntegrationStoreError> {
    Ok(sqlx::query(
        "UPDATE checklist.operations op
         SET state = 'running', started_at = COALESCE(op.started_at, clock_timestamp()),
             revision = op.revision + 1
         FROM checklist.integration_check_run_observers o
         WHERE o.run_id = $1 AND o.operation_id = op.id AND op.state = 'queued'",
    )
    .bind(run_id)
    .execute(db)
    .await?
    .rows_affected())
}

pub async fn get_observer_by_operation(
    db: &mut PgConnection,
    operation_id: Uuid,
) -> Result<Option<CheckRunObserverRecord>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, CheckRunObserverRecord>(
        "SELECT run_id::text, operation_id, scope_kind, project_id::text, joined, created_at
         FROM checklist.integration_check_run_observers WHERE operation_id = $1",
    )
    .bind(operation_id)
    .fetch_optional(db)
    .await?)
}

pub async fn list_run_observers(
    db: &mut PgConnection,
    run_id: &str,
) -> Result<Vec<CheckRunObserverRecord>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, CheckRunObserverRecord>(
        "SELECT run_id::text, operation_id, scope_kind, project_id::text, joined, created_at
         FROM checklist.integration_check_run_observers WHERE run_id = $1 ORDER BY operation_id",
    )
    .bind(run_id)
    .fetch_all(db)
    .await?)
}

pub(crate) async fn settle_run_observers(
    db: &mut PgConnection,
    run_id: &str,
    succeeded: bool,
    counts: CheckRunCounts,
    per_link_results: &[CheckRunLinkResult],
) -> Result<u64, IntegrationStoreError> {
    let observers = sqlx::query_as::<_, ObserverOperationRow>(
        "SELECT o.operation_id, op.principal::text, op.command_id::text,
                o.scope_kind, o.project_id::text
         FROM checklist.integration_check_run_observers o
         JOIN checklist.operations op ON op.id = o.operation_id
         WHERE o.run_id = $1 AND op.state IN ('queued', 'running') ORDER BY o.operation_id",
    )
    .bind(run_id)
    .fetch_all(&mut *db)
    .await?;
    let mut settled = 0_u64;
    for obs in observers {
        if succeeded {
            let receipt = project_receipt(run_id, &obs, counts, per_link_results)?;
            settle_succeeded_observer(db, &obs, &receipt).await?;
        } else {
            settle_failed_observer(db, obs.operation_id, "OPERATION_INTERRUPTED").await?;
        }
        settled += 1;
    }
    Ok(settled)
}

fn project_receipt(
    run_id: &str,
    obs: &ObserverOperationRow,
    full_counts: CheckRunCounts,
    all_results: &[CheckRunLinkResult],
) -> Result<Value, IntegrationStoreError> {
    let scope: CheckRunScopeKind = enum_from_wire(&obs.scope_kind, "scope_kind")?;
    match (scope, obs.project_id.as_deref()) {
        (CheckRunScopeKind::Global, _) => Ok(json!({
            "run_id": run_id, "scope_kind": "global", "state": "succeeded",
            "counts": full_counts, "per_link_results": all_results,
        })),
        (CheckRunScopeKind::Project, Some(project_id)) => {
            let sliced: Vec<&CheckRunLinkResult> = all_results
                .iter()
                .filter(|r| r.project_id == project_id)
                .collect();
            let scoped = CheckRunCounts {
                new: sliced.iter().map(|r| r.new).sum(),
                skipped: sliced.iter().map(|r| r.skipped).sum(),
                carried_over: sliced.iter().map(|r| r.carried_over).sum(),
                failed: sliced.iter().map(|r| r.failed).sum(),
            };
            Ok(json!({
                "run_id": run_id, "scope_kind": "project", "project_id": project_id,
                "state": "succeeded", "counts": scoped, "per_link_results": sliced,
            }))
        }
        (CheckRunScopeKind::Project, None) => Err(IntegrationStoreError::conflict(
            "project observer missing project_id",
        )),
    }
}

async fn settle_succeeded_observer(
    db: &mut PgConnection,
    obs: &ObserverOperationRow,
    receipt: &Value,
) -> Result<(), IntegrationStoreError> {
    sqlx::query(
        "UPDATE checklist.commands
         SET state = 'succeeded', semantic_committed = true, result = $3,
             terminal_at = clock_timestamp(), replay_until = clock_timestamp() + interval '30 days'
         WHERE principal = $1 AND command_id = $2",
    )
    .bind(&obs.principal)
    .bind(&obs.command_id)
    .bind(receipt)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.operations
         SET state = 'succeeded', recoverable = false, outcome_unknown = false,
             interruption_code = NULL, interruption_replay_until = NULL,
             terminal_at = clock_timestamp(), revision = revision + 1
         WHERE id = $1 AND state IN ('queued', 'running')",
    )
    .bind(obs.operation_id)
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub(crate) async fn settle_failed_observer(
    db: &mut PgConnection,
    operation_id: Uuid,
    interruption_code: &str,
) -> Result<(), IntegrationStoreError> {
    sqlx::query(
        "UPDATE checklist.operations
         SET state = 'failed', recoverable = false, interruption_code = $2,
             terminal_at = clock_timestamp(),
             interruption_replay_until = clock_timestamp() + interval '30 days',
             revision = revision + 1
         WHERE id = $1 AND state IN ('queued', 'running')",
    )
    .bind(operation_id)
    .bind(interruption_code)
    .execute(db)
    .await?;
    Ok(())
}
