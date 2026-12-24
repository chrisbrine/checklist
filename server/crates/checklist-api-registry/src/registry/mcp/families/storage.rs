use super::{Tool, json, read_roles, worker_action};
use checklist_domain::identity::Permission;

pub(super) fn extend(tools: &mut Vec<Tool>) {
    attachments(tools);
    maintenance(tools);
    media(tools);
}

fn attachments(tools: &mut Vec<Tool>) {
    let attachment_read_for = |method| {
        read_roles(
            super::AgentAction {
                method,
                ..super::worker_read("attachment_read")
            },
            ["worker", "reviewer"],
        )
    };
    tools.extend([
        Tool::workflow("attachment_add", &["task_id", "staged_upload", "path", "source", "name", "description", "mode", "expected_revision", "expected_sha256"]),
        Tool::workflow("attachment_update", &["attachment_id", "action", "description", "expected_revision"]),
        Tool::read("attachment_list", &["project_id", "task_id", "cursor", "limit"], &["project_id", "task_id"]).with_actions(
            read_roles(super::worker_read("attachment_list"), ["worker", "reviewer"])
                .into_iter()
                .chain(attachment_read_for("attachment_list")),
        ),
        Tool::command("attachment_read", &["attachment_id"], &["expected_revision", "representation", "object_version", "offset", "length"]).with_actions(super::read_roles(super::worker_read("attachment_read"), ["worker", "reviewer"]))
            .property("representation", json!({"type":"string","enum":["metadata","preview","original"],"default":"metadata"}))
            .property("length", json!({"type":"integer","minimum":1,"maximum":checklist_object_operations::versions::MAX_RANGE_BYTES})),
        Tool::command("attachment_read_release", &["read_hold_id"], &[]).with_actions(
            read_roles(worker_action("attachment_read_release", Permission::Write), ["worker", "reviewer"])
                .into_iter()
                .chain(attachment_read_for("attachment_read_release")),
        ),
        Tool::command("attachment_cleanup_preview", &["task_id"], &[]),
    ]);
}

fn split(s: &str) -> Vec<&str> {
    s.split_whitespace().collect()
}

fn maintenance(tools: &mut Vec<Tool>) {
    let reads = "\
attachment_missing_list|project_id limit after_attachment_id|project_id
storage_missing_list|project_id limit after|project_id
backup_retention_status|project_id|project_id
ticket_cleanup_receipts|project_id receipt_id section cursor limit|project_id
cleanup_job_list|project_id task_id|project_id
cleanup_job_get|project_id cleanup_job_id|project_id cleanup_job_id
import_receipt_get|project_id receipt_id|project_id receipt_id";
    for line in reads.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        tools.push(Tool::read(parts[0], &split(parts[1]), &split(parts[2])));
    }
    let cmds = "\
attachment_missing_settle|attachment_id|expected_revision
storage_missing_settle|family record_id relative_path|authority_record_id expected_revision
archive_storage_settings|archive_storage|expected_revision settings_revision
cleanup_job_cancel|cleanup_job_id|expected_revision
cleanup_job_retry|cleanup_job_id|expected_revision
backup_create||reason qualification_name
backup_incomplete_preview||
backup_incomplete_retire|preview_sha256|
backup_retention_apply_answer|request_id response_id|
import_preview|staged_upload source_format source_namespace|epic_id
import_commit|staged_upload source_format source_namespace expected_revision preview_digest|epic_id
import_rollback|receipt_id expected_revision|";
    for line in cmds.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        tools.push(Tool::command(parts[0], &split(parts[1]), &split(parts[2])));
    }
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
    #[test]
    fn attachment_list_accepts_attachment_read_for_worker_and_reviewer() {
        let list = super::super::find_tool("attachment_list").expect("attachment_list tool");
        let actions: Vec<_> = list
            .actions
            .iter()
            .map(|a| (a.role, a.capability, a.permission.as_str()))
            .collect();
        assert_eq!(
            actions,
            vec![
                ("worker", "attachment_list", "read"),
                ("reviewer", "attachment_list", "read"),
                ("worker", "attachment_read", "read"),
                ("reviewer", "attachment_read", "read"),
            ]
        );
    }
}
