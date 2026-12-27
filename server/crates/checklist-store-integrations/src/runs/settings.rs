//! Row decoding, read queries and installation schedule settings for check runs (§2.1 #5–#6).

use checklist_integration_core::IntegrationRefusalCode;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;

use crate::codec::enum_from_wire;
use crate::error::IntegrationStoreError;
use crate::types::{
    CheckRunCounts, CheckRunLinkResult, CheckRunRecord, CheckRunScopeKind,
    InstallationIntegrationSettings,
};

#[derive(FromRow)]
pub(super) struct CheckRunRow {
    id: String,
    scope_kind: String,
    project_id: Option<String>,
    trigger: String,
    triggered_by: String,
    state: String,
    wait_reason: Option<String>,
    links_total: i32,
    links_done: i32,
    current_scope: Option<String>,
    counts: Value,
    per_link_results: Value,
    started_at: Option<OffsetDateTime>,
    finished_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
}

macro_rules! run_columns {
    () => {
        "id::text, scope_kind, project_id::text, trigger, triggered_by, state, wait_reason,
         links_total, links_done, current_scope, counts, per_link_results,
         started_at, finished_at, created_at"
    };
}
pub(super) use run_columns;

pub(super) fn decode_run(row: CheckRunRow) -> Result<CheckRunRecord, IntegrationStoreError> {
    let wait_reason = row
        .wait_reason
        .as_deref()
        .map(|w| enum_from_wire(w, "wait_reason"))
        .transpose()?;
    let counts: CheckRunCounts = serde_json::from_value(row.counts)
        .map_err(|_| IntegrationStoreError::conflict("invalid counts jsonb"))?;
    let per_link_results: Vec<CheckRunLinkResult> = serde_json::from_value(row.per_link_results)
        .map_err(|_| IntegrationStoreError::conflict("invalid per_link_results jsonb"))?;
    Ok(CheckRunRecord {
        id: row.id,
        scope_kind: enum_from_wire(&row.scope_kind, "scope_kind")?,
        project_id: row.project_id,
        trigger: enum_from_wire(&row.trigger, "trigger")?,
        triggered_by: row.triggered_by,
        state: enum_from_wire(&row.state, "state")?,
        wait_reason,
        links_total: row.links_total,
        links_done: row.links_done,
        current_scope: row.current_scope,
        counts,
        per_link_results,
        started_at: row.started_at,
        finished_at: row.finished_at,
        created_at: row.created_at,
    })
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
        _ => Err(IntegrationStoreError::invalid(
            "project check runs require project_id; global check runs forbid project_id",
        )),
    }
}

/// Fetch one check run by primary key.
pub async fn get_check_run(
    db: &mut PgConnection,
    run_id: &str,
) -> Result<CheckRunRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, CheckRunRow>(concat!(
        "SELECT ",
        run_columns!(),
        " FROM checklist.integration_check_runs WHERE id = $1"
    ))
    .bind(run_id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_run(row)
}

/// Fetch the newest check run for a global or project scope (`integration_check_runs_scope_created_idx`).
pub async fn latest_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    query_latest_check_run(db, scope_kind, project_id, false).await
}

/// Fetch the newest finished (`succeeded` or `failed`) check run for a global or project scope.
pub async fn latest_finished_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    query_latest_check_run(db, scope_kind, project_id, true).await
}

async fn query_latest_check_run(
    db: &mut PgConnection,
    scope_kind: CheckRunScopeKind,
    project_id: Option<&str>,
    finished_only: bool,
) -> Result<Option<CheckRunRecord>, IntegrationStoreError> {
    validate_scope(scope_kind, project_id)?;
    let row = match (scope_kind, project_id, finished_only) {
        (CheckRunScopeKind::Global, None, false) => {
            sqlx::query_as::<_, CheckRunRow>(concat!(
                "SELECT ",
                run_columns!(),
                " FROM checklist.integration_check_runs
                  WHERE scope_kind = 'global' AND project_id IS NULL
                  ORDER BY created_at DESC, id LIMIT 1"
            ))
            .fetch_optional(db)
            .await?
        }
        (CheckRunScopeKind::Global, None, true) => {
            sqlx::query_as::<_, CheckRunRow>(concat!(
                "SELECT ",
                run_columns!(),
                " FROM checklist.integration_check_runs
                  WHERE scope_kind = 'global' AND project_id IS NULL
                    AND state IN ('succeeded', 'failed')
                  ORDER BY created_at DESC, id LIMIT 1"
            ))
            .fetch_optional(db)
            .await?
        }
        (CheckRunScopeKind::Project, Some(pid), false) => {
            sqlx::query_as::<_, CheckRunRow>(concat!(
                "SELECT ",
                run_columns!(),
                " FROM checklist.integration_check_runs
                  WHERE scope_kind = 'project' AND project_id = $1
                  ORDER BY created_at DESC, id LIMIT 1"
            ))
            .bind(pid)
            .fetch_optional(db)
            .await?
        }
        (CheckRunScopeKind::Project, Some(pid), true) => {
            sqlx::query_as::<_, CheckRunRow>(concat!(
                "SELECT ",
                run_columns!(),
                " FROM checklist.integration_check_runs
                  WHERE scope_kind = 'project' AND project_id = $1
                    AND state IN ('succeeded', 'failed')
                  ORDER BY created_at DESC, id LIMIT 1"
            ))
            .bind(pid)
            .fetch_optional(db)
            .await?
        }
        _ => return Err(IntegrationStoreError::invalid("invalid scope")),
    };
    row.map(decode_run).transpose()
}

/// Read installation-wide integration schedule settings from `checklist.installation` (§2.1 #6).
pub async fn get_installation_settings(
    db: &mut PgConnection,
) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
    let (interval, rev): (Option<i32>, i64) = sqlx::query_as(
        "SELECT integration_check_interval_hours, integration_settings_revision::bigint
         FROM checklist.installation WHERE singleton",
    )
    .fetch_one(db)
    .await?;
    Ok(InstallationIntegrationSettings {
        check_interval_hours: interval,
        settings_revision: rev,
    })
}

/// Revision-checked save of `checklist.installation.integration_check_interval_hours` (§2.1 #6, §3.1).
pub async fn save_installation_settings(
    db: &mut PgConnection,
    check_interval_hours: Option<i32>,
    expected_revision: i64,
) -> Result<InstallationIntegrationSettings, IntegrationStoreError> {
    if let Some(hours) = check_interval_hours
        && !(24..=720).contains(&hours)
    {
        return Err(IntegrationStoreError::refusal(
            IntegrationRefusalCode::IntegrationCheckIntervalInvalid,
            "integration_check_interval_hours must be null or within 24..=720",
        ));
    }
    let updated: Option<(Option<i32>, i64)> = sqlx::query_as(
        "UPDATE checklist.installation
         SET integration_check_interval_hours = $1,
             integration_settings_revision = integration_settings_revision + 1
         WHERE singleton AND integration_settings_revision = $2
         RETURNING integration_check_interval_hours, integration_settings_revision::bigint",
    )
    .bind(check_interval_hours)
    .bind(expected_revision)
    .fetch_optional(&mut *db)
    .await?;
    match updated {
        Some((interval, rev)) => Ok(InstallationIntegrationSettings {
            check_interval_hours: interval,
            settings_revision: rev,
        }),
        None => {
            let current = get_installation_settings(db).await?;
            Err(IntegrationStoreError::RevisionConflict {
                current_revision: current.settings_revision,
            })
        }
    }
}
