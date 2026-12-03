//! Immutable source archive facts shared by capture and review.
mod archive;
mod registration;

pub use archive::{ArchiveHold, CaptureTarget, VerifiedArchive, hold_record, load_record};
pub use registration::{METHOD, PreparedRegistration, Registration};

use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use uuid::Uuid;

pub const FORMAT: &str = "checklist-source/1";

fn rule(code: &'static str) -> ReadError {
    ReadError::Rule(code, json!({}))
}

fn object_error(error: checklist_object_operations::versions::Error) -> ReadError {
    match error {
        checklist_object_operations::versions::Error::Store(error) => error.into(),
        _ => rule("EVIDENCE_STALE"),
    }
}

fn exact_fields(value: &Value, fields: &[&str]) -> Result<(), Error> {
    if value.as_object().is_some_and(|object| {
        object.len() == fields.len() && fields.iter().all(|field| object.contains_key(*field))
    }) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn id(value: &Value) -> Result<String, Error> {
    value
        .as_str()
        .filter(|id| identifier_valid(id))
        .map(str::to_owned)
        .ok_or(Error::InvalidInput)
}

fn positive(value: &Value) -> Result<i64, Error> {
    value
        .as_i64()
        .filter(|value| (1..=9_007_199_254_740_991).contains(value))
        .ok_or(Error::InvalidInput)
}

fn uuid(value: &Value) -> Result<Uuid, Error> {
    let value = value.as_str().ok_or(Error::InvalidInput)?;
    let uuid = Uuid::parse_str(value).map_err(|_| Error::InvalidInput)?;
    if uuid.is_nil() || uuid.to_string() != value {
        return Err(Error::InvalidInput);
    }
    Ok(uuid)
}

fn sha(value: &Value) -> Result<Digest, Error> {
    serde_json::from_value(value.clone()).map_err(|_| Error::InvalidInput)
}

/// Require the source fingerprint as well as the ID at submission. Imported
/// descriptors keep their previous exact-ID behavior.
pub fn validate_submission(reference: &Value, record: &Value) -> Result<(), ReadError> {
    if record["format"] == FORMAT {
        if exact_fields(reference, &["capture_id", "sha256"]).is_err() {
            return Err(rule("INVALID_INPUT"));
        }
        if reference["sha256"] != record["sha256"]
            || reference["capture_id"] != record["capture_id"]
        {
            return Err(rule("EVIDENCE_STALE"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_revisions_cannot_round_to_a_different_integer() {
        let max_exact = 9_007_199_254_740_991_i64;
        assert_eq!(positive(&json!(max_exact)).unwrap(), max_exact);
        assert!(positive(&json!(max_exact + 1)).is_err());
    }
}
