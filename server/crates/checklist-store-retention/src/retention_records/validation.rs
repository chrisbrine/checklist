use checklist_domain::{identity::identifier_valid, retention_records::Method};
use checklist_store_core::Error;
use serde_json::Value;

pub fn validate(method: Method, args: &Value) -> Result<(), Error> {
    let valid_id = |key: &str| args[key].as_str().is_some_and(identifier_valid);
    let fields = match method {
        Method::PurgePreview => &["task_id", "expected_revision"][..],
        Method::Purge => &["task_id", "expected_revision", "preview_digest"],
        Method::ArchivePreview | Method::CleanupList => &["task_id"],
        Method::ArchiveWithCleanup => &[
            "task_id",
            "action",
            "cleanup",
            "cleanup_preview_id",
            "reason",
            "expected_revision",
        ],
        Method::ArchiveSettings => &["archive_storage", "settings_revision", "expected_revision"],
        Method::CleanupGet => &["cleanup_job_id"],
        Method::CleanupReceipts => &["receipt_id", "section", "cursor", "limit"],
        Method::CleanupCancel | Method::CleanupRetry => &["cleanup_job_id", "expected_revision"],
    };
    if args
        .as_object()
        .is_none_or(|args| args.keys().any(|key| !fields.contains(&key.as_str())))
    {
        return Err(Error::InvalidInput);
    }
    let valid = match method {
        Method::ArchiveSettings => args["archive_storage"].is_object(),
        Method::CleanupCancel | Method::CleanupRetry | Method::CleanupGet => {
            valid_id("cleanup_job_id")
        }
        Method::CleanupReceipts => valid_receipt_query(args, valid_id),
        Method::Purge => {
            valid_id("task_id")
                && args["preview_digest"].as_str().is_some_and(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
        }
        Method::ArchiveWithCleanup => valid_archive_request(args, valid_id),
        _ => valid_id("task_id"),
    };
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn valid_receipt_query(args: &Value, valid_id: impl Fn(&str) -> bool) -> bool {
    args.get("receipt_id")
        .is_none_or(|_| valid_id("receipt_id"))
        && args.get("section").is_none_or(|section| {
            args.get("receipt_id").is_some()
                && matches!(
                    section.as_str(),
                    Some("items" | "objects" | "source_build_cache")
                )
        })
        && args
            .get("cursor")
            .is_none_or(|cursor| cursor.as_str().is_some_and(|cursor| cursor.len() <= 512))
        && args
            .get("limit")
            .is_none_or(|limit| limit.as_i64().is_some_and(|n| (1..=50).contains(&n)))
}

fn valid_archive_request(args: &Value, valid_id: impl Fn(&str) -> bool) -> bool {
    valid_id("task_id")
        && args["cleanup"] == true
        && args.get("action").is_none_or(|value| value == "archive")
        && args
            .get("cleanup_preview_id")
            .is_none_or(|_| valid_id("cleanup_preview_id"))
        && args
            .get("reason")
            .is_none_or(|value| value.as_str().is_some_and(|text| text.len() <= 4000))
}
