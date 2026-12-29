//! Row projection, decoding and validation helpers for `checklist.integration_links`.

use checklist_integration_core::{IntegrationRefusalCode, StartMode};
use sqlx::{FromRow, PgConnection, postgres::PgRow};
use time::OffsetDateTime;

use crate::codec::{
    col_enum, col_json, col_opt_enum, normalize_host, require_non_empty, validate_provider_id,
};
use crate::error::{IntegrationStoreError, unique_violation_constraint};
use crate::links::{CreateLinkInput, EditLinkInput};
use crate::types::{ConnectionState, EpicMode, IntegrationLinkRecord};

macro_rules! link_columns {
    () => {
        "id::text, connection_id::text, provider_id, host, external_scope, scope_display,
         visibility, project_id::text, epic_mode, epic_id::text, epic_name_template,
         triage_id::text, filters, start_mode, start_mode_locked, initial_cutoff_at,
         write_back_config, activity_notes_enabled, per_run_cap,
         (webhook_secret_ciphertext IS NOT NULL) AS has_webhook_secret,
         state, health_state, last_error_code, cursor_state, last_run_summary,
         revision::bigint, created_at, created_by, updated_at, removed_at"
    };
}
pub(crate) use link_columns;

#[derive(FromRow)]
struct LinkCore {
    id: String,
    connection_id: String,
    provider_id: String,
    host: String,
    external_scope: String,
    scope_display: String,
    project_id: String,
    epic_id: Option<String>,
    epic_name_template: Option<String>,
    triage_id: Option<String>,
    start_mode_locked: bool,
    initial_cutoff_at: Option<OffsetDateTime>,
    write_back_config: serde_json::Value,
    activity_notes_enabled: bool,
    per_run_cap: i32,
    has_webhook_secret: bool,
    last_run_summary: Option<serde_json::Value>,
    revision: i64,
    created_at: OffsetDateTime,
    created_by: String,
    updated_at: OffsetDateTime,
    removed_at: Option<OffsetDateTime>,
}

impl<'r> FromRow<'r, PgRow> for IntegrationLinkRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        let c = LinkCore::from_row(r)?;
        let start_mode: StartMode = col_enum(r, "start_mode")?;
        Ok(Self {
            id: c.id,
            connection_id: c.connection_id,
            provider_id: c.provider_id,
            host: c.host,
            external_scope: c.external_scope,
            scope_display: c.scope_display,
            visibility: col_enum(r, "visibility")?,
            project_id: c.project_id,
            epic_mode: col_enum(r, "epic_mode")?,
            epic_id: c.epic_id,
            epic_name_template: c.epic_name_template,
            triage_id: c.triage_id,
            filters: col_json(r, "filters")?,
            start_mode,
            start_mode_locked: c.start_mode_locked,
            initial_cutoff_at: (start_mode == StartMode::OnlyNew)
                .then_some(c.initial_cutoff_at.unwrap_or(c.created_at)),
            write_back_config: c.write_back_config,
            activity_notes_enabled: c.activity_notes_enabled,
            per_run_cap: c.per_run_cap,
            has_webhook_secret: c.has_webhook_secret,
            state: col_enum(r, "state")?,
            health_state: col_enum(r, "health_state")?,
            last_error_code: col_opt_enum(r, "last_error_code")?,
            cursor_state: col_json(r, "cursor_state")?,
            last_run_summary: c.last_run_summary,
            revision: c.revision,
            created_at: c.created_at,
            created_by: c.created_by,
            updated_at: c.updated_at,
            removed_at: c.removed_at,
        })
    }
}

pub(super) fn validate_link_fields(
    epic_mode: EpicMode,
    epic_id: Option<&str>,
    per_run_cap: i32,
) -> Result<(), IntegrationStoreError> {
    if !(1..=100).contains(&per_run_cap) {
        return Err(IntegrationStoreError::invalid(
            "per_run_cap must be in 1..=100",
        ));
    }
    if epic_mode == EpicMode::Existing && epic_id.is_none() {
        return Err(IntegrationStoreError::invalid(
            "epic_mode='existing' requires epic_id",
        ));
    }
    Ok(())
}

pub(super) async fn validate_create_link(
    db: &mut PgConnection,
    input: &CreateLinkInput,
) -> Result<(), IntegrationStoreError> {
    validate_provider_id(&input.provider_id)?;
    require_non_empty(&input.host, "host", 255)?;
    require_non_empty(&input.external_scope, "external_scope", 512)?;
    require_non_empty(&input.scope_display, "scope_display", 512)?;
    require_non_empty(&input.created_by, "created_by", 512)?;
    validate_link_fields(input.epic_mode, input.epic_id.as_deref(), input.per_run_cap)?;
    let conn = crate::connections::get_connection(db, &input.connection_id).await?;
    if conn.state == ConnectionState::Revoked {
        return Err(IntegrationStoreError::conflict(
            "cannot link revoked connection",
        ));
    }
    if conn.provider_id != input.provider_id {
        return Err(IntegrationStoreError::invalid("link provider_id mismatch"));
    }
    Ok(())
}

pub(super) fn validate_edit_preconditions(
    current: &IntegrationLinkRecord,
    input: &EditLinkInput,
) -> Result<(), IntegrationStoreError> {
    if current.removed_at.is_some() {
        return Err(IntegrationStoreError::NotFound);
    }
    if current.revision != input.expected_revision {
        return Err(IntegrationStoreError::RevisionConflict {
            current_revision: current.revision,
        });
    }
    if input
        .start_mode
        .is_some_and(|s| current.start_mode_locked && s != current.start_mode)
    {
        return Err(IntegrationStoreError::invalid("start_mode is locked"));
    }
    Ok(())
}

pub(super) fn map_scope_conflict(
    res: Result<IntegrationLinkRecord, sqlx::Error>,
    input: &CreateLinkInput,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    match res {
        Ok(rec) => Ok(rec),
        Err(err)
            if unique_violation_constraint(&err) == Some("integration_links_active_scope_uidx") =>
        {
            Err(IntegrationStoreError::refusal(
                IntegrationRefusalCode::IntegrationScopeAlreadyLinked,
                format!(
                    "scope {}:{}:{} is already linked to a project",
                    input.provider_id,
                    normalize_host(&input.host),
                    input.external_scope.trim()
                ),
            ))
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn list_links_for_projects(
    db: &mut PgConnection,
    project_ids: &[String],
    provider_id: Option<&str>,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = match provider_id {
        Some(provider) => {
            sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
                "SELECT ",
                link_columns!(),
                " FROM checklist.integration_links WHERE project_id = ANY($1) AND provider_id = $2 AND removed_at IS NULL ORDER BY project_id, id"
            ))
            .bind(project_ids)
            .bind(provider)
            .fetch_all(db)
            .await?
        }
        None => {
            sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
                "SELECT ",
                link_columns!(),
                " FROM checklist.integration_links WHERE project_id = ANY($1) AND removed_at IS NULL ORDER BY project_id, id"
            ))
            .bind(project_ids)
            .fetch_all(db)
            .await?
        }
    };
    Ok(rows)
}

pub async fn list_active_links(
    db: &mut PgConnection,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links WHERE state = 'active' AND removed_at IS NULL ORDER BY project_id, id"
    ))
    .fetch_all(db)
    .await?)
}

pub async fn list_all_non_removed_links(
    db: &mut PgConnection,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links WHERE removed_at IS NULL ORDER BY project_id, id"
    ))
    .fetch_all(db)
    .await?)
}

pub async fn set_link_webhook_secret(
    db: &mut PgConnection,
    id: &str,
    ciphertext: Option<&[u8]>,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    sqlx::query_as::<_, IntegrationLinkRecord>(concat!(
        "UPDATE checklist.integration_links SET webhook_secret_ciphertext = $2, updated_at = clock_timestamp()
         WHERE id = $1 AND removed_at IS NULL RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(ciphertext)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)
}

pub async fn load_link_webhook_secret(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<Vec<u8>>, IntegrationStoreError> {
    let row: Option<(Option<Vec<u8>>,)> = sqlx::query_as(
        "SELECT webhook_secret_ciphertext FROM checklist.integration_links WHERE id = $1 AND removed_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(ct,)| ct).filter(|b| !b.is_empty()))
}
