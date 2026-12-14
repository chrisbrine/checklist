use checklist_domain::{identity::identifier_valid, retention_records::Method};
use checklist_store_core::Error;
use checklist_store_projects::{
    Fault,
    keys::{check_ident, raw_str},
};
use serde_json::Value;

pub fn validate(method: Method, args: &Value) -> Result<(), Fault> {
    let valid_id = |key: &str| args[key].as_str().is_some_and(identifier_valid);
    let fields = allowed_fields(method);
    if args
        .as_object()
        .is_none_or(|args| args.keys().any(|key| !fields.contains(&key.as_str())))
    {
        return Err(Error::InvalidInput.into());
    }
    let valid = match method {
        Method::ArchiveSettings => args["archive_storage"].is_object(),
        Method::CleanupCancel | Method::CleanupRetry | Method::CleanupGet => {
            valid_id("cleanup_job_id")
        }
        Method::CleanupReceipts => valid_receipt_query(args, valid_id),
        Method::Purge => {
            check_task_id(args)?;
            valid_digest(&args["preview_digest"])
        }
        Method::ArchiveWithCleanup => {
            check_task_id(args)?;
            valid_archive_request(args, valid_id)
        }
        _ => {
            check_task_id(args)?;
            true
        }
    };
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidInput.into())
    }
}

fn allowed_fields(method: Method) -> &'static [&'static str] {
    match method {
        Method::PurgePreview => &["task_id", "expected_revision"],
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
    }
}

fn check_task_id(args: &Value) -> Result<(), Fault> {
    check_ident("task_id", raw_str("task_id", &args["task_id"])?)
}

fn valid_digest(value: &Value) -> bool {
    value.as_str().is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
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
    args["cleanup"] == true
        && args.get("action").is_none_or(|value| value == "archive")
        && args
            .get("cleanup_preview_id")
            .is_none_or(|_| valid_id("cleanup_preview_id"))
        && args
            .get("reason")
            .is_none_or(|value| value.as_str().is_some_and(|text| text.len() <= 4000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn malformed_task_id_names_field_across_retention_methods() {
        let digest = "a".repeat(64);
        for (method, mut args) in [
            (Method::PurgePreview, json!({})),
            (Method::Purge, json!({"preview_digest": digest})),
            (Method::ArchivePreview, json!({})),
            (Method::CleanupList, json!({})),
            (Method::ArchiveWithCleanup, json!({"cleanup": true})),
        ] {
            for bad in ["", "bad\nkey"] {
                args["task_id"] = json!(bad);
                match validate(method, &args) {
                    Err(Fault::Rule("INVALID_INPUT", details)) => {
                        assert_eq!(details, json!({"field": "task_id"}), "{method:?}");
                    }
                    other => panic!(
                        "{method:?} {bad:?}: expected field-tagged INVALID_INPUT, got {other:?}"
                    ),
                }
            }
        }
    }
}
