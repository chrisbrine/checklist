//! Durable per-provider public OAuth device-flow client IDs and ciphertext fallback (`CL-1041`).
use crate::codec::{require_non_empty, validate_provider_id};
use crate::error::IntegrationStoreError;
use sqlx::PgConnection;
use time::OffsetDateTime;
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderOAuthCiphertext {
    pub connection_id: String,
    pub ciphertext: Vec<u8>,
    pub key_version: i16,
}
pub struct RotateOAuthCredentialInput<'a> {
    pub connection_id: &'a str,
    pub provider_id: &'a str,
    pub expected_ciphertext: &'a [u8],
    pub new_ciphertext: &'a [u8],
    pub new_key_version: i16,
    pub new_expires_at: Option<OffsetDateTime>,
    pub oauth_client_id: Option<&'a str>,
}
fn validate_public_oauth_client_id(raw: &str) -> Result<&str, IntegrationStoreError> {
    let ok = (8..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    ok.then_some(raw).ok_or_else(|| {
        IntegrationStoreError::invalid(
            "oauth client_id must be 8..=64 ASCII letters, digits, '-' or '.'",
        )
    })
}
fn validate_write<'a>(p: &str, c: &str, u: &'a str) -> Result<&'a str, IntegrationStoreError> {
    validate_provider_id(p)?;
    validate_public_oauth_client_id(c)?;
    require_non_empty(u, "updated_by", 512)?;
    Ok(u.trim())
}
pub async fn get_oauth_client_id(
    db: &mut PgConnection,
    provider_id: &str,
) -> Result<Option<String>, IntegrationStoreError> {
    validate_provider_id(provider_id)?;
    Ok(sqlx::query_scalar(
        "SELECT client_id FROM checklist.integration_oauth_clients WHERE provider_id = $1",
    )
    .bind(provider_id)
    .fetch_optional(db)
    .await?)
}
pub async fn upsert_oauth_client_id(
    db: &mut PgConnection,
    provider_id: &str,
    client_id: &str,
    updated_by: &str,
) -> Result<(), IntegrationStoreError> {
    let actor = validate_write(provider_id, client_id, updated_by)?;
    sqlx::query(
        "INSERT INTO checklist.integration_oauth_clients (provider_id, client_id, updated_at, updated_by) VALUES ($1, $2, clock_timestamp(), $3) \
         ON CONFLICT (provider_id) DO UPDATE SET client_id = EXCLUDED.client_id, updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by",
    )
    .bind(provider_id).bind(client_id).bind(actor).execute(db).await?;
    Ok(())
}
pub async fn seed_oauth_client_id_if_absent(
    db: &mut PgConnection,
    provider_id: &str,
    client_id: &str,
    updated_by: &str,
) -> Result<bool, IntegrationStoreError> {
    let actor = validate_write(provider_id, client_id, updated_by)?;
    let res = sqlx::query(
        "INSERT INTO checklist.integration_oauth_clients (provider_id, client_id, updated_at, updated_by) VALUES ($1, $2, clock_timestamp(), $3) ON CONFLICT (provider_id) DO NOTHING",
    )
    .bind(provider_id).bind(client_id).bind(actor).execute(db).await?;
    Ok(res.rows_affected() == 1)
}
type ProviderCipherRow = (String, Vec<u8>, i16);
fn to_cipher(
    (connection_id, ciphertext, key_version): ProviderCipherRow,
) -> ProviderOAuthCiphertext {
    ProviderOAuthCiphertext {
        connection_id,
        ciphertext,
        key_version,
    }
}
pub async fn load_provider_oauth_ciphertext(
    db: &mut PgConnection,
    provider_id: &str,
    preferred_connection_id: Option<&str>,
) -> Result<Option<ProviderOAuthCiphertext>, IntegrationStoreError> {
    validate_provider_id(provider_id)?;
    if let Some(conn_id) = preferred_connection_id {
        let preferred: Option<ProviderCipherRow> = sqlx::query_as(
            "SELECT id::text, credential_ciphertext, credential_key_version FROM checklist.integration_connections \
             WHERE id = $1 AND provider_id = $2 AND state <> 'revoked' AND credential_kind = 'oauth_token' \
               AND credential_ciphertext IS NOT NULL AND credential_key_version IS NOT NULL",
        )
        .bind(conn_id).bind(provider_id).fetch_optional(&mut *db).await?;
        if let Some(row) = preferred {
            return Ok(Some(to_cipher(row)));
        }
    }
    let fallback: Option<ProviderCipherRow> = sqlx::query_as(
        "SELECT id::text, credential_ciphertext, credential_key_version FROM checklist.integration_connections \
         WHERE provider_id = $1 AND state IN ('active', 'needs_attention') AND credential_kind = 'oauth_token' \
           AND credential_ciphertext IS NOT NULL AND credential_key_version IS NOT NULL ORDER BY updated_at DESC, id LIMIT 1",
    )
    .bind(provider_id).fetch_optional(db).await?;
    Ok(fallback.map(to_cipher))
}
pub async fn rotate_oauth_credential(
    db: &mut PgConnection,
    input: &RotateOAuthCredentialInput<'_>,
) -> Result<bool, IntegrationStoreError> {
    let rotated = super::queries::rotate_connection_credential(
        &mut *db,
        input.connection_id,
        input.expected_ciphertext,
        input.new_ciphertext,
        input.new_key_version,
        input.new_expires_at,
    )
    .await?;
    if rotated
        && let Some(cid) = input.oauth_client_id
        && validate_public_oauth_client_id(cid).is_ok()
    {
        let _ = seed_oauth_client_id_if_absent(
            &mut *db,
            input.provider_id,
            cid,
            "service:oauth-refresh",
        )
        .await?;
    }
    Ok(rotated)
}
