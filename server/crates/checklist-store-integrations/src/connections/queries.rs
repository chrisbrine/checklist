//! Read and listing queries for `checklist.integration_connections`.

use sqlx::PgConnection;

use crate::codec::enum_to_wire;
use crate::error::IntegrationStoreError;
use crate::types::{ConnectionRecord, ConnectionState, CredentialStorage};

use super::row::{ConnectionRow, conn_columns, decode_row};

/// Fetch one connection by primary key (without exposing encrypted ciphertext bytes).
pub async fn get_connection(
    db: &mut PgConnection,
    id: &str,
) -> Result<ConnectionRecord, IntegrationStoreError> {
    let row = sqlx::query_as::<_, ConnectionRow>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(IntegrationStoreError::NotFound)?;
    decode_row(row)
}

/// Load encrypted credential material or vault reference for the internal edge bridge.
pub async fn load_connection_credential(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<CredentialStorage>, IntegrationStoreError> {
    let (ciphertext, key_version, vault_name): (Option<Vec<u8>>, Option<i16>, Option<String>) =
        sqlx::query_as(
            "SELECT credential_ciphertext, credential_key_version, vault_secret_name
             FROM checklist.integration_connections WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(IntegrationStoreError::NotFound)?;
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

/// List connections using indexed state or `(provider_id, state)` queries.
pub async fn list_connections(
    db: &mut PgConnection,
    provider_id: Option<&str>,
    state: Option<ConnectionState>,
    limit: i64,
) -> Result<Vec<ConnectionRecord>, IntegrationStoreError> {
    let limit = limit.clamp(1, 200);
    let rows = match (provider_id, state) {
        (Some(provider), Some(st)) => list_by_provider_state(db, provider, st, limit).await?,
        (None, Some(st)) => list_by_state(db, st, limit).await?,
        (Some(provider), None) => list_by_provider(db, provider, limit).await?,
        (None, None) => list_all(db, limit).await?,
    };
    rows.into_iter().map(decode_row).collect()
}

async fn list_by_provider_state(
    db: &mut PgConnection,
    provider: &str,
    state: ConnectionState,
    limit: i64,
) -> Result<Vec<ConnectionRow>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, ConnectionRow>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections
          WHERE provider_id = $1 AND state = $2 ORDER BY id LIMIT $3"
    ))
    .bind(provider)
    .bind(enum_to_wire(&state)?)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

async fn list_by_state(
    db: &mut PgConnection,
    state: ConnectionState,
    limit: i64,
) -> Result<Vec<ConnectionRow>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, ConnectionRow>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections
          WHERE state = $1 ORDER BY updated_at DESC, id LIMIT $2"
    ))
    .bind(enum_to_wire(&state)?)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

async fn list_by_provider(
    db: &mut PgConnection,
    provider: &str,
    limit: i64,
) -> Result<Vec<ConnectionRow>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, ConnectionRow>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections
          WHERE provider_id = $1 ORDER BY state, id LIMIT $2"
    ))
    .bind(provider)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

async fn list_all(
    db: &mut PgConnection,
    limit: i64,
) -> Result<Vec<ConnectionRow>, IntegrationStoreError> {
    Ok(sqlx::query_as::<_, ConnectionRow>(concat!(
        "SELECT ",
        conn_columns!(),
        " FROM checklist.integration_connections
          ORDER BY state, updated_at DESC, id LIMIT $1"
    ))
    .bind(limit)
    .fetch_all(db)
    .await?)
}
