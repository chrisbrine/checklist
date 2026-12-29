//! CRUD, health and revocation transactions for `checklist.integration_connections` (§2.1 #1).

mod queries;
mod row;

pub use queries::{get_connection, list_connections, load_connection_credential};

use checklist_integration_core::{CredentialKind, IntegrationReasonCode, SetupMethodKind};
use checklist_store_projects::new_id;
use serde_json::Value;
use sqlx::PgConnection;
use time::OffsetDateTime;

use crate::codec::{enum_to_wire, normalize_host, require_non_empty};
use crate::error::IntegrationStoreError;
use crate::types::{ConnectionRecord, ConnectionState, CredentialStorage};
use row::{
    ConnectionRow, CredentialColumns, conn_columns, decode_row, validate_account_health,
    validate_create_connection, validate_credential,
};

/// Input for creating a new `integration_connections` record.
#[derive(Clone, Debug)]
pub struct CreateConnectionInput {
    pub provider_id: String,
    pub host: String,
    pub account_display: String,
    pub setup_method: SetupMethodKind,
    pub credential_kind: CredentialKind,
    pub credential: CredentialStorage,
    pub granted_scopes: Vec<String>,
    pub missing_permissions: Vec<String>,
    pub permission_summary: String,
    pub initial_state: ConnectionState,
    pub reason_code: Option<IntegrationReasonCode>,
    pub expires_at: Option<OffsetDateTime>,
    pub created_by: String,
}

/// Input for updating metadata or rotating credentials on an existing connection.
#[derive(Clone, Debug)]
pub struct EditConnectionInput {
    pub id: String,
    pub expected_revision: i64,
    pub account_display: Option<String>,
    pub credential: Option<(CredentialKind, CredentialStorage)>,
    pub granted_scopes: Option<Vec<String>>,
    pub missing_permissions: Option<Vec<String>>,
    pub permission_summary: Option<String>,
    pub expires_at: Option<Option<OffsetDateTime>>,
    pub last_checked_at: Option<OffsetDateTime>,
}

/// Result of revoking a connection and cascading state to links and outbox actions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevokeConnectionOutcome {
    pub connection: ConnectionRecord,
    pub links_marked_no_account: u64,
    pub actions_canceled: u64,
}

/// Insert a new active or needs-attention integration connection.
pub async fn create_connection(
    db: &mut PgConnection,
    input: &CreateConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    create_connection_with_id(db, &new_id(), input).await
}

/// Insert a new integration connection with a caller-supplied primary key ID.
pub async fn create_connection_with_id(
    db: &mut PgConnection,
    id: &str,
    input: &CreateConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    require_non_empty(id, "connection_id", 128)?;
    let prepared = validate_create_connection(input)?;
    let row = sqlx::query_as::<_, ConnectionRow>(concat!(
        "INSERT INTO checklist.integration_connections (
             id, provider_id, host, account_display, setup_method, credential_kind,
             credential_ciphertext, credential_key_version, vault_secret_name,
             granted_scopes, missing_permissions, permission_summary,
             state, reason_code, expires_at, last_checked_at,
             revision, created_at, created_by, updated_at, revoked_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
             $13, $14, $15, clock_timestamp(), 1, clock_timestamp(), $16, clock_timestamp(), NULL
         ) RETURNING ",
        conn_columns!()
    ))
    .bind(id)
    .bind(&input.provider_id)
    .bind(normalize_host(&input.host))
    .bind(input.account_display.trim())
    .bind(enum_to_wire(&input.setup_method)?)
    .bind(enum_to_wire(&input.credential_kind)?)
    .bind(prepared.creds.ciphertext)
    .bind(prepared.creds.key_version)
    .bind(prepared.creds.vault_secret_name)
    .bind(prepared.granted)
    .bind(prepared.missing)
    .bind(&input.permission_summary)
    .bind(enum_to_wire(&input.initial_state)?)
    .bind(input.reason_code.map(|r| r.as_str()))
    .bind(input.expires_at)
    .bind(&input.created_by)
    .fetch_one(db)
    .await?;
    decode_row(row)
}

struct PreparedEdit<'a> {
    account_display: &'a str,
    granted: Value,
    missing: Value,
    summary: &'a str,
    expires_at: Option<OffsetDateTime>,
    last_checked_at: Option<OffsetDateTime>,
}

/// Revision-checked edit of connection metadata and/or credential rotation.
pub async fn edit_connection(
    db: &mut PgConnection,
    input: &EditConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    let current = get_connection(db, &input.id).await?;
    if current.state == ConnectionState::Revoked {
        return Err(IntegrationStoreError::conflict(
            "cannot edit a revoked connection",
        ));
    }
    if current.revision != input.expected_revision {
        return Err(IntegrationStoreError::RevisionConflict {
            current_revision: current.revision,
        });
    }
    let prepared = prepare_connection_edit(&current, input)?;
    let creds = match &input.credential {
        Some((_, cred)) => validate_credential(cred)?,
        None => CredentialColumns {
            ciphertext: None,
            key_version: None,
            vault_secret_name: None,
        },
    };
    let row = apply_connection_edit(db, input, &prepared, creds)
        .await?
        .ok_or(IntegrationStoreError::RevisionConflict {
            current_revision: current.revision,
        })?;
    decode_row(row)
}

fn prepare_connection_edit<'a>(
    current: &'a ConnectionRecord,
    input: &'a EditConnectionInput,
) -> Result<PreparedEdit<'a>, IntegrationStoreError> {
    let account_display = match input.account_display.as_deref() {
        Some(val) => {
            require_non_empty(val, "account_display", 256)?;
            val.trim()
        }
        None => current.account_display.as_str(),
    };
    let encode = |updated: &Option<Vec<String>>, original: &[String]| {
        serde_json::to_value(updated.as_deref().unwrap_or(original))
            .map_err(|_| IntegrationStoreError::invalid("invalid connection permissions"))
    };
    let granted = encode(&input.granted_scopes, &current.granted_scopes)?;
    let missing = encode(&input.missing_permissions, &current.missing_permissions)?;
    Ok(PreparedEdit {
        account_display,
        granted,
        missing,
        summary: input
            .permission_summary
            .as_deref()
            .unwrap_or(&current.permission_summary),
        expires_at: input.expires_at.unwrap_or(current.expires_at),
        last_checked_at: input.last_checked_at.or(current.last_checked_at),
    })
}

async fn apply_connection_edit(
    db: &mut PgConnection,
    input: &EditConnectionInput,
    prepared: &PreparedEdit<'_>,
    creds: CredentialColumns<'_>,
) -> Result<Option<ConnectionRow>, IntegrationStoreError> {
    let kind = input.credential.as_ref().map(|(kind, _)| *kind);
    let method = kind.map(|k| match k {
        CredentialKind::GithubAppInstallation => SetupMethodKind::AppFlow,
        CredentialKind::VaultReference => SetupMethodKind::VaultReference,
        _ => SetupMethodKind::Token,
    });
    Ok(sqlx::query_as::<_, ConnectionRow>(concat!(
        "UPDATE checklist.integration_connections
         SET account_display = $3,
             credential_ciphertext = CASE WHEN $4 THEN $5 ELSE credential_ciphertext END,
             credential_key_version = CASE WHEN $4 THEN $6 ELSE credential_key_version END,
             vault_secret_name = CASE WHEN $4 THEN $7 ELSE vault_secret_name END,
             granted_scopes = $8, missing_permissions = $9, permission_summary = $10,
             expires_at = $11, last_checked_at = $12,
             credential_kind = COALESCE($13, credential_kind), setup_method = COALESCE($14, setup_method),
             revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND revision = $2 AND state <> 'revoked'
         RETURNING ",
        conn_columns!()
    ))
    .bind(&input.id)
    .bind(input.expected_revision)
    .bind(prepared.account_display)
    .bind(kind.is_some())
    .bind(creds.ciphertext)
    .bind(creds.key_version)
    .bind(creds.vault_secret_name)
    .bind(&prepared.granted)
    .bind(&prepared.missing)
    .bind(prepared.summary)
    .bind(prepared.expires_at)
    .bind(prepared.last_checked_at)
    .bind(kind.as_ref().map(enum_to_wire).transpose()?)
    .bind(method.as_ref().map(enum_to_wire).transpose()?)
    .fetch_optional(db)
    .await?)
}

/// Update account-wide connection health (`active` or `needs_attention` with account-level reason).
pub async fn set_connection_health(
    db: &mut PgConnection,
    id: &str,
    state: ConnectionState,
    reason_code: Option<IntegrationReasonCode>,
    missing_permissions: &[String],
) -> Result<ConnectionRecord, IntegrationStoreError> {
    validate_account_health(state, reason_code)?;
    let missing = serde_json::to_value(missing_permissions)
        .map_err(|_| IntegrationStoreError::invalid("invalid missing_permissions"))?;
    let row = sqlx::query_as::<_, ConnectionRow>(concat!(
        "UPDATE checklist.integration_connections
         SET state = $2, reason_code = $3, missing_permissions = $4,
             last_checked_at = clock_timestamp(),
             revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND state <> 'revoked'
         RETURNING ",
        conn_columns!()
    ))
    .bind(id)
    .bind(enum_to_wire(&state)?)
    .bind(reason_code.map(|r| r.as_str()))
    .bind(missing)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_row(row)
}

/// Revoke a connection: erase ciphertext/vault reference, set active links `no_account`,
/// and cancel pending outbox rows with `canceled_disconnect` (§2.1 #1–#2, §7.2).
pub async fn revoke_connection(
    db: &mut PgConnection,
    id: &str,
    expected_revision: i64,
) -> Result<RevokeConnectionOutcome, IntegrationStoreError> {
    let current = get_connection(db, id).await?;
    if current.revision != expected_revision {
        return Err(IntegrationStoreError::RevisionConflict {
            current_revision: current.revision,
        });
    }
    let row = sqlx::query_as::<_, ConnectionRow>(concat!(
        "UPDATE checklist.integration_connections
         SET state = 'revoked', credential_ciphertext = NULL, credential_key_version = NULL,
             vault_secret_name = NULL, reason_code = NULL, revoked_at = clock_timestamp(),
             revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND revision = $2 AND state <> 'revoked'
         RETURNING ",
        conn_columns!()
    ))
    .bind(id)
    .bind(expected_revision)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(IntegrationStoreError::conflict(
        "connection already revoked or revision changed",
    ))?;

    let links_marked_no_account = sqlx::query(
        "UPDATE checklist.integration_links
         SET state = 'no_account', revision = revision + 1, updated_at = clock_timestamp()
         WHERE connection_id = $1 AND removed_at IS NULL AND state <> 'no_account'",
    )
    .bind(id)
    .execute(&mut *db)
    .await?
    .rows_affected();

    let actions_canceled = sqlx::query(
        "UPDATE checklist.integration_actions
         SET state = 'canceled_disconnect', completed_at = clock_timestamp(),
             updated_at = clock_timestamp()
         WHERE connection_id = $1 AND state = 'pending'",
    )
    .bind(id)
    .execute(&mut *db)
    .await?
    .rows_affected();

    Ok(RevokeConnectionOutcome {
        connection: decode_row(row)?,
        links_marked_no_account,
        actions_canceled,
    })
}
