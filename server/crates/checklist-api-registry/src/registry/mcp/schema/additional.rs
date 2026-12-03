use super::*;

fn additional_commands_0() -> &'static [CommandSchema] {
    &[
        ("codex_thread_start", &["task_id"], &[]),
        ("session_attach_task", &["task_id"], &[]),
        (
            "session_update",
            &["expected_revision"],
            &["state", "observation"],
        ),
        ("policy_propose", &["policy"], &["mode"]),
        (
            "policy_apply",
            &["expected_revision", "reason"],
            &["policy", "mode", "proposal_id", "digest"],
        ),
        (
            "policy_acknowledge",
            &["attempt_id", "claim_token", "reason"],
            &["task_id", "expected_revision"],
        ),
        ("project_icon_clear", &["expected_revision"], &[]),
        (
            "attachment_read",
            &["attachment_id", "representation"],
            &["object_version", "offset", "length"],
        ),
        ("attachment_read_release", &["read_hold_id"], &[]),
        (
            "project_edit",
            &["expected_revision"],
            &["name", "description", "rules", "policy"],
        ),
        (
            "project_archive",
            &["expected_revision"],
            &["action", "reason"],
        ),
        ("epic_create", &["name"], &["description", "purpose"]),
        (
            "epic_edit",
            &["epic_id", "expected_revision"],
            &["name", "purpose", "archived"],
        ),
        (
            "epic_delete",
            &["epic_id", "expected_revision"],
            &["reason"],
        ),
        (
            "status_create",
            &["name"],
            &["category", "color", "sort_order"],
        ),
        (
            "status_edit",
            &["status_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
    ]
}

fn additional_commands_1() -> &'static [CommandSchema] {
    &[
        (
            "status_retire",
            &["status_id", "expected_revision"],
            &["remap_target_status_id", "expected_task_revisions"],
        ),
        ("tag_create", &["name"], &["color", "sort_order"]),
        (
            "tag_edit",
            &["tag_id", "expected_revision"],
            &["name", "color", "sort_order"],
        ),
        ("tag_retire", &["tag_id", "expected_revision"], &[]),
        (
            "task_edit",
            &["task_id", "expected_revision"],
            &[
                "title",
                "brief",
                "status_id",
                "epic_id",
                "kind",
                "readiness",
                "priority",
                "tag_ids",
            ],
        ),
        (
            "task_transition",
            &["task_id", "expected_revision", "status_id"],
            &["reason"],
        ),
        (
            "task_archive",
            &["task_id", "expected_revision"],
            &["action", "cleanup", "cleanup_preview_id", "reason"],
        ),
    ]
}

fn additional_commands_2() -> &'static [CommandSchema] {
    &[
        (
            "task_link",
            &["expected_revision"],
            &[
                "task_id",
                "key",
                "action",
                "relation",
                "target_task_id",
                "relation_id",
                "reason",
            ],
        ),
        (
            "relation_import",
            &["expected_revision"],
            &["relations", "aliases"],
        ),
        ("task_bulk_edit", &["tasks", "changes"], &["preview"]),
        (
            "task_bulk_undo",
            &["tasks", "original_command_id"],
            &["preview"],
        ),
        (
            "work_recover",
            &["task_id", "expected_revision"],
            &["key", "reason"],
        ),
        (
            "work_scope_adjust",
            &["attempt_id", "claim_token", "expected_revision"],
            &["file_scopes", "lane_scopes", "reason"],
        ),
        (
            "work_handoff_offer",
            &["attempt_id", "claim_token", "expected_revision"],
            &[
                "recipient_session_id",
                "reason",
                "file_scopes",
                "lane_scopes",
            ],
        ),
    ]
}

fn additional_commands_3() -> &'static [CommandSchema] {
    &[
        (
            "work_delegate",
            &["attempt_id", "claim_token", "expected_revision"],
            &[
                "recipient_session_id",
                "reason",
                "file_scopes",
                "lane_scopes",
            ],
        ),
        (
            "work_handoff_accept",
            &["handoff_id"],
            &["expected_revision"],
        ),
        (
            "work_child_accept",
            &["delegation_id"],
            &["expected_revision"],
        ),
        (
            "review_draft_save",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "reason",
                "findings",
                "evidence",
                "verdict",
                "expected_revision",
            ],
        ),
        (
            "review_draft_submit",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        ),
    ]
}

fn additional_commands_4() -> &'static [CommandSchema] {
    &[
        (
            "review_evidence_add",
            &["attempt_id", "claim_token", "title", "body"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        ),
        (
            "batch_prepare",
            &["phase"],
            &["members", "triage_id", "direction_cursor", "reason"],
        ),
        (
            "batch_claim",
            &["batch_id", "expected_revision"],
            &["direction_cursor"],
        ),
        (
            "batch_discard",
            &["batch_id", "expected_revision"],
            &["reason"],
        ),
        (
            "batch_release",
            &["batch_id", "expected_revision"],
            &["reason"],
        ),
        (
            "batch_submit",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        (
            "batch_review_record",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        (
            "batch_complete_passing",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
    ]
}

fn additional_commands_5() -> &'static [CommandSchema] {
    &[
        (
            "batch_retriage_remaining",
            &["batch_id", "expected_revision"],
            &["triage_id", "members"],
        ),
        (
            "human_request_create",
            &["title"],
            &[
                "task_id",
                "triage_id",
                "owner_request_ref",
                "blocking",
                "questions",
                "file_requests",
                "target_attachment_id",
                "target_manifest_id",
                "review_request_id",
                "target_digest",
            ],
        ),
        (
            "human_request_revise",
            &["request_id", "expected_revision"],
            &[
                "title",
                "blocking",
                "questions",
                "file_requests",
                "target_attachment_id",
                "target_manifest_id",
                "review_request_id",
                "target_digest",
            ],
        ),
        (
            "human_request_snooze",
            &["request_id", "expected_revision"],
            &["snooze_until", "reason"],
        ),
        (
            "human_request_cancel",
            &["request_id", "expected_revision"],
            &["reason"],
        ),
    ]
}

fn additional_commands_6() -> &'static [CommandSchema] {
    &[
        (
            "direction_waive",
            &["message_id", "reason"],
            &["task_id", "review_id", "attempt_id", "manifest_id"],
        ),
        (
            "orchestrator_designation_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
        ("backup_create", &[], &["reason", "qualification_name"]),
        ("backup_incomplete_preview", &[], &[]),
        ("backup_incomplete_retire", &["preview_sha256"], &[]),
        (
            "backup_retention_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
        ("attachment_cleanup_preview", &["task_id"], &[]),
        (
            "archive_storage_settings",
            &["archive_storage"],
            &["expected_revision", "settings_revision"],
        ),
        (
            "cleanup_job_cancel",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        (
            "cleanup_job_retry",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        (
            "import_preview",
            &["staged_upload", "source_format", "source_namespace"],
            &["epic_id"],
        ),
    ]
}

fn additional_commands_7() -> &'static [CommandSchema] {
    &[
        (
            "import_commit",
            &[
                "staged_upload",
                "source_format",
                "source_namespace",
                "expected_revision",
                "preview_digest",
            ],
            &["epic_id"],
        ),
        ("import_rollback", &["receipt_id", "expected_revision"], &[]),
    ]
}

pub(super) fn additional_commands() -> impl Iterator<Item = &'static CommandSchema> {
    additional_commands_0()
        .iter()
        .chain(additional_commands_1())
        .chain(additional_commands_2())
        .chain(additional_commands_3())
        .chain(additional_commands_4())
        .chain(additional_commands_5())
        .chain(additional_commands_6())
        .chain(additional_commands_7())
}
