//! Row decoding, read queries and installation schedule settings for check runs (§2.1 #5–#6).
use crate::{
    codec::{col_enum, col_json, col_opt_enum},
    error::IntegrationStoreError,
    pending::record_integration_work_mutation,
    types::{
        CheckRunCounts, CheckRunLinkResult, CheckRunRecord, CheckRunScopeKind,
        InstallationIntegrationSettings,
    },
};
use checklist_integration_core::IntegrationRefusalCode;
use serde_json::Value;
use sqlx::{FromRow, PgConnection, postgres::PgRow};
macro_rules! run_columns {
    () => {
        "id::text, scope_kind, project_id::text, trigger, triggered_by, state, wait_reason,
         links_total, links_done, current_scope, counts, per_link_results,
         started_at, finished_at, created_at"
    };
}
pub(super) use run_columns;
#[derive(FromRow)]
struct RunCore {
    id: String,
    project_id: Option<String>,
    triggered_by: String,
    links_total: i32,
    links_done: i32,
    current_scope: Option<String>,
    started_at: Option<time::OffsetDateTime>,
    finished_at: Option<time::OffsetDateTime>,
    created_at: time::OffsetDateTime,
}
impl<'r> FromRow<'r, PgRow> for CheckRunRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        let c = RunCore::from_row(r)?;
        Ok(Self {
            id: c.id,
            scope_kind: col_enum(r, "scope_kind")?,
            project_id: c.project_id,
            trigger: col_enum(r, "trigger")?,
            triggered_by: c.triggered_by,
            state: col_enum(r, "state")?,
            wait_reason: col_opt_enum(r, "wait_reason")?,
            links_total: c.links_total,
            links_done: c.links_done,
            current_scope: c.current_scope,
            counts: col_json(r, "counts")?,
            per_link_results: col_json(r, "per_link_results")?,
            started_at: c.started_at,
            finished_at: c.finished_at,
            created_at: c.created_at,
        })
    }
}
pub(super) fn serialize_run_payload(
    counts: CheckRunCounts,
    per_link_results: &[CheckRunLinkResult],
) -> Result<(Value, Value), IntegrationStoreError> {
    let counts_json =
        serde_json::to_value(counts).map_err(|_| IntegrationStoreError::invalid("counts"))?;
    let results_json = serde_json::to_value(per_link_results)
        .map_err(|_| IntegrationStoreError::invalid("per_link_results"))?;
    Ok((counts_json, results_json))
}
pub(super) fn validate_scope(
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> Result<(), IntegrationStoreError> {
    match (scope_kind, project_id) {
        (CheckRunScopeKind::Global, None) => Ok(()),
        (CheckRunScopeKind::Project, Some(pid)) if !pid.trim().is_empty() => Ok(()),
        _ => Err(IntegrationStoreError::invalid("invalid check run scope")),
    }
}
pub async fn get_check_run(
    db: &mut PgConnection,
    run_id: &str,
) -> Result<CheckRunRecord, IntegrationStoreError> {
    sqlx::query_as::<_, CheckRunRecord>(concat!(
        "SELECT ",
        run_columns!(),
        " FROM checklist.integration_check_runs WHERE id = $1"
    ))
    .bind(run_id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)
}
pub async fn latest_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    query_latest_check_run(db, scope_kind, project_id, false).await
}
pub async fn latest_finished_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    query_latest_check_run(db, scope_kind, project_id, true).await
}
const LATEST_GLOBAL_SQL: &str = concat!(
    "SELECT ",
    run_columns!(),
    " FROM checklist.integration_check_runs WHERE scope_kind = 'global' AND project_id IS NULL ORDER BY created_at DESC, id LIMIT 1"
);
const LATEST_GLOBAL_FINISHED_SQL: &str = concat!(
    "SELECT ",
    run_columns!(),
    " FROM checklist.integration_check_runs WHERE scope_kind = 'global' AND project_id IS NULL AND state IN ('succeeded', 'failed') ORDER BY created_at DESC, id LIMIT 1"
);
const LATEST_PROJECT_SQL: &str = concat!(
    "SELECT ",
    run_columns!(),
    " FROM checklist.integration_check_runs WHERE scope_kind = 'project' AND project_id = $1 ORDER BY created_at DESC, id LIMIT 1"
);
const LATEST_PROJECT_FINISHED_SQL: &str = concat!(
    "SELECT ",
    run_columns!(),
    " FROM checklist.integration_check_runs WHERE scope_kind = 'project' AND project_id = $1 AND state IN ('succeeded', 'failed') ORDER BY created_at DESC, id LIMIT 1"
);
async fn query_latest_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
    finished_only: bool,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    validate_scope(scope_kind, project_id)?;
    let query = match (scope_kind, project_id, finished_only) {
        (CheckRunScopeKind::Global, None, false) => sqlx::query_as(LATEST_GLOBAL_SQL),
        (CheckRunScopeKind::Global, None, true) => sqlx::query_as(LATEST_GLOBAL_FINISHED_SQL),
        (CheckRunScopeKind::Project, Some(pid), false) => {
            sqlx::query_as(LATEST_PROJECT_SQL).bind(pid)
        }
        (CheckRunScopeKind::Project, Some(pid), true) => {
            sqlx::query_as(LATEST_PROJECT_FINISHED_SQL).bind(pid)
        }
        _ => return Err(IntegrationStoreError::invalid("invalid scope")),
    };
    Ok(query.fetch_optional(db).await?)
}
pub async fn get_installation_settings(
    db: &mut PgConnection,
) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
    Ok(sqlx::query_as(
        "SELECT integration_check_interval_hours::float8 AS check_interval_hours, integration_settings_revision::bigint AS settings_revision
         FROM checklist.installation WHERE singleton",
    )
    .fetch_one(db)
    .await?)
}
pub async fn save_installation_settings(
    db: &mut PgConnection,
    check_interval_hours: Option<f64>,
    expected_revision: i64,
) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
    if let Some(hours) = check_interval_hours
        && !InstallationIntegrationSettings::HOURS.contains(&hours)
    {
        return Err(IntegrationStoreError::refusal(
            IntegrationRefusalCode::IntegrationCheckIntervalInvalid,
            "integration_check_interval_hours must be null or within 0.1..=720",
        ));
    }
    let updated = sqlx::query_as(
        "UPDATE checklist.installation
         SET integration_check_interval_hours = $1::float8::text::numeric,
             integration_settings_revision = integration_settings_revision + 1
         WHERE singleton AND integration_settings_revision = $2
         RETURNING integration_check_interval_hours::float8 AS check_interval_hours, integration_settings_revision::bigint AS settings_revision",
    )
    .bind(check_interval_hours)
    .bind(expected_revision)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(settings) = updated {
        record_integration_work_mutation();
        return Ok(settings);
    }
    Err(IntegrationStoreError::RevisionConflict {
        current_revision: get_installation_settings(db).await?.settings_revision,
    })
}
