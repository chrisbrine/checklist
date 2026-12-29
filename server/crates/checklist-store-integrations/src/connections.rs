//! CRUD, health and revocation transactions for `checklist.integration_connections` (§2.1 #1).
mod oauth_clients;
mod queries;
mod row;
use crate::{
    codec::{enum_to_wire, normalize_host, require_non_empty},
    error::IntegrationStoreError,
    pending::record_integration_work_mutation,
    types::{ConnectionRecord, ConnectionState, CredentialStorage},
};
use checklist_integration_core::{CredentialKind, IntegrationReasonCode, SetupMethodKind};
use checklist_store_projects::new_id;
pub use oauth_clients::{
    ProviderOAuthCiphertext, RotateOAuthCredentialInput, get_oauth_client_id,
    load_provider_oauth_ciphertext, rotate_oauth_credential, seed_oauth_client_id_if_absent,
    upsert_oauth_client_id,
};
pub(crate) use queries::decode_credential_storage;
pub use queries::{
    StoredCiphertextMeta, get_connection, get_connections_by_ids, has_eligible_active_link,
    list_all_connections, list_connections, load_connection_ciphertext_meta,
    load_connection_credential, rotate_connection_credential,
};
pub(crate) use row::conn_columns;
use row::{
    CredentialColumns, validate_account_health, validate_create_connection, validate_credential,
};
use serde_json::Value;
use sqlx::PgConnection;
use time::OffsetDateTime;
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevokeConnectionOutcome {
    pub connection: ConnectionRecord,
    pub links_marked_no_account: u64,
    pub actions_canceled: u64,
}
pub async fn create_connection(
    db: &mut PgConnection,
    input: &CreateConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    create_connection_with_id(db, &new_id(), input).await
}
pub async fn create_connection_with_id(
    db: &mut PgConnection,
    id: &str,
    input: &CreateConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    require_non_empty(id, "connection_id", 128)?;
    let prepared = validate_create_connection(input)?;
    let conn = sqlx::query_as::<_, ConnectionRecord>(concat!(
        "INSERT INTO checklist.integration_connections (
             id, provider_id, host, account_display, setup_method, credential_kind,
             credential_ciphertext, credential_key_version, vault_secret_name,
             granted_scopes, missing_permissions, permission_summary, state, reason_code,
             expires_at, last_checked_at, revision, created_at, created_by, updated_at, revoked_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
             clock_timestamp(), 1, clock_timestamp(), $16, clock_timestamp(), NULL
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
    record_integration_work_mutation();
    Ok(conn)
}
struct PreparedEdit<'a> {
    account_display: &'a str,
    granted: Value,
    missing: Value,
    summary: &'a str,
    expires_at: Option<OffsetDateTime>,
    last_checked_at: Option<OffsetDateTime>,
}
pub async fn edit_connection(
    db: &mut PgConnection,
    input: &EditConnectionInput,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    let current = get_connection(db, &input.id).await?;
    if current.state == ConnectionState::Revoked {
        return Err(IntegrationStoreError::conflict(
            "cannot edit revoked connection",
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
        None => CredentialColumns::default(),
    };
    let rev_err = IntegrationStoreError::RevisionConflict {
        current_revision: current.revision,
    };
    let updated = apply_connection_edit(db, input, &prepared, creds)
        .await?
        .ok_or(rev_err)?;
    record_integration_work_mutation();
    Ok(updated)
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
    Ok(PreparedEdit {
        account_display,
        granted: encode(&input.granted_scopes, &current.granted_scopes)?,
        missing: encode(&input.missing_permissions, &current.missing_permissions)?,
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
) -> Result<Option<ConnectionRecord>, IntegrationStoreError> {
    let kind = input.credential.as_ref().map(|(kind, _)| *kind);
    let method = kind.map(|k| match k {
        CredentialKind::GithubAppInstallation => SetupMethodKind::AppFlow,
        CredentialKind::VaultReference => SetupMethodKind::VaultReference,
        _ => SetupMethodKind::Token,
    });
    Ok(sqlx::query_as::<_, ConnectionRecord>(concat!(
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
    .bind(&input.id).bind(input.expected_revision).bind(prepared.account_display)
    .bind(kind.is_some()).bind(creds.ciphertext).bind(creds.key_version)
    .bind(creds.vault_secret_name).bind(&prepared.granted).bind(&prepared.missing)
    .bind(prepared.summary).bind(prepared.expires_at).bind(prepared.last_checked_at)
    .bind(kind.as_ref().map(enum_to_wire).transpose()?)
    .bind(method.as_ref().map(enum_to_wire).transpose()?)
    .fetch_optional(db)
    .await?)
}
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
    let updated = sqlx::query_as::<_, ConnectionRecord>(concat!(
        "UPDATE checklist.integration_connections
         SET state = $2, reason_code = $3, missing_permissions = $4,
             last_checked_at = clock_timestamp(), revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND state <> 'revoked' RETURNING ",
        conn_columns!()
    ))
    .bind(id).bind(enum_to_wire(&state)?).bind(reason_code.map(|r| r.as_str())).bind(missing)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    if state == ConnectionState::Active {
        record_integration_work_mutation();
    }
    Ok(updated)
}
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
    let connection = sqlx::query_as::<_, ConnectionRecord>(concat!(
        "UPDATE checklist.integration_connections
         SET state = 'revoked', credential_ciphertext = NULL, credential_key_version = NULL,
             vault_secret_name = NULL, reason_code = NULL, revoked_at = clock_timestamp(),
             revision = revision + 1, updated_at = clock_timestamp()
         WHERE id = $1 AND revision = $2 AND state <> 'revoked' RETURNING ",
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
         SET state = 'canceled_disconnect', lease_owner = NULL, lease_expires_at = NULL,
             completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE connection_id = $1 AND state IN ('pending', 'leased')",
    )
    .bind(id)
    .execute(&mut *db)
    .await?
    .rows_affected();
    Ok(RevokeConnectionOutcome {
        connection,
        links_marked_no_account,
        actions_canceled,
    })
}
