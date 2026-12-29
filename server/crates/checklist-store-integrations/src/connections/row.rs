//! Row projection, decoding and validation helpers for `integration_connections`.

use checklist_integration_core::{
    IntegrationReasonCode, IntegrationRefusalCode, contains_raw_credential,
};
use serde_json::Value;
use sqlx::{FromRow, postgres::PgRow};

use crate::codec::{col_enum, col_json, col_opt_enum, require_non_empty, validate_provider_id};
use crate::connections::CreateConnectionInput;
use crate::error::IntegrationStoreError;
use crate::types::{ConnectionRecord, ConnectionState, CredentialStorage};

macro_rules! conn_columns {
    () => {
        "id::text, provider_id, host, account_display, setup_method, credential_kind,
         (credential_ciphertext IS NOT NULL) AS has_ciphertext, credential_key_version,
         vault_secret_name, granted_scopes, missing_permissions, permission_summary,
         state, reason_code, expires_at, last_checked_at, revision::bigint,
         created_at, created_by, updated_at, revoked_at"
    };
}
pub(crate) use conn_columns;

#[derive(FromRow)]
struct ConnCore {
    id: String,
    provider_id: String,
    host: String,
    account_display: String,
    has_ciphertext: bool,
    credential_key_version: Option<i16>,
    vault_secret_name: Option<String>,
    permission_summary: String,
    expires_at: Option<time::OffsetDateTime>,
    last_checked_at: Option<time::OffsetDateTime>,
    revision: i64,
    created_at: time::OffsetDateTime,
    created_by: String,
    updated_at: time::OffsetDateTime,
    revoked_at: Option<time::OffsetDateTime>,
}

impl<'r> FromRow<'r, PgRow> for ConnectionRecord {
    fn from_row(r: &'r PgRow) -> Result<Self, sqlx::Error> {
        let c = ConnCore::from_row(r)?;
        Ok(Self {
            id: c.id,
            provider_id: c.provider_id,
            host: c.host,
            account_display: c.account_display,
            setup_method: col_enum(r, "setup_method")?,
            credential_kind: col_enum(r, "credential_kind")?,
            has_ciphertext: c.has_ciphertext,
            credential_key_version: c.credential_key_version,
            vault_secret_name: c.vault_secret_name,
            granted_scopes: col_json(r, "granted_scopes")?,
            missing_permissions: col_json(r, "missing_permissions")?,
            permission_summary: c.permission_summary,
            state: col_enum(r, "state")?,
            reason_code: col_opt_enum(r, "reason_code")?,
            expires_at: c.expires_at,
            last_checked_at: c.last_checked_at,
            revision: c.revision,
            created_at: c.created_at,
            created_by: c.created_by,
            updated_at: c.updated_at,
            revoked_at: c.revoked_at,
        })
    }
}

#[derive(Default)]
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
                    "ciphertext and key_version > 0 required",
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
        ConnectionState::Revoked => Err(IntegrationStoreError::invalid("use revoke_connection")),
        ConnectionState::Active if reason_code.is_some() => Err(IntegrationStoreError::invalid(
            "active connection cannot retain reason_code",
        )),
        ConnectionState::NeedsAttention if !reason_code.is_some_and(|c| c.is_account_level()) => {
            Err(IntegrationStoreError::invalid(
                "needs_attention requires account reason_code",
            ))
        }
        ConnectionState::Active | ConnectionState::NeedsAttention => Ok(()),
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
