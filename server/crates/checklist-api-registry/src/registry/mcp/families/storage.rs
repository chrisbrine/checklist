use super::{Tool, json, read_roles, worker_action};
use checklist_domain::identity::Permission;

pub(super) fn extend(tools: &mut Vec<Tool>) {
    attachments(tools);
    missing_storage(tools);
    maintenance(tools);
    imports(tools);
    media(tools);
}

fn attachments(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow("attachment_add", &["task_id", "staged_upload", "path", "source", "name", "description", "mode", "expected_revision", "expected_sha256"]),
        Tool::workflow("attachment_update", &["attachment_id", "action", "description", "expected_revision"]),
        Tool::read("attachment_list", &["project_id", "task_id", "cursor", "limit"], &["project_id", "task_id"])
            .roles(&["worker", "reviewer"]),
        Tool::command("attachment_read", &["attachment_id"], &["expected_revision", "representation", "object_version", "offset", "length"]).with_actions(super::read_roles(super::worker_read("attachment_read"), ["worker", "reviewer"]))
            .property("representation", json!({"type":"string","enum":["metadata","preview","original"],"default":"metadata"}))
            .property("length", json!({"type":"integer","minimum":1,"maximum":checklist_object_operations::versions::MAX_RANGE_BYTES})),
        Tool::command("attachment_read_release", &["read_hold_id"], &[]).with_actions(
            read_roles(worker_action("attachment_read_release", Permission::Write), ["worker", "reviewer"])
                .into_iter().chain(read_roles(super::AgentAction {
                    method: "attachment_read_release", ..super::worker_read("attachment_read")
                }, ["worker", "reviewer"]))),
        Tool::command("attachment_cleanup_preview", &["task_id"], &[]),
    ]);
}

fn missing_storage(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read(
            "attachment_missing_list",
            &["project_id", "limit", "after_attachment_id"],
            &["project_id"],
        ),
        Tool::command(
            "attachment_missing_settle",
            &["attachment_id"],
            &["expected_revision"],
        ),
        Tool::read(
            "storage_missing_list",
            &["project_id", "limit", "after"],
            &["project_id"],
        ),
        Tool::command(
            "storage_missing_settle",
            &["family", "record_id", "relative_path"],
            &["authority_record_id", "expected_revision"],
        ),
    ]);
}

fn maintenance(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("backup_retention_status", &["project_id"], &["project_id"]),
        Tool::read(
            "ticket_cleanup_receipts",
            &["project_id", "receipt_id", "section", "cursor", "limit"],
            &["project_id"],
        ),
        Tool::read(
            "cleanup_job_list",
            &["project_id", "task_id"],
            &["project_id"],
        ),
        Tool::read(
            "cleanup_job_get",
            &["project_id", "cleanup_job_id"],
            &["project_id", "cleanup_job_id"],
        ),
        Tool::command(
            "archive_storage_settings",
            &["archive_storage"],
            &["expected_revision", "settings_revision"],
        ),
        Tool::command(
            "cleanup_job_cancel",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        Tool::command(
            "cleanup_job_retry",
            &["cleanup_job_id"],
            &["expected_revision"],
        ),
        Tool::command("backup_create", &[], &["reason", "qualification_name"]),
        Tool::command("backup_incomplete_preview", &[], &[]),
        Tool::command("backup_incomplete_retire", &["preview_sha256"], &[]),
        Tool::command(
            "backup_retention_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
    ]);
}

fn imports(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read(
            "import_receipt_get",
            &["project_id", "receipt_id"],
            &["project_id", "receipt_id"],
        ),
        Tool::command(
            "import_preview",
            &["staged_upload", "source_format", "source_namespace"],
            &["epic_id"],
        ),
        Tool::command(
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
        Tool::command("import_rollback", &["receipt_id", "expected_revision"], &[]),
    ]);
}

fn media(tools: &mut Vec<Tool>) {
    tools.extend(
        checklist_api::media_authoring::worker_tools()
            .map(|(method, schema)| Tool::new(method.name(), method.read(), schema)),
    );
    tools.extend(
        checklist_api::media_intake::worker_tools().map(|(method, schema)| {
            Tool::new(method.name(), method.name() == "media_intake_get", schema)
        }),
    );
    tools.extend(
        checklist_api::media_decisions::worker_tools()
            .map(|(method, schema)| Tool::new(method.name(), method.read(), schema)),
    );
}

#[cfg(test)]
mod capability_tests {
    use checklist_object_operations::versions::Issuer;
    use serde_json::json;

    const EVIDENCE_TOOLS: &[&str] = &["attachment_read", "attachment_read_release"];
    const STORAGE_ADMIN: &[&str] = &[
        "archive_storage_settings",
        "attachment_cleanup_preview",
        "backup_create",
        "backup_incomplete_preview",
        "backup_incomplete_retire",
        "backup_retention_apply_answer",
        "backup_retention_status",
        "cleanup_job_cancel",
        "cleanup_job_get",
        "cleanup_job_list",
        "cleanup_job_retry",
        "ticket_cleanup_receipts",
        "import_receipt_get",
        "import_preview",
        "import_commit",
        "import_rollback",
    ];

    #[test]
    fn storage_evidence_roles_match_catalog_and_preserve_administration_boundary() {
        let reviewer = crate::registry::catalog_capabilities("reviewer");
        let worker = crate::registry::catalog_capabilities("worker");
        for &capability in EVIDENCE_TOOLS {
            let issuer = Issuer {
                id: "storage-role-fixture",
                owner: false,
                capability,
                write: capability.ends_with("release"),
            };
            assert_eq!(issuer.roles(), &["worker", "reviewer"], "{capability}");
            assert!(reviewer.contains(capability), "{capability}");
            assert!(worker.contains(capability), "{capability}");
        }
        for &capability in STORAGE_ADMIN {
            assert!(worker.contains(capability), "{capability}");
            assert!(!reviewer.contains(capability), "{capability}");
        }
        for name in worker.iter().filter(|name| name.starts_with("media_")) {
            assert!(!reviewer.contains(name), "{name}");
        }
    }

    #[test]
    fn storage_attachment_facade_keeps_exact_versions_and_exclusive_input() {
        use checklist_api::object_routes::AttachmentCommand;
        let valid = json!({"attachment_id":"storage-fixture", "expected_revision":1, "representation":"original", "object_version":2, "offset":3,"length":4});
        assert!(AttachmentCommand::read(valid.clone()).is_ok());
        for version in [json!(null), json!(0), json!(-1), json!("2"), json!(1.5)] {
            let mut invalid = valid.clone();
            invalid["object_version"] = version;
            assert!(AttachmentCommand::read(invalid).is_err());
        }
        let mut invalid = valid;
        invalid["target_manifest_id"] = json!("another-target");
        assert!(AttachmentCommand::read(invalid).is_err());
        assert!(AttachmentCommand::release(json!({"read_hold_id":"fixture-hold"})).is_ok());
        assert!(
            AttachmentCommand::release(json!({"read_hold_id":"fixture-hold","issuer":"other"}))
                .is_err()
        );
    }
}
