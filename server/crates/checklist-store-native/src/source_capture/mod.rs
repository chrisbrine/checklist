//! Immutable source archive facts shared by capture and review.
mod archive;
mod registration;
mod submission;

pub use archive::{ArchiveHold, ArchiveVerification, CaptureTarget, hold_record, load_record};
pub use registration::{METHOD, PreparedRegistration, Registration};
pub use submission::{bind_capture_revision, validate_binding};

use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use uuid::Uuid;

pub const FORMAT: &str = "checklist-source/1";

fn rule(code: &'static str) -> ReadError {
    ReadError::Rule(code, json!({}))
}

pub(super) async fn stale_capture(
    db: &mut sqlx::PgConnection,
    target: (&str, &str, &str),
    caller: (&str, i64, &str),
    revs: (i64, i64),
) -> ReadError {
    match checklist_store_claim_stale::stale_capture_fault(db, target, caller, revs).await {
        Ok(fault) | Err(fault) => fault.into(),
    }
}

fn stale(reason: &str, expected: Value, actual: Value) -> ReadError {
    Fault::stale_evidence(
        reason,
        expected,
        actual,
        "Run work_source_capture for the current claim. If storage verification fails again, check managed storage.",
    )
    .into()
}

fn object_error(error: checklist_object_operations::versions::Error, object: Uuid) -> ReadError {
    match error {
        checklist_object_operations::versions::Error::Store(error) => error.into(),
        _ => stale(
            "archive_unavailable",
            json!({"object_id":object,"state":"available"}),
            json!({"state":"unavailable"}),
        ),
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

fn relative(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|path| {
            !path.is_empty()
                && path.len() <= 1024
                && !path.contains(['\\', ':'])
                && !path.chars().any(char::is_control)
                && !path.split('/').any(|part| {
                    matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git")
                })
        })
        .ok_or(Error::InvalidInput)
}

/// Require the source fingerprint as well as the ID at submission. Imported
/// descriptors keep their previous exact-ID behavior.
pub fn validate_submission(reference: &Value, record: &Value) -> Result<(), ReadError> {
    if record["format"] == FORMAT {
        if exact_fields(reference, &["capture_id", "sha256"]).is_err() {
            return Err(rule("INVALID_INPUT"));
        }
        if reference["capture_id"] != record["capture_id"] {
            return Err(stale(
                "capture_id_mismatch",
                json!({"capture_id":record["capture_id"].as_str()}),
                json!({"capture_id":reference["capture_id"].as_str()}),
            ));
        }
        let supplied = sha(&reference["sha256"]).ok();
        if supplied.map(|digest| json!(digest)).as_ref() != Some(&record["sha256"]) {
            return Err(stale(
                "digest_mismatch",
                json!({"capture_id":record["capture_id"],"sha256":record["sha256"]}),
                json!({"sha256":supplied}),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::identity::{Origin, encode_secret};

    fn registration_args(capture: Value) -> Value {
        let sha = "a".repeat(64);
        json!({
            "report": {
                "task_id": "task-1",
                "attempt_id": "attempt-1",
                "ticket_revision": 1,
                "attempt_revision": 1,
                "workspace_id": "ws-1",
                "root_fingerprint": sha,
                "object_id": Uuid::new_v4().to_string(),
                "object_version": 1,
                "capture": capture,
            },
            "expires_at": "2026-12-28T23:00:00Z",
            "signature": encode_secret(&[7u8; 64]),
        })
    }

    fn base_capture() -> Value {
        let sha = "b".repeat(64);
        json!({
            "bytes": 128,
            "archive_sha256": sha,
            "sha256": sha,
            "base_revision": "c".repeat(40),
            "index_sha256": sha,
            "git_path": "/usr/bin/git",
            "git_version": "git version 2.47.3",
            "instruction_refs": [],
        })
    }

    #[test]
    fn signed_revisions_cannot_round_to_a_different_integer() {
        let max_exact = 9_007_199_254_740_991_i64;
        assert_eq!(positive(&json!(max_exact)).unwrap(), max_exact);
        assert!(positive(&json!(max_exact + 1)).is_err());
    }

    #[test]
    fn registration_parse_accepts_valid_scoped_relevance_and_rejects_tampered_relevance() {
        let origin = Origin::parse("https://checklist.example").unwrap();
        let cmd = Uuid::new_v4().to_string();
        let admission = format!("v1.{}", encode_secret(&[3u8; 32]));

        // Whole-workspace capture (no relevance) still parses.
        assert!(
            PreparedRegistration::parse(&origin, &registration_args(base_capture()), &cmd, Some(&admission))
                .is_ok()
        );

        // Valid scoped capture parses.
        let mut scoped = base_capture();
        scoped["relevance"] = json!({
            "mode": "scoped",
            "include_paths": ["claim"],
            "captured_file_count": 68,
            "excluded_unrelated_edits": {
                "tracked_changed_count": 2,
                "untracked_count": 3,
                "total_count": 5,
                "sample_paths": ["other/a.txt", "other/b.txt"],
                "sample_truncated": true
            }
        });
        assert!(
            PreparedRegistration::parse(&origin, &registration_args(scoped.clone()), &cmd, Some(&admission))
                .is_ok()
        );

        // Tampered count or wrong mode fails closed.
        let mut bad_count = scoped.clone();
        bad_count["relevance"]["excluded_unrelated_edits"]["total_count"] = json!(99);
        assert!(
            PreparedRegistration::parse(&origin, &registration_args(bad_count), &cmd, Some(&admission))
                .is_err()
        );

        let mut bad_mode = scoped;
        bad_mode["relevance"]["mode"] = json!("whole");
        assert!(
            PreparedRegistration::parse(&origin, &registration_args(bad_mode), &cmd, Some(&admission))
                .is_err()
        );
    }
}
