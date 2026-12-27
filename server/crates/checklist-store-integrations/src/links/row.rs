//! Row projection, decoding and validation helpers for `checklist.integration_links`.

use checklist_integration_core::{IntegrationRefusalCode, StartMode};
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;

use crate::codec::{enum_from_wire, normalize_host, require_non_empty, validate_provider_id};
use crate::error::{IntegrationStoreError, unique_violation_constraint};
use crate::links::{CreateLinkInput, EditLinkInput};
use crate::types::{ConnectionState, EpicMode, IntegrationLinkRecord};

#[derive(FromRow)]
pub(crate) struct LinkRow {
    id: String,
    connection_id: String,
    provider_id: String,
    host: String,
    external_scope: String,
    scope_display: String,
    visibility: String,
    project_id: String,
    epic_mode: String,
    epic_id: Option<String>,
    epic_name_template: Option<String>,
    triage_id: Option<String>,
    filters: Value,
    start_mode: String,
    start_mode_locked: bool,
    initial_cutoff_at: Option<OffsetDateTime>,
    write_back_config: Value,
    activity_notes_enabled: bool,
    per_run_cap: i32,
    has_webhook_secret: bool,
    state: String,
    health_state: String,
    last_error_code: Option<String>,
    cursor_state: Value,
    last_run_summary: Option<Value>,
    revision: i64,
    created_at: OffsetDateTime,
    created_by: String,
    updated_at: OffsetDateTime,
    removed_at: Option<OffsetDateTime>,
}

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

pub(crate) fn decode_link_row(
    row: LinkRow,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let last_error_code = row
        .last_error_code
        .as_deref()
        .map(|code| enum_from_wire(code, "last_error_code"))
        .transpose()?;
    let filters = serde_json::from_value(row.filters)
        .map_err(|_| IntegrationStoreError::conflict("invalid filters jsonb"))?;
    let cursor_state = serde_json::from_value(row.cursor_state)
        .map_err(|_| IntegrationStoreError::conflict("invalid cursor_state jsonb"))?;
    let start_mode = enum_from_wire(&row.start_mode, "start_mode")?;
    // Older edits changed the mode without setting or clearing its cutoff.
    let initial_cutoff_at = match start_mode {
        StartMode::OnlyNew => Some(row.initial_cutoff_at.unwrap_or(row.created_at)),
        StartMode::AllOpen => None,
    };
    Ok(IntegrationLinkRecord {
        id: row.id,
        connection_id: row.connection_id,
        provider_id: row.provider_id,
        host: row.host,
        external_scope: row.external_scope,
        scope_display: row.scope_display,
        visibility: enum_from_wire(&row.visibility, "visibility")?,
        project_id: row.project_id,
        epic_mode: enum_from_wire(&row.epic_mode, "epic_mode")?,
        epic_id: row.epic_id,
        epic_name_template: row.epic_name_template,
        triage_id: row.triage_id,
        filters,
        start_mode,
        start_mode_locked: row.start_mode_locked,
        initial_cutoff_at,
        write_back_config: row.write_back_config,
        activity_notes_enabled: row.activity_notes_enabled,
        per_run_cap: row.per_run_cap,
        has_webhook_secret: row.has_webhook_secret,
        state: enum_from_wire(&row.state, "state")?,
        health_state: enum_from_wire(&row.health_state, "health_state")?,
        last_error_code,
        cursor_state,
        last_run_summary: row.last_run_summary,
        revision: row.revision,
        created_at: row.created_at,
        created_by: row.created_by,
        updated_at: row.updated_at,
        removed_at: row.removed_at,
    })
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
            "cannot link a revoked connection",
        ));
    }
    if conn.provider_id != input.provider_id {
        return Err(IntegrationStoreError::invalid(
            "link provider_id must match connection provider_id",
        ));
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
    if let Some(new_start) = input.start_mode
        && current.start_mode_locked
        && new_start != current.start_mode
    {
        return Err(IntegrationStoreError::invalid(
            "start_mode is locked after first check",
        ));
    }
    Ok(())
}

pub(super) fn map_scope_conflict(
    res: Result<LinkRow, sqlx::Error>,
    input: &CreateLinkInput,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    match res {
        Ok(row) => decode_link_row(row),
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

/// List all active links in deterministic `(project_id, id)` order (§3.3 #1).
pub async fn list_active_links(
    db: &mut PgConnection,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    let rows = sqlx::query_as::<_, LinkRow>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links
          WHERE state = 'active' AND removed_at IS NULL ORDER BY project_id, id"
    ))
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_link_row).collect()
}

/// List all non-removed links across all projects (`active`, `paused_restore`, `no_account`).
pub async fn list_all_non_removed_links(
    db: &mut PgConnection,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    let rows = sqlx::query_as::<_, LinkRow>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links
          WHERE removed_at IS NULL ORDER BY project_id, id"
    ))
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_link_row).collect()
}

/// Set or clear a link's opaque AEAD webhook secret ciphertext (never plaintext).
pub async fn set_link_webhook_secret(
    db: &mut PgConnection,
    id: &str,
    ciphertext: Option<&[u8]>,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "UPDATE checklist.integration_links
         SET webhook_secret_ciphertext = $2, updated_at = clock_timestamp()
         WHERE id = $1 AND removed_at IS NULL
         RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(ciphertext)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_link_row(row)
}

/// Load a link's opaque AEAD webhook secret ciphertext for edge HMAC verification.
pub async fn load_link_webhook_secret(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<Vec<u8>>, IntegrationStoreError> {
    let row: Option<(Option<Vec<u8>>,)> = sqlx::query_as(
        "SELECT webhook_secret_ciphertext FROM checklist.integration_links
         WHERE id = $1 AND removed_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(ct,)| ct).filter(|b| !b.is_empty()))
}
