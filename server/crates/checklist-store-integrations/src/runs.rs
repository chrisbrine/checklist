//! Check run lifecycle, join-in-flight coordination and installation interval settings (§2.1 #5–#6, §3).
mod observers;
mod recovery;
mod settings;
use crate::{
    codec::{enum_to_wire, require_non_empty},
    error::IntegrationStoreError,
    pending::record_integration_work_mutation,
    types::{
        CheckRunCounts, CheckRunLinkResult, CheckRunObserverRecord, CheckRunRecord,
        CheckRunScopeKind, CheckRunState, CheckRunTrigger, CheckRunWaitReason,
    },
};
use checklist_store_projects::new_id;
pub use observers::{get_observer_by_operation, list_run_observers};
pub use recovery::{
    MaintenanceSnapshot, ORPHAN_RUNNING_STALE_SECONDS, ScheduleSnapshot, list_active_check_runs,
    load_schedule_snapshot, reclaim_orphaned_running_runs, reconcile_unattached_check_observers,
    run_maintenance_snapshot,
};
pub use settings::{
    get_check_run, get_installation_settings, latest_check_run, latest_finished_check_run,
    save_installation_settings,
};
use settings::{run_columns, serialize_run_payload, validate_scope};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
pub(super) const CHECK_RUN_ADMISSION_LOCK: i64 = 0x434c_494e_5443_484b;
type StoreRes<T> = Result<T, IntegrationStoreError>;
#[derive(Clone, Debug)]
pub struct StartCheckRunInput {
    pub scope_kind: CheckRunScopeKind,
    pub project_id: Option<String>,
    pub trigger: CheckRunTrigger,
    pub triggered_by: String,
    pub observer_operation_id: Option<Uuid>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartCheckRunOutcome {
    pub run: CheckRunRecord,
    pub joined: bool,
    pub observer: Option<CheckRunObserverRecord>,
}
pub async fn start_or_join_check_run(
    db: &mut PgConnection,
    input: &StartCheckRunInput,
) -> StoreRes<StartCheckRunOutcome> {
    validate_scope(input.scope_kind, input.project_id.as_deref())?;
    require_non_empty(&input.triggered_by, "triggered_by", 512)?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHECK_RUN_ADMISSION_LOCK)
        .execute(&mut *db)
        .await?;
    let stale = OffsetDateTime::now_utc() - Duration::seconds(ORPHAN_RUNNING_STALE_SECONDS);
    let _ = recovery::reclaim_orphaned_running_locked(db, &[], Some(stale)).await?;
    let outcome = start_or_join_check_run_locked(db, input).await?;
    if input.trigger != CheckRunTrigger::Schedule
        && (!outcome.joined
            || matches!(
                outcome.run.state,
                CheckRunState::Queued | CheckRunState::Waiting
            ))
    {
        record_integration_work_mutation();
    }
    Ok(outcome)
}
pub(super) async fn start_or_join_check_run_locked(
    db: &mut PgConnection,
    input: &StartCheckRunInput,
) -> StoreRes<StartCheckRunOutcome> {
    if let Some(op_id) = input.observer_operation_id
        && let Some(obs) = observers::get_observer_by_operation(db, op_id).await?
    {
        let run = get_check_run(db, &obs.run_id).await?;
        let joined = obs.joined;
        return Ok(StartCheckRunOutcome {
            run,
            joined,
            observer: Some(obs),
        });
    }
    let joinable = find_joinable_run(db, input.scope_kind, input.project_id.as_deref()).await?;
    let (run, joined) = match joinable {
        Some(existing) => (existing, true),
        None => (insert_queued_run(db, input).await?, false),
    };
    let observer = match input.observer_operation_id {
        Some(op_id) => {
            let att = observers::AttachObserver {
                run_id: &run.id,
                operation_id: op_id,
                scope_kind: input.scope_kind,
                project_id: input.project_id.as_deref(),
                joined,
                run_already_running: run.state == CheckRunState::Running,
            };
            Some(observers::attach_observer(db, att).await?)
        }
        None => None,
    };
    Ok(StartCheckRunOutcome {
        run,
        joined,
        observer,
    })
}
async fn find_joinable_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> StoreRes<Option<CheckRunRecord>> {
    let active_rows = sqlx::query_as::<_, CheckRunRecord>(concat!(
        "SELECT ",
        run_columns!(),
        " FROM checklist.integration_check_runs
          WHERE state IN ('queued', 'waiting', 'running')
          ORDER BY created_at DESC, id
          FOR UPDATE"
    ))
    .fetch_all(db)
    .await?;
    Ok(active_rows.into_iter().find(|r| match scope_kind {
        CheckRunScopeKind::Global => r.scope_kind == CheckRunScopeKind::Global,
        CheckRunScopeKind::Project => {
            r.scope_kind == CheckRunScopeKind::Global || r.project_id.as_deref() == project_id
        }
    }))
}
async fn insert_queued_run(
    db: &mut PgConnection,
    input: &StartCheckRunInput,
) -> StoreRes<CheckRunRecord> {
    let id = new_id();
    Ok(sqlx::query_as::<_, CheckRunRecord>(concat!(
        "INSERT INTO checklist.integration_check_runs (
             id, scope_kind, project_id, trigger, triggered_by, state, created_at
         ) VALUES ($1, $2, $3, $4, $5, 'queued', clock_timestamp())
         RETURNING ",
        run_columns!()
    ))
    .bind(&id)
    .bind(enum_to_wire(&input.scope_kind)?)
    .bind(input.project_id.as_deref())
    .bind(enum_to_wire(&input.trigger)?)
    .bind(&input.triggered_by)
    .fetch_one(db)
    .await?)
}
pub async fn mark_check_run_running(
    db: &mut PgConnection,
    run_id: &str,
    links_total: i32,
) -> StoreRes<CheckRunRecord> {
    if links_total < 0 {
        return Err(IntegrationStoreError::invalid("links_total must be >= 0"));
    }
    let rec = sqlx::query_as::<_, CheckRunRecord>(concat!(
        "UPDATE checklist.integration_check_runs
         SET state = 'running', wait_reason = NULL, links_total = $2,
             started_at = COALESCE(started_at, clock_timestamp())
         WHERE id = $1 AND state IN ('queued', 'waiting') RETURNING ",
        run_columns!()
    ))
    .bind(run_id)
    .bind(links_total)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    let _ = observers::start_run_observers(db, run_id).await?;
    Ok(rec)
}
pub async fn mark_check_run_waiting(
    db: &mut PgConnection,
    run_id: &str,
    wait_reason: CheckRunWaitReason,
) -> StoreRes<CheckRunRecord> {
    sqlx::query_as::<_, CheckRunRecord>(concat!(
        "UPDATE checklist.integration_check_runs SET state = 'waiting', wait_reason = $2
         WHERE id = $1 AND state IN ('queued', 'running', 'waiting') RETURNING ",
        run_columns!()
    ))
    .bind(run_id)
    .bind(enum_to_wire(&wait_reason)?)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)
}
pub async fn update_check_run_progress(
    db: &mut PgConnection,
    run_id: &str,
    links_done: i32,
    current_scope: Option<&str>,
    counts: CheckRunCounts,
    per_link_results: &[CheckRunLinkResult],
) -> StoreRes<CheckRunRecord> {
    let (counts_json, results_json) = serialize_run_payload(counts, per_link_results)?;
    sqlx::query_as::<_, CheckRunRecord>(concat!(
        "UPDATE checklist.integration_check_runs
         SET links_done = $2, current_scope = $3, counts = $4, per_link_results = $5
         WHERE id = $1 AND state IN ('running', 'waiting') RETURNING ",
        run_columns!()
    ))
    .bind(run_id)
    .bind(links_done)
    .bind(current_scope)
    .bind(counts_json)
    .bind(results_json)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)
}
pub async fn finish_check_run(
    db: &mut PgConnection,
    run_id: &str,
    succeeded: bool,
    counts: CheckRunCounts,
    per_link_results: &[CheckRunLinkResult],
) -> StoreRes<(CheckRunRecord, u64)> {
    let state = if succeeded { "succeeded" } else { "failed" };
    let (counts_json, results_json) = serialize_run_payload(counts, per_link_results)?;
    let rec = sqlx::query_as::<_, CheckRunRecord>(concat!(
        "UPDATE checklist.integration_check_runs
         SET state = $2, wait_reason = NULL, current_scope = NULL, counts = $3,
             per_link_results = $4, finished_at = clock_timestamp()
         WHERE id = $1 AND state IN ('queued', 'waiting', 'running') RETURNING ",
        run_columns!()
    ))
    .bind(run_id)
    .bind(state)
    .bind(counts_json)
    .bind(results_json)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    let settled =
        observers::settle_run_observers(db, run_id, succeeded, counts, per_link_results).await?;
    Ok((rec, settled))
}
