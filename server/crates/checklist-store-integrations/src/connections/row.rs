//! Row projection, decoding and validation helpers for `integration_connections`.

use checklist_integration_core::{
    IntegrationReasonCode, IntegrationRefusalCode, contains_raw_credential,
};
use serde_json::Value;
use sqlx::FromRow;
use time::OffsetDateTime;

use crate::codec::{enum_from_wire, require_non_empty, validate_provider_id};
use crate::connections::CreateConnectionInput;
use crate::error::IntegrationStoreError;
use crate::types::{ConnectionRecord, ConnectionState, CredentialStorage};

#[derive(FromRow)]
pub(super) struct ConnectionRow {
    id: String,
    provider_id: String,
    host: String,
    account_display: String,
    setup_method: String,
    credential_kind: String,
    has_ciphertext: bool,
    credential_key_version: Option<i16>,
    vault_secret_name: Option<String>,
    granted_scopes: Value,
    missing_permissions: Value,
    permission_summary: String,
    state: String,
    reason_code: Option<String>,
    expires_at: Option<OffsetDateTime>,
    last_checked_at: Option<OffsetDateTime>,
    revision: i64,
    created_at: OffsetDateTime,
    created_by: String,
    updated_at: OffsetDateTime,
    revoked_at: Option<OffsetDateTime>,
}

macro_rules! conn_columns {
    () => {
        "id::text, provider_id, host, account_display, setup_method, credential_kind,
         (credential_ciphertext IS NOT NULL) AS has_ciphertext, credential_key_version,
         vault_secret_name, granted_scopes, missing_permissions, permission_summary,
         state, reason_code, expires_at, last_checked_at, revision::bigint,
         created_at, created_by, updated_at, revoked_at"
    };
}
pub(super) use conn_columns;

pub(super) fn decode_row(row: ConnectionRow) -> Result<ConnectionRecord, IntegrationStoreError> {
    let reason_code = row
        .reason_code
        .as_deref()
        .map(|code| enum_from_wire(code, "reason_code"))
        .transpose()?;
    let granted_scopes: Vec<String> = serde_json::from_value(row.granted_scopes)
        .map_err(|_| IntegrationStoreError::conflict("invalid granted_scopes jsonb"))?;
    let missing_permissions: Vec<String> = serde_json::from_value(row.missing_permissions)
        .map_err(|_| IntegrationStoreError::conflict("invalid missing_permissions jsonb"))?;
    Ok(ConnectionRecord {
        id: row.id,
        provider_id: row.provider_id,
        host: row.host,
        account_display: row.account_display,
        setup_method: enum_from_wire(&row.setup_method, "setup_method")?,
        credential_kind: enum_from_wire(&row.credential_kind, "credential_kind")?,
        has_ciphertext: row.has_ciphertext,
        credential_key_version: row.credential_key_version,
        vault_secret_name: row.vault_secret_name,
        granted_scopes,
        missing_permissions,
        permission_summary: row.permission_summary,
        state: enum_from_wire(&row.state, "state")?,
        reason_code,
        expires_at: row.expires_at,
        last_checked_at: row.last_checked_at,
        revision: row.revision,
        created_at: row.created_at,
        created_by: row.created_by,
        updated_at: row.updated_at,
        revoked_at: row.revoked_at,
    })
}

pub(super) struct CredentialColumns<'a> {
    pub ciphertext: Option<&'a [u8]>,
    pub key_version: Option<i16>,
    pub vault_secret_name: Option<&'a str>,
}

pub(super) fn validate_credential(
    credential: &CredentialStorage,
) -> Result<CredentialColumns<'_>, IntegrationStoreError> {
    match credential {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } => {
            if ciphertext.is_empty() || *key_version <= 0 {
                return Err(IntegrationStoreError::invalid(
                    "encrypted credential requires non-empty ciphertext and positive key_version",
                ));
            }
            Ok(CredentialColumns {
                ciphertext: Some(ciphertext.as_slice()),
                key_version: Some(*key_version),
                vault_secret_name: None,
            })
        }
        CredentialStorage::VaultSecret { vault_secret_name } => {
            if contains_raw_credential(vault_secret_name) {
                return Err(IntegrationStoreError::refusal(
                    IntegrationRefusalCode::IntegrationCredentialInMcpArg,
                    "vault_secret_name matched raw credential shape",
                ));
            }
            require_non_empty(vault_secret_name, "vault_secret_name", 255)?;
            Ok(CredentialColumns {
                ciphertext: None,
                key_version: None,
                vault_secret_name: Some(vault_secret_name.trim()),
            })
        }
    }
}

pub(super) fn validate_account_health(
    state: ConnectionState,
    reason_code: Option<IntegrationReasonCode>,
) -> Result<(), IntegrationStoreError> {
    match state {
        ConnectionState::Revoked => Err(IntegrationStoreError::invalid(
            "use revoke_connection to revoke a connection",
        )),
        ConnectionState::Active if reason_code.is_some() => Err(IntegrationStoreError::invalid(
            "active connection cannot retain an account reason_code",
        )),
        ConnectionState::NeedsAttention => match reason_code {
            Some(code) if code.is_account_level() => Ok(()),
            _ => Err(IntegrationStoreError::invalid(
                "needs_attention connection requires an account-level reason_code",
            )),
        },
        ConnectionState::Active => Ok(()),
    }
}

pub(super) struct PreparedCreate<'a> {
    pub creds: CredentialColumns<'a>,
    pub granted: Value,
    pub missing: Value,
}

pub(super) fn validate_create_connection(
    input: &CreateConnectionInput,
) -> Result<PreparedCreate<'_>, IntegrationStoreError> {
    validate_provider_id(&input.provider_id)?;
    require_non_empty(&input.host, "host", 255)?;
    require_non_empty(&input.account_display, "account_display", 256)?;
    require_non_empty(&input.created_by, "created_by", 512)?;
    validate_account_health(input.initial_state, input.reason_code)?;
    let creds = validate_credential(&input.credential)?;
    let granted = serde_json::to_value(&input.granted_scopes)
        .map_err(|_| IntegrationStoreError::invalid("invalid granted_scopes"))?;
    let missing = serde_json::to_value(&input.missing_permissions)
        .map_err(|_| IntegrationStoreError::invalid("invalid missing_permissions"))?;
    Ok(PreparedCreate {
        creds,
        granted,
        missing,
    })
}
