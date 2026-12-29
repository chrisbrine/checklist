//! Read and listing queries for `checklist.integration_connections`.
use crate::{
    codec::enum_to_wire,
    error::IntegrationStoreError,
    types::{ConnectionRecord, ConnectionState, CredentialStorage},
};
use sqlx::PgConnection;
use time::OffsetDateTime;

use super::row::conn_columns;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredCiphertextMeta {
    pub ciphertext: Vec<u8>,
    pub key_version: i16,
    pub expires_at: Option<OffsetDateTime>,
}
pub async fn get_connection(
    db: &mut PgConnection,
    id: &str,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    sqlx::query_as::<_, ConnectionRecord>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)
}
pub(crate) fn decode_credential_storage(
    ciphertext: Option<Vec<u8>>,
    key_version: Option<i16>,
    vault_name: Option<String>,
) -> Result<Option<CredentialStorage>, IntegrationStoreError> {
    match (ciphertext, key_version, vault_name) {
        (Some(ciphertext), Some(key_version), None) => Ok(Some(CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        })),
        (None, None, Some(vault_secret_name)) => {
            Ok(Some(CredentialStorage::VaultSecret { vault_secret_name }))
        }
        (None, None, None) => Ok(None),
        _ => Err(IntegrationStoreError::conflict(
            "invalid stored credential XOR state",
        )),
    }
}
pub async fn load_connection_credential(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<CredentialStorage>, IntegrationStoreError> {
    let (ct, kv, vault): (Option<Vec<u8>>, Option<i16>, Option<String>) = sqlx::query_as(
        "SELECT credential_ciphertext, credential_key_version, vault_secret_name
         FROM checklist.integration_connections WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_credential_storage(ct, kv, vault)
}
type CiphertextRow = (Option<Vec<u8>>, Option<i16>, Option<OffsetDateTime>);
pub async fn load_connection_ciphertext_meta(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<StoredCiphertextMeta>, IntegrationStoreError> {
    let row: Option<CiphertextRow> = sqlx::query_as(
        "SELECT credential_ciphertext, credential_key_version, expires_at \
         FROM checklist.integration_connections WHERE id = $1 AND state <> 'revoked' AND credential_kind = 'oauth_token'",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(c, k, e)| {
        Some(StoredCiphertextMeta {
            ciphertext: c?,
            key_version: k?,
            expires_at: e,
        })
    }))
}
pub async fn rotate_connection_credential(
    db: &mut PgConnection,
    id: &str,
    expected_ciphertext: &[u8],
    new_ciphertext: &[u8],
    new_key_version: i16,
    new_expires_at: Option<OffsetDateTime>,
) -> Result<bool, IntegrationStoreError> {
    if expected_ciphertext.is_empty() || new_ciphertext.is_empty() || new_key_version <= 0 {
        return Err(IntegrationStoreError::invalid(
            "ciphertext and key_version > 0 required",
        ));
    }
    let res = sqlx::query(
        "UPDATE checklist.integration_connections \
         SET credential_ciphertext = $2, credential_key_version = $3, expires_at = $4, updated_at = clock_timestamp() \
         WHERE id = $1 AND state <> 'revoked' AND credential_kind = 'oauth_token' AND credential_ciphertext = $5",
    )
    .bind(id)
    .bind(new_ciphertext)
    .bind(new_key_version)
    .bind(new_expires_at)
    .bind(expected_ciphertext)
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}
pub async fn get_connections_by_ids(
    db: &mut PgConnection,
    ids: &[String],
) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, ConnectionRecord>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections WHERE id = ANY($1) ORDER BY state, updated_at DESC, id"
    ))
    .bind(ids)
    .fetch_all(db)
    .await?)
}
pub async fn list_all_connections(
    db: &mut PgConnection,
    provider_id: Option<&str>,
    state: Option<ConnectionState>,
) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
    list_connections_inner(db, provider_id, state, None).await
}
pub async fn has_eligible_active_link(
    db: &mut PgConnection,
) -> Result<bool, IntegrationStoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.integration_links l
         JOIN checklist.integration_connections c ON c.id = l.connection_id
         WHERE l.state = 'active' AND l.removed_at IS NULL AND c.state = 'active')",
    )
    .fetch_one(db)
    .await?)
}
pub async fn list_connections(
    db: &mut PgConnection,
    provider_id: Option<&str>,
    state: Option<ConnectionState>,
    limit: i64,
) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
    list_connections_inner(db, provider_id, state, Some(limit.clamp(1, 200))).await
}
const LIST_BY_PROVIDER_STATE_SQL: &str = concat!(
    "SELECT ",
    conn_columns!(),
    " FROM checklist.integration_connections WHERE provider_id = $1 AND state = $2 ORDER BY id LIMIT $3"
);
const LIST_BY_STATE_SQL: &str = concat!(
    "SELECT ",
    conn_columns!(),
    " FROM checklist.integration_connections WHERE state = $1 ORDER BY updated_at DESC, id LIMIT $2"
);
const LIST_BY_PROVIDER_SQL: &str = concat!(
    "SELECT ",
    conn_columns!(),
    " FROM checklist.integration_connections WHERE provider_id = $1 ORDER BY state, id LIMIT $2"
);
const LIST_ALL_SQL: &str = concat!(
    "SELECT ",
    conn_columns!(),
    " FROM checklist.integration_connections ORDER BY state, updated_at DESC, id LIMIT $1"
);
async fn list_connections_inner(
    db: &mut PgConnection,
    provider_id: Option<&str>,
    state: Option<ConnectionState>,
    limit: Option<i64>,
) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
    let q = match (provider_id, state) {
        (Some(p), Some(st)) => sqlx::query_as(LIST_BY_PROVIDER_STATE_SQL)
            .bind(p)
            .bind(enum_to_wire(&st)?)
            .bind(limit),
        (None, Some(st)) => sqlx::query_as(LIST_BY_STATE_SQL)
            .bind(enum_to_wire(&st)?)
            .bind(limit),
        (Some(p), None) => sqlx::query_as(LIST_BY_PROVIDER_SQL).bind(p).bind(limit),
        (None, None) => sqlx::query_as(LIST_ALL_SQL).bind(limit),
    };
    Ok(q.fetch_all(db).await?)
}
