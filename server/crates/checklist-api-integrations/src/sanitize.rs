//! Recursive raw-credential scanner rejecting secret values before admission or logging (§7.1).

use checklist_integration_core::{IntegrationRefusalCode, contains_raw_credential};
use checklist_integration_edge::auth::zeroize_bytes as edge_zeroize_bytes;
use serde_json::{Value, json};

use crate::error::ApiError;

const MAX_SCAN_DEPTH: usize = 64;

/// Overwrite sensitive byte buffers in memory before releasing them.
pub fn zeroize_bytes(bytes: &mut [u8]) {
    edge_zeroize_bytes(bytes);
}

/// Overwrite and clear a sensitive `String` in place without unsafe code.
pub fn zeroize_string(secret: &mut String) {
    let mut owned = std::mem::take(secret).into_bytes();
    edge_zeroize_bytes(&mut owned);
}

/// Recursively scan all strings and keys in `value`, refusing with `400 INTEGRATION_CREDENTIAL_IN_MCP_ARG`.
pub fn reject_raw_credentials_in_json(value: &Value) -> Result<(), ApiError> {
    scan_value(value, "", 0)
}

/// Validate a single optional metadata string for raw secrets.
pub fn reject_raw_credential_str(field: &str, value: &str) -> Result<(), ApiError> {
    if contains_raw_credential(value) {
        return Err(credential_arg_error(field));
    }
    Ok(())
}

fn scan_value(value: &Value, path: &str, depth: usize) -> Result<(), ApiError> {
    if depth > MAX_SCAN_DEPTH {
        return Err(ApiError::invalid_input(Some(path), "JSON nesting too deep"));
    }
    match value {
        Value::String(s) => reject_raw_credential_str(path, s),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| scan_value(v, &format!("{path}[{i}]"), depth + 1)),
        Value::Object(map) => scan_object(map, path, depth),
        _ => Ok(()),
    }
}

fn scan_object(
    map: &serde_json::Map<String, Value>,
    path: &str,
    depth: usize,
) -> Result<(), ApiError> {
    for (k, v) in map {
        if contains_raw_credential(k) {
            return Err(credential_arg_error("arguments"));
        }
        let child = if path.is_empty() {
            k.clone()
        } else {
            format!("{path}.{k}")
        };
        scan_value(v, &child, depth + 1)?;
    }
    Ok(())
}

fn credential_arg_error(field: &str) -> ApiError {
    let name = if field.is_empty() { "arguments" } else { field };
    ApiError::refusal(
        IntegrationRefusalCode::IntegrationCredentialInMcpArg,
        "raw credentials are forbidden in MCP or API arguments; use vault_secret_name or CLI --token-stdin",
        json!({ "field": name }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_all_documented_secret_shapes_at_any_depth_without_echoing_secret() {
        let cases = [
            json!({ "vault_secret_name": "ghp_1234567890abcdefghijklmnopqrstuvwxyz" }),
            json!({ "nested": { "token": "github_pat_11ABCDEF_secretvalue" } }),
            json!({ "items": ["ok", "sntrys_eyJpYXQiOjE3MDAwMDAwMDB9_secret"] }),
            json!({ "header": "Bearer super-secret-token" }),
            json!({ "key": "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----" }),
            json!({ "gitea": "0123456789abcdef0123456789abcdef01234567" }),
        ];
        for case in cases {
            let err = reject_raw_credentials_in_json(&case).unwrap_err();
            assert_eq!(err.status.as_u16(), 400);
            assert_eq!(err.code, "INTEGRATION_CREDENTIAL_IN_MCP_ARG");
            let wire = err.to_error_json().to_string();
            assert!(
                [
                    "ghp_",
                    "github_pat_",
                    "sntrys_",
                    "PRIVATE KEY",
                    "0123456789abcdef"
                ]
                .iter()
                .all(|s| !wire.contains(s))
            );
        }
    }

    #[test]
    fn allows_safe_vault_names_and_handles() {
        let safe = json!({
            "provider_id": "github",
            "vault_secret_name": "CHECKLIST_GITHUB_APP",
            "credential_handle": "handle-stage-test-0001",
            "external_scope": "acme/sudoku",
        });
        assert!(reject_raw_credentials_in_json(&safe).is_ok());
    }
}
