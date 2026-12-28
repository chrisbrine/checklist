//! Wire string encoding/decoding helpers and deterministic UUIDv5 intake IDs.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

use crate::error::IntegrationStoreError;
use crate::types::ExternalItemIdentity;

const INTAKE_COMMAND_NAMESPACE: Uuid = Uuid::from_bytes([
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
]);

fn col_err(col: &str, err: serde_json::Error) -> sqlx::Error {
    sqlx::Error::ColumnDecode {
        index: col.to_owned(),
        source: Box::new(err),
    }
}

pub(crate) fn col_enum<T: for<'de> Deserialize<'de>>(r: &PgRow, c: &str) -> Result<T, sqlx::Error> {
    serde_json::from_value(Value::String(r.try_get(c)?)).map_err(|e| col_err(c, e))
}

pub(crate) fn col_opt_enum<T: for<'de> Deserialize<'de>>(
    r: &PgRow,
    c: &str,
) -> Result<Option<T>, sqlx::Error> {
    r.try_get::<Option<String>, _>(c)?
        .map(|s| serde_json::from_value(Value::String(s)).map_err(|e| col_err(c, e)))
        .transpose()
}

pub(crate) fn col_json<T: for<'de> Deserialize<'de>>(r: &PgRow, c: &str) -> Result<T, sqlx::Error> {
    serde_json::from_value(r.try_get::<Value, _>(c)?).map_err(|e| col_err(c, e))
}

pub(crate) fn col_opt_json<T: for<'de> Deserialize<'de>>(
    r: &PgRow,
    c: &str,
) -> Result<Option<T>, sqlx::Error> {
    r.try_get::<Option<Value>, _>(c)?
        .map(|v| serde_json::from_value(v).map_err(|e| col_err(c, e)))
        .transpose()
}

pub(crate) fn enum_to_wire<T: Serialize>(value: &T) -> Result<String, IntegrationStoreError> {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => Ok(text),
        _ => Err(IntegrationStoreError::invalid(
            "enum did not encode to string",
        )),
    }
}

pub(crate) fn enum_from_wire<T: for<'de> Deserialize<'de>>(
    raw: &str,
    field: &'static str,
) -> Result<T, IntegrationStoreError> {
    serde_json::from_value(Value::String(raw.to_owned())).map_err(|_| {
        IntegrationStoreError::conflict(format!("invalid {field} stored value: {raw}"))
    })
}

pub(crate) fn validate_provider_id(provider_id: &str) -> Result<(), IntegrationStoreError> {
    let bytes = provider_id.as_bytes();
    let valid_first = bytes
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let valid_rest = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if (1..=64).contains(&bytes.len()) && valid_first && valid_rest {
        Ok(())
    } else {
        Err(IntegrationStoreError::invalid(
            "provider_id must match ^[a-z0-9][a-z0-9_-]{0,63}$",
        ))
    }
}

pub(crate) fn require_non_empty(
    value: &str,
    field: &'static str,
    max_bytes: usize,
) -> Result<(), IntegrationStoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > max_bytes || value.contains('\0') {
        return Err(IntegrationStoreError::invalid(format!(
            "{field} must be 1..={max_bytes} non-NUL UTF-8 bytes"
        )));
    }
    Ok(())
}

pub(crate) fn normalize_host(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}

pub fn deterministic_intake_command_id(
    store_incarnation: Uuid,
    identity: &ExternalItemIdentity,
) -> Uuid {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(INTAKE_COMMAND_NAMESPACE.as_bytes());
    ctx.update(store_incarnation.as_bytes());
    let host = normalize_host(&identity.host);
    for part in [
        identity.provider_id.as_str(),
        host.as_str(),
        identity.external_scope.as_str(),
        identity.external_id.as_str(),
    ] {
        ctx.update(&(part.len() as u32).to_be_bytes());
        ctx.update(part.as_bytes());
    }
    ctx.update(&identity.regression_generation.to_be_bytes());
    let digest = ctx.finish();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
