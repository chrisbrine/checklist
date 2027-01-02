//! The reviewed inventory of every agent `agent_rule_changes` gate in the server source.

/// One gate: the file and functions that check `agent_rule_changes`, the production calls
/// on the route from the commands to that check, and the commands that it refuses.
pub(super) struct Gate {
    pub(super) file: &'static str,
    pub(super) functions: &'static [&'static str],
    /// `(path prefix, call, production lines)`; an empty prefix means every crate.
    pub(super) calls: &'static [(&'static str, &'static str, usize)],
    pub(super) commands: &'static [&'static str],
}

const fn gate(
    file: &'static str,
    functions: &'static [&'static str],
    calls: &'static [(&'static str, &'static str, usize)],
    commands: &'static [&'static str],
) -> Gate {
    Gate {
        file,
        functions,
        calls,
        commands,
    }
}

pub(super) const GATES: [Gate; 18] = [
    gate(
        "checklist-api-integrations/src/auth.rs",
        &[
            "filter_rule_allowed_projects",
            "require_project_rule_changes",
        ],
        &[(
            "checklist-api-integrations/",
            "require_project_rule_changes(",
            4,
        )],
        &[
            "integration_link_create",
            "integration_link_edit",
            "integration_link_preview",
            "integration_link_remove",
            "integration_writeback_done",
        ],
    ),
    gate(
        "checklist-object-operations/src/versions/attachment_changes.rs",
        &["edit_authority"],
        &[("", "edit_authority(", 2)],
        &[
            "attachment_missing_settle",
            "attachment_update",
            "storage_missing_settle",
        ],
    ),
    gate(
        "checklist-store-authority/src/work/claims/recovery.rs",
        &["attempt"],
        &[("", "recovery::attempt(", 1)],
        &["work_recover"],
    ),
    gate(
        "checklist-store-backup-records/src/lib.rs",
        &["require_worker_storage_policy"],
        &[("", "require_worker_storage_policy(", 3)],
        &[
            "backup_create",
            "backup_incomplete_preview",
            "backup_incomplete_retire",
        ],
    ),
    gate(
        "checklist-store-communication/src/write.rs",
        &["settings_edit"],
        &[("", "settings_edit(", 2)],
        &["direction_waive", "human_request_snooze"],
    ),
    gate(
        "checklist-store-identity-service/src/assembly/compatibility.rs",
        &["clear_icon"],
        &[("", "clear_icon(", 1)],
        &["project_icon_clear"],
    ),
    gate(
        "checklist-store-identity-service/src/assembly/compatibility/policy_apply.rs",
        &["apply"],
        &[
            // Owner and agent CompatibilityWrite dispatch, then ProjectPolicy.
            ("checklist-store-identity-service/", ".apply(", 3),
            ("checklist-store-identity-service/", "input.apply(", 2),
            ("", "apply_project_policy(", 2),
        ],
        &["policy_apply"],
    ),
    gate(
        "checklist-store-identity-service/src/assembly/compatibility_reads.rs",
        &["compatibility_grant"],
        &[("", "compatibility_grant(", 1)],
        &["diagnostics_summary"],
    ),
    gate(
        "checklist-store-media-authoring/src/lib.rs",
        &["execute"],
        &[("", "media::execute(", 1)],
        &[
            "media_item_link_task",
            "media_round_archive",
            "media_round_cancel",
            "media_round_create",
            "media_round_link_task",
            "media_type_adopt",
            "media_type_adopt_starter",
            "media_type_create",
            "media_type_restore",
            "media_type_retire",
            "media_type_revise",
        ],
    ),
    gate(
        "checklist-store-media-intake/src/engine.rs",
        &["apply"],
        &[("", "engine::apply(", 1)],
        &["media_round_publish"],
    ),
    gate(
        "checklist-store-media-service/src/media_decisions/mod.rs",
        &["authorize"],
        &[("checklist-store-media-service/", "authorize(", 6)],
        &[
            "media_rework_create",
            "media_round_delete",
            "media_round_finish",
            "media_round_successor",
        ],
    ),
    gate(
        "checklist-store-project-access/src/transfer/access.rs",
        &["read_agent_receipt"],
        &[
            // The broad match also counts the helper declaration and call.
            ("checklist-store-project-access/", "agent_receipt(", 3),
            ("checklist-store-project-access/", ".agent_receipt(", 1),
            ("checklist-store-project-access/", "read_agent_receipt(", 1),
        ],
        &["import_receipt_get"],
    ),
    gate(
        "checklist-store-project-service/src/projects/mod.rs",
        &["require_rule_change"],
        &[("", "require_rule_change(", 1), ("", "guarded_project(", 4)],
        &[
            "epic_delete",
            "project_archive",
            "project_edit",
            "project_icon_import",
            "project_settings_save",
            "relation_import",
            "status_create",
            "status_edit",
            "status_retire",
            "tag_create",
            "tag_edit",
            "tag_retire",
            "task_archive",
        ],
    ),
    gate(
        "checklist-store-project-transfer/src/workflow.rs",
        &["admit", "check"],
        &[
            ("checklist-store-project-transfer/", ".check(", 3),
            ("checklist-store-project-access/", "admit(", 2),
        ],
        &["import_commit", "import_preview", "import_rollback"],
    ),
    gate(
        "checklist-store-records-service/src/retention_records/reads.rs",
        &["read", "require_agent_rule_changes"],
        &[
            ("", "require_agent_rule_changes(", 1),
            ("checklist-store-records-service/", "records::read(", 2),
        ],
        &["cleanup_job_get", "cleanup_job_list"],
    ),
    gate(
        "checklist-store-retention/src/retention_records/queued.rs",
        &["authorize"],
        &[("checklist-store-retention/", "self.authorize(", 2)],
        &[
            "archive_storage_settings",
            "attachment_cleanup_preview",
            "cleanup_job_cancel",
            "cleanup_job_retry",
        ],
    ),
    gate(
        "checklist-store-review-mutations/src/review/findings.rs",
        &["change"],
        &[("", "findings::change(", 1)],
        &["finding_waive"],
    ),
    gate(
        "checklist-store-tickets/src/mutations/bulk/operation.rs",
        &["check_archive_policy"],
        &[
            ("checklist-store-tickets/", "check_archive_policy(", 2),
            ("", "bulk::apply(", 1),
        ],
        &["task_bulk_edit", "task_bulk_undo"],
    ),
];

/// Production files that store, show or describe the policy switch without gating an
/// agent command (owner app, policy storage, seeds and catalog text).
pub(super) const OTHER_FILES: [&str; 22] = [
    "checklist-api-catalog/src/families/integrations/catalog.rs",
    "checklist-api-catalog/src/families/work.rs",
    "checklist-api-catalog/src/schema/compatibility.rs",
    "checklist-api-commands/src/receipt/pg_seed.rs",
    "checklist-client-transport/src/mcp/instructions.rs",
    "checklist-domain/src/owner_settings_slice/mod.rs",
    "checklist-store-agent-service/src/my_work/sql/failed_cleanups.sql",
    "checklist-store-core/migrations/020000_baseline.sql",
    "checklist-store-core/src/next_actions/cleanup.rs",
    // CL-938 filters coverage of global receipt reads, without gating a project command.
    "checklist-store-identity-access/src/assembly/authorization.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/decision.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/eligibility.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/rules.rs",
    "checklist-store-owner-service/src/owner_inbox/ticket_context/unclaimed_actions.rs",
    "checklist-store-owner-service/src/owner_settings_slice/mod.rs",
    "checklist-store-project-service/src/projects/records.rs",
    "checklist-store-project-transfer/src/export.rs",
    "checklist-store-projects/src/compatibility_policy.rs",
    "checklist-store-projects/src/compatibility_policy/normalization.rs",
    "checklist-store-projects/src/lib.rs",
    "checklist-transfer-edge/src/transfer_edge/qualification/mod.rs",
    "checklist-wire/src/catalog_gates.rs",
];
