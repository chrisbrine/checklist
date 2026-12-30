//! Authenticated scoped AEAD cursor helpers shared by store projection crates.

use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn binding_hash(scope: &Value) -> Result<String, Error> {
    Ok(Digest::canonical(scope)?.to_string())
}

/// Seal a non-negative page offset bound to the caller/project/grant scope.
pub fn seal_offset(key: &[u8; 32], scope: &Value, offset: i64) -> Result<String, Error> {
    let binding = binding_hash(scope)?;
    checklist_store_core::cursors::seal_page(offset, &binding, now_epoch(), key)
}

/// Open and verify a previously sealed page offset against the current scope.
pub fn open_offset(key: &[u8; 32], scope: &Value, token: &str) -> Result<i64, Error> {
    let binding = binding_hash(scope)?;
    checklist_store_core::cursors::open_page(token, &binding, now_epoch(), key)
}

/// Seal a small JSON value (<= 2 KiB) bound to the caller/project/grant scope.
pub fn seal_json(key: &[u8; 32], scope: &Value, value: &Value) -> Result<String, Error> {
    let binding = binding_hash(scope)?;
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Conflict)?;
    checklist_store_core::cursors::seal_payload(&bytes, &binding, now_epoch(), key)
}

/// Open and deserialize a previously sealed JSON value against the current scope.
pub fn open_json(key: &[u8; 32], scope: &Value, token: &str) -> Result<Value, Error> {
    let binding = binding_hash(scope)?;
    let bytes = checklist_store_core::cursors::open_payload(token, &binding, now_epoch(), key)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::CursorReset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scoped_json_cursor_round_trips_and_rejects_wrong_scope() {
        let key = [7u8; 32];
        let scope_a = json!({"project": "p1", "triage": "t1", "grant": 1});
        let scope_b = json!({"project": "p2", "triage": "t1", "grant": 1});
        let token = seal_json(&key, &scope_a, &json!({"seq": 42})).unwrap();
        let opened = open_json(&key, &scope_a, &token).unwrap();
        assert_eq!(opened["seq"], 42);
        assert!(matches!(
            open_json(&key, &scope_b, &token),
            Err(Error::CursorReset)
        ));
    }
}
