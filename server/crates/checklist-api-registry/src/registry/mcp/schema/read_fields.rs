use super::*;

pub(super) fn read_fields(name: &str) -> CommandFields {
    match name {
        "project_list" => (&["include_archived"], &[]),
        "project_resolve" => (&[], &[]),
        "command_status" => (&["command_id", "project_id"], &["command_id"]),
        "operation_get" => (&["operation_id", "project_id"], &["operation_id"]),
        "operation_wait" => (
            &["operation_id", "project_id", "timeout_seconds"],
            &["operation_id"],
        ),
        "task_get" => (&["project_id", "task_id", "key"], &["project_id"]),
        "task_list" => (
            &["project_id", "cursor", "limit", "archived"],
            &["project_id"],
        ),
        "epic_list" => (
            &["project_id", "epic_id", "key", "cursor", "limit"],
            &["project_id"],
        ),
        "history_list" => (
            &[
                "project_id",
                "task_id",
                "triage_id",
                "epic_id",
                "conversation_id",
                "entity",
                "cursor",
                "limit",
            ],
            &["project_id"],
        ),
        "triage_list" => (
            &[
                "project_id",
                "triage_id",
                "key",
                "fields",
                "include_archived",
            ],
            &["project_id"],
        ),
        _ => read_fields_1(name),
    }
}

fn read_fields_1(name: &str) -> CommandFields {
    match name {
        "work_health_get" | "task_context" => {
            (&["project_id", "task_id"], &["project_id", "task_id"])
        }
        "review_prepare" => (
            &[
                "project_id",
                "task_id",
                "review_request_id",
                "target_manifest_id",
                "gate",
                "provider",
            ],
            &[
                "project_id",
                "task_id",
                "review_request_id",
                "target_manifest_id",
                "gate",
                "provider",
            ],
        ),
        "message_delivery_list" => (
            &["project_id", "message_id", "task_id", "triage_id"],
            &["project_id", "message_id"],
        ),
        "session_inbox" => (&["project_id"], &[]),
        "session_list" => (&["project_id", "task_id"], &["project_id"]),
        "policy_preview" => (&["project_id", "policy", "mode"], &["project_id", "policy"]),
        "batch_get" | "review_batch_inputs" => {
            (&["project_id", "batch_id"], &["project_id", "batch_id"])
        }
        _ => read_fields_2(name),
    }
}

fn read_fields_2(name: &str) -> CommandFields {
    match name {
        "review_context" | "review_request_get" => (
            &[
                "project_id",
                "review_request_id",
                "task_id",
                "target_manifest_id",
                "gate",
            ],
            &["project_id", "review_request_id"],
        ),
        "import_receipt_get" => (&["project_id", "receipt_id"], &["project_id", "receipt_id"]),
        "ticket_cleanup_receipts" => (
            &["project_id", "receipt_id", "section", "cursor", "limit"],
            &["project_id"],
        ),
        "cleanup_job_get" => (
            &["project_id", "cleanup_job_id"],
            &["project_id", "cleanup_job_id"],
        ),
        "cleanup_job_list" => (&["project_id", "task_id"], &["project_id"]),
        "backup_retention_status" => (&["project_id"], &["project_id"]),
        _ => (&["project_id", "revision"], &["project_id"]),
    }
}
