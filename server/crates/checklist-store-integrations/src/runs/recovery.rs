//! Orphaned `running` check-run reclamation and unattached observer reconciliation (`CL-997`).
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::connections::has_eligible_active_link;
use crate::error::IntegrationStoreError;
use crate::runs::{
    CHECK_RUN_ADMISSION_LOCK, StartCheckRunInput, finish_check_run, observers, settings,
    start_or_join_check_run_locked,
};
use crate::types::{
    CheckRunRecord, CheckRunScopeKind, CheckRunTrigger, InstallationIntegrationSettings,
};

pub const ORPHAN_RUNNING_STALE_SECONDS: i64 = 3_600;
type StoreRes<T> = Result<T, IntegrationStoreError>;
#[derive(Clone, Debug)]
pub struct ScheduleSnapshot {
    pub settings: InstallationIntegrationSettings,
    pub has_eligible_link: bool,
    pub latest_global: Option<CheckRunRecord>,
}
#[derive(Clone, Debug)]
pub struct MaintenanceSnapshot {
    pub reclaimed_count: usize,
    pub active_runs: Vec<CheckRunRecord>,
    pub schedule: ScheduleSnapshot,
}
pub async fn load_schedule_snapshot(db: &mut PgConnection) -> StoreRes<ScheduleSnapshot> {
    let settings = settings::get_installation_settings(&mut *db).await?;
    let has_eligible_link = has_eligible_active_link(&mut *db).await?;
    let latest_global = settings::latest_check_run(db, CheckRunScopeKind::Global, None).await?;
    Ok(ScheduleSnapshot {
        settings,
        has_eligible_link,
        latest_global,
    })
}
pub async fn run_maintenance_snapshot(
    db: &mut PgConnection,
    incarnation: Uuid,
    active_run_ids: &[String],
    stale_before: Option<OffsetDateTime>,
) -> StoreRes<MaintenanceSnapshot> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHECK_RUN_ADMISSION_LOCK)
        .execute(&mut *db)
        .await?;
    let reclaimed = reclaim_orphaned_running_locked(db, active_run_ids, stale_before).await?;
    let _ = reconcile_unattached_check_observers_locked(db, incarnation).await?;
    let active_runs = list_active_check_runs(&mut *db).await?;
    let schedule = load_schedule_snapshot(db).await?;
    Ok(MaintenanceSnapshot {
        reclaimed_count: reclaimed.len(),
        active_runs,
        schedule,
    })
}
#[derive(FromRow)]
struct UnattachedOp {
    id: Uuid,
    principal: String,
    project_id: Option<String>,
    intent: Option<Value>,
}
pub async fn list_active_check_runs(db: &mut PgConnection) -> StoreRes<Vec<CheckRunRecord>> {
    Ok(sqlx::query_as::<_, CheckRunRecord>(concat!(
        "SELECT ",
        settings::run_columns!(),
        " FROM checklist.integration_check_runs
          WHERE state IN ('queued', 'waiting', 'running')
          ORDER BY created_at ASC, id LIMIT 200"
    ))
    .fetch_all(db)
    .await?)
}
pub async fn reclaim_orphaned_running_runs(
    db: &mut PgConnection,
    active_run_ids: &[String],
    stale_before: Option<OffsetDateTime>,
) -> StoreRes<Vec<CheckRunRecord>> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHECK_RUN_ADMISSION_LOCK)
        .execute(&mut *db)
        .await?;
    reclaim_orphaned_running_locked(db, active_run_ids, stale_before).await
}
pub(super) async fn reclaim_orphaned_running_locked(
    db: &mut PgConnection,
    active_run_ids: &[String],
    stale_before: Option<OffsetDateTime>,
) -> StoreRes<Vec<CheckRunRecord>> {
    let runs = sqlx::query_as::<_, CheckRunRecord>(concat!(
        "SELECT ",
        settings::run_columns!(),
        " FROM checklist.integration_check_runs WHERE state = 'running' AND NOT (id = ANY($1))
          AND ($2::timestamptz IS NULL OR COALESCE(started_at, created_at) <= $2)
          ORDER BY created_at DESC, id FOR UPDATE"
    ))
    .bind(active_run_ids)
    .bind(stale_before)
    .fetch_all(&mut *db)
    .await?;
    let mut reclaimed = Vec::with_capacity(runs.len());
    for run in runs {
        let done = finish_check_run(db, &run.id, false, run.counts, &run.per_link_results).await?;
        reclaimed.push(done.0);
    }
    Ok(reclaimed)
}
pub async fn reconcile_unattached_check_observers(
    db: &mut PgConnection,
    incarnation: Uuid,
) -> StoreRes<Vec<CheckRunRecord>> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHECK_RUN_ADMISSION_LOCK)
        .execute(&mut *db)
        .await?;
    reconcile_unattached_check_observers_locked(db, incarnation).await
}
async fn reconcile_unattached_check_observers_locked(
    db: &mut PgConnection,
    incarnation: Uuid,
) -> StoreRes<Vec<CheckRunRecord>> {
    let rows = sqlx::query_as::<_, UnattachedOp>(
        "SELECT op.id, op.principal::text, op.project_id::text, op.intent
         FROM checklist.operations op
         WHERE op.state IN ('queued', 'running') AND op.method = 'integration_check_start'
           AND op.incarnation = $1 AND op.state = 'queued'
           AND NOT EXISTS (SELECT 1 FROM checklist.integration_check_run_observers o WHERE o.operation_id = op.id)
         ORDER BY op.created_at, op.id LIMIT 100 FOR UPDATE OF op SKIP LOCKED",
    )
    .bind(incarnation)
    .fetch_all(&mut *db)
    .await?;
    let mut runs = Vec::new();
    for op in rows {
        let op_id = op.id;
        if let Some(input) = parse_unattached_op(op) {
            runs.push(start_or_join_check_run_locked(db, &input).await?.run);
        } else {
            observers::settle_failed_observer(db, op_id, "OPERATION_INTERRUPTED").await?;
        }
    }
    Ok(runs)
}
fn parse_unattached_op(op: UnattachedOp) -> Option<StartCheckRunInput> {
    let intent = op.intent.as_ref();
    let scope_kind = match intent.and_then(|v| v.get("scope")).and_then(Value::as_str) {
        Some("global") => CheckRunScopeKind::Global,
        Some("project") => CheckRunScopeKind::Project,
        None if op.project_id.is_some() => CheckRunScopeKind::Project,
        None => CheckRunScopeKind::Global,
        _ => return None,
    };
    let project_id = match scope_kind {
        CheckRunScopeKind::Global => None,
        CheckRunScopeKind::Project => Some(op.project_id.or_else(|| {
            intent
                .and_then(|v| v.get("project_id"))?
                .as_str()
                .map(str::to_owned)
        })?),
    };
    Some(StartCheckRunInput {
        scope_kind,
        project_id,
        trigger: parse_trigger(intent, &op.principal),
        triggered_by: op.principal,
        observer_operation_id: Some(op.id),
    })
}
fn parse_trigger(intent: Option<&Value>, principal: &str) -> CheckRunTrigger {
    match intent
        .and_then(|v| v.get("trigger"))
        .and_then(Value::as_str)
    {
        Some("owner") => CheckRunTrigger::Owner,
        Some("agent") => CheckRunTrigger::Agent,
        _ if principal.starts_with("owner:") => CheckRunTrigger::Owner,
        _ => CheckRunTrigger::Agent,
    }
}
