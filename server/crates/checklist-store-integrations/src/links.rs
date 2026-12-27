//! CRUD, cursor, health and soft-removal transactions for `checklist.integration_links` (§2.1 #2).

mod row;

pub(crate) use row::{LinkRow, decode_link_row, link_columns};
pub use row::{
    list_active_links, list_all_non_removed_links, load_link_webhook_secret,
    set_link_webhook_secret,
};
use row::{
    map_scope_conflict, validate_create_link, validate_edit_preconditions, validate_link_fields,
};

use checklist_integration_core::{
    ExternalVisibility, IntegrationReasonCode, LinkCursorState, LinkFilterConfig, StartMode,
};
use checklist_store_projects::new_id;
use serde_json::Value;
use sqlx::PgConnection;

use crate::codec::{enum_to_wire, normalize_host};
use crate::error::IntegrationStoreError;
use crate::types::{EpicMode, IntegrationLinkRecord, LinkHealthState};

/// Input for creating a new `integration_links` row.
#[derive(Clone, Debug)]
pub struct CreateLinkInput {
    pub project_id: String,
    pub connection_id: String,
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub scope_display: String,
    pub visibility: ExternalVisibility,
    pub created_by: String,
    pub epic_mode: EpicMode,
    pub epic_id: Option<String>,
    pub epic_name_template: Option<String>,
    pub triage_id: Option<String>,
    pub filters: LinkFilterConfig,
    pub start_mode: StartMode,
    pub per_run_cap: i32,
    pub activity_notes_enabled: bool,
    pub write_back_config: Value,
    pub webhook_secret_ciphertext: Option<Vec<u8>>,
}

/// Revision-checked edits permitted on an existing link (§7.2).
#[derive(Clone, Debug)]
pub struct EditLinkInput {
    pub id: String,
    pub expected_revision: i64,
    pub epic_mode: Option<EpicMode>,
    pub epic_id: Option<Option<String>>,
    pub epic_name_template: Option<Option<String>>,
    pub filters: Option<LinkFilterConfig>,
    pub start_mode: Option<StartMode>,
    pub write_back_config: Option<Value>,
    pub activity_notes_enabled: Option<bool>,
    pub per_run_cap: Option<i32>,
}

/// Result of soft-removing a link (§2.1 #2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoveLinkOutcome {
    pub link: IntegrationLinkRecord,
    pub actions_canceled: u64,
}

/// Create a new link enforcing one-external-scope-to-one-project uniqueness (§2.1 #2).
pub async fn create_link(
    db: &mut PgConnection,
    input: &CreateLinkInput,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    create_link_with_id(db, &new_id(), input).await
}

/// Create a new link with a caller-supplied primary key ID (used when pre-binding webhook AAD).
pub async fn create_link_with_id(
    db: &mut PgConnection,
    id: &str,
    input: &CreateLinkInput,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    validate_create_link(db, input).await?;
    crate::restore::stamp_incarnation_if_absent(db).await?;
    let filters = serde_json::to_value(&input.filters)
        .map_err(|_| IntegrationStoreError::invalid("invalid filters"))?;
    let only_new = input.start_mode == StartMode::OnlyNew;
    let res = sqlx::query_as::<_, LinkRow>(concat!(
        "INSERT INTO checklist.integration_links (
             id, connection_id, provider_id, host, external_scope, scope_display,
             visibility, project_id, epic_mode, epic_id, epic_name_template, triage_id,
             filters, start_mode, start_mode_locked, initial_cutoff_at,
             write_back_config, activity_notes_enabled, per_run_cap,
             webhook_secret_ciphertext, state, health_state, last_error_code,
             cursor_state, last_run_summary, revision,
             created_at, created_by, updated_at, removed_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
             $13, $14, false, CASE WHEN $15 THEN statement_timestamp() END,
             $16, $17, $18, $19, 'active', 'healthy', NULL,
             '{}'::jsonb, NULL, 1, statement_timestamp(), $20, statement_timestamp(), NULL
         ) RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(&input.connection_id)
    .bind(&input.provider_id)
    .bind(normalize_host(&input.host))
    .bind(input.external_scope.trim())
    .bind(input.scope_display.trim())
    .bind(enum_to_wire(&input.visibility)?)
    .bind(&input.project_id)
    .bind(enum_to_wire(&input.epic_mode)?)
    .bind(input.epic_id.as_deref())
    .bind(input.epic_name_template.as_deref())
    .bind(input.triage_id.as_deref())
    .bind(filters)
    .bind(enum_to_wire(&input.start_mode)?)
    .bind(only_new)
    .bind(&input.write_back_config)
    .bind(input.activity_notes_enabled)
    .bind(input.per_run_cap)
    .bind(input.webhook_secret_ciphertext.as_deref())
    .bind(&input.created_by)
    .fetch_one(db)
    .await;
    map_scope_conflict(res, input)
}

/// Fetch one link by primary key.
pub async fn get_link(
    db: &mut PgConnection,
    id: &str,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_link_row(row)
}

/// List non-removed links for one project (`integration_links_project_idx`).
pub async fn list_links_for_project(
    db: &mut PgConnection,
    project_id: &str,
) -> Result<Vec<IntegrationLinkRecord>, IntegrationStoreError> {
    let rows = sqlx::query_as::<_, LinkRow>(concat!(
        "SELECT ",
        link_columns!(),
        " FROM checklist.integration_links
          WHERE project_id = $1 AND removed_at IS NULL ORDER BY id"
    ))
    .bind(project_id)
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_link_row).collect()
}

/// Revision-checked edit of mutable link configuration (§7.2).
pub async fn edit_link(
    db: &mut PgConnection,
    input: &EditLinkInput,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let current = get_link(db, &input.id).await?;
    validate_edit_preconditions(&current, input)?;
    let epic_mode = input.epic_mode.unwrap_or(current.epic_mode);
    let epic_id = input.epic_id.clone().unwrap_or(current.epic_id);
    let epic_template = input
        .epic_name_template
        .clone()
        .unwrap_or(current.epic_name_template);
    let per_run_cap = input.per_run_cap.unwrap_or(current.per_run_cap);
    validate_link_fields(epic_mode, epic_id.as_deref(), per_run_cap)?;
    let filters = serde_json::to_value(input.filters.as_ref().unwrap_or(&current.filters))
        .map_err(|_| IntegrationStoreError::invalid("invalid filters"))?;
    let start_mode = input.start_mode.unwrap_or(current.start_mode);
    let notes_enabled = input
        .activity_notes_enabled
        .unwrap_or(current.activity_notes_enabled);
    let write_back = input
        .write_back_config
        .as_ref()
        .unwrap_or(&current.write_back_config);
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "UPDATE checklist.integration_links
         SET epic_mode = $3, epic_id = $4, epic_name_template = $5, filters = $6,
             start_mode = $7,
             initial_cutoff_at = CASE
                 WHEN $7 <> 'only_new' THEN NULL
                 WHEN start_mode = $7 THEN COALESCE(initial_cutoff_at, created_at)
                 ELSE created_at END,
             write_back_config = $8, activity_notes_enabled = $9,
             per_run_cap = $10, revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND revision = $2 AND removed_at IS NULL
           AND (NOT start_mode_locked OR start_mode = $7)
         RETURNING ",
        link_columns!()
    ))
    .bind(&input.id)
    .bind(input.expected_revision)
    .bind(enum_to_wire(&epic_mode)?)
    .bind(epic_id.as_deref())
    .bind(epic_template.as_deref())
    .bind(filters)
    .bind(enum_to_wire(&start_mode)?)
    .bind(write_back)
    .bind(notes_enabled)
    .bind(per_run_cap)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::RevisionConflict {
        current_revision: current.revision,
    })?;
    decode_link_row(row)
}

/// Update per-link health without mutating account-wide connection health (§2.1 #1–#2).
pub async fn set_link_health(
    db: &mut PgConnection,
    id: &str,
    health_state: LinkHealthState,
    last_error_code: Option<IntegrationReasonCode>,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "UPDATE checklist.integration_links
         SET health_state = $2, last_error_code = $3, updated_at = clock_timestamp()
         WHERE id = $1 AND removed_at IS NULL
         RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(enum_to_wire(&health_state)?)
    .bind(last_error_code.map(|r| r.as_str()))
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_link_row(row)
}

/// Persist cursor and run summary (masked columns hit the L3 unchanged-shape fast path).
pub async fn update_link_cursor(
    db: &mut PgConnection,
    id: &str,
    cursor_state: &LinkCursorState,
    last_run_summary: Option<&Value>,
    lock_start_mode: bool,
) -> Result<IntegrationLinkRecord, IntegrationStoreError> {
    let cursor = serde_json::to_value(cursor_state)
        .map_err(|_| IntegrationStoreError::invalid("invalid cursor_state"))?;
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "UPDATE checklist.integration_links
         SET cursor_state = $2,
             last_run_summary = COALESCE($3, last_run_summary),
             start_mode_locked = start_mode_locked OR $4,
             updated_at = clock_timestamp()
         WHERE id = $1 AND removed_at IS NULL
         RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(cursor)
    .bind(last_run_summary)
    .bind(lock_start_mode)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_link_row(row)
}

/// Soft-remove a link: clear webhook secret, cancel pending outbox rows, preserve tickets & external_items.
pub async fn remove_link(
    db: &mut PgConnection,
    id: &str,
    expected_revision: i64,
) -> Result<RemoveLinkOutcome, IntegrationStoreError> {
    let current = get_link(db, id).await?;
    if current.removed_at.is_some() {
        return Err(IntegrationStoreError::NotFound);
    }
    if current.revision != expected_revision {
        return Err(IntegrationStoreError::RevisionConflict {
            current_revision: current.revision,
        });
    }
    let row = sqlx::query_as::<_, LinkRow>(concat!(
        "UPDATE checklist.integration_links
         SET removed_at = clock_timestamp(), webhook_secret_ciphertext = NULL,
             revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND revision = $2 AND removed_at IS NULL
         RETURNING ",
        link_columns!()
    ))
    .bind(id)
    .bind(expected_revision)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(IntegrationStoreError::RevisionConflict {
        current_revision: current.revision,
    })?;

    let actions_canceled = sqlx::query(
        "UPDATE checklist.integration_actions
         SET state = 'canceled_disconnect', completed_at = clock_timestamp(),
             updated_at = clock_timestamp()
         WHERE link_id = $1 AND state = 'pending'",
    )
    .bind(id)
    .execute(&mut *db)
    .await?
    .rows_affected();

    Ok(RemoveLinkOutcome {
        link: decode_link_row(row)?,
        actions_canceled,
    })
}
