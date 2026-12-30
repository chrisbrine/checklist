use crate::media_schemas::authoring::WORKER_METHODS as MEDIA_AUTHORING_WORKERS;
use checklist_domain::agent_actions::AgentAction;
use checklist_domain::backup_records::Method as BackupMethod;
use checklist_domain::identity::Permission;
use checklist_domain::project_transfer::Method as TransferMethod;
use checklist_domain::retention_records::Method as RetentionMethod;

pub const PROJECT_COMMANDS: &[&str] = &[
    "project_create",
    "project_edit",
    "project_icon_import",
    "project_settings_save",
    "project_archive",
    "epic_create",
    "epic_edit",
    "epic_delete",
    "group_membership",
    "status_create",
    "status_edit",
    "status_retire",
    "tag_create",
    "tag_edit",
    "tag_retire",
    "task_create",
    "task_edit",
    "task_transition",
    "task_archive",
    "task_link",
    "relation_import",
    "task_bulk_edit",
    "task_bulk_undo",
];

pub const COMPATIBILITY_COMMANDS: &[&str] = &[
    "policy_propose",
    "policy_apply",
    "policy_acknowledge",
    "session_update",
    "project_icon_clear",
];

pub const COMMUNICATION_WORKER_COMMANDS: &[&str] = &[
    "message_mentions_prepare",
    "wait_notice_prepare",
    "wait_notice_send",
    "message_send",
    "message_ack",
    "human_request_create",
    "human_request_revise",
    "human_request_snooze",
    "human_request_cancel",
    "direction_waive",
    "orchestrator_designation_apply_answer",
];

pub const COMMUNICATION_OWNER_COMMANDS: &[&str] = &[
    "message_mentions_prepare",
    "wait_notice_prepare",
    "wait_notice_send",
    "message_send",
    "human_request_revise",
    "human_request_snooze",
    "human_request_cancel",
    "human_request_answer",
    "direction_waive",
    "checklist_orchestrator_set",
];

pub const DELIVERY_STATUS_FIELDS: &[&str] = &[
    "task_id",
    "session_id",
    "installation",
    "authorization_generation",
    "expected_revision",
];

const SOURCE_CAPTURE_METHOD: &str = "work_source_capture";
const NATIVE_HANDOFF_WORKER_COMMANDS: &[&str] = &["codex_thread_start", "session_attach_task"];
const AUTHORITY_COMMANDS: &[&str] = &[
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_recover",
    "work_scope_adjust",
    "work_takeover",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_handoff",
    "work_delegate",
    "work_child_accept",
];
const REVIEW_WORKER_COMMANDS: &[&str] = &[
    "work_submit",
    "review_request",
    "task_complete",
    "finding_waive",
    "finding_severity_set",
    "release_set_complete",
    "batch_prepare",
    "batch_claim",
    "batch_discard",
    "batch_release",
    "batch_submit",
    "batch_review_record",
    "batch_complete_passing",
    "batch_retriage_remaining",
    "review_draft_submit",
];
const REVIEW_REVIEWER_COMMANDS: &[&str] =
    &["review_record", "review_draft_save", "review_evidence_add"];
const TRIAGE_COMMANDS: &[&str] = &[
    "triage_create",
    "triage_edit",
    "triage_orchestrate",
    "triage_transition",
];
const ACTIVITY_COMMANDS: &[&str] = &["work_health_respond"];
const PROJECT_TRANSFER_WORKERS: &[TransferMethod] = &[
    TransferMethod::Preview,
    TransferMethod::Commit,
    TransferMethod::Rollback,
];
const BACKUP_WORKERS: &[BackupMethod] = &[
    BackupMethod::Create,
    BackupMethod::IncompletePreview,
    BackupMethod::IncompleteRetire,
    BackupMethod::ApplyAnswer,
];
const RETENTION_WORKERS: &[RetentionMethod] = &[
    RetentionMethod::ArchivePreview,
    RetentionMethod::ArchiveWithCleanup,
    RetentionMethod::ArchiveSettings,
    RetentionMethod::CleanupCancel,
    RetentionMethod::CleanupRetry,
];

fn authority_agent_action(method: &str, review: bool) -> Option<AgentAction> {
    let method = AUTHORITY_COMMANDS
        .iter()
        .copied()
        .find(|name| *name == method)?;
    Some(AgentAction {
        method,
        capability: method,
        role: if review { "reviewer" } else { "worker" },
        permission: Permission::Write,
    })
}

fn review_agent_action(method: &str, review_batch: bool) -> Option<AgentAction> {
    let (method, role) = if let Some(method) = REVIEW_REVIEWER_COMMANDS
        .iter()
        .copied()
        .find(|m| *m == method)
    {
        (method, "reviewer")
    } else {
        let method = REVIEW_WORKER_COMMANDS
            .iter()
            .copied()
            .find(|m| *m == method)?;
        let role = if method == "batch_review_record"
            || (review_batch && matches!(method, "batch_prepare" | "batch_claim" | "batch_release"))
        {
            "reviewer"
        } else {
            "worker"
        };
        (method, role)
    };
    Some(AgentAction {
        method,
        capability: method,
        role,
        permission: Permission::Write,
    })
}

pub fn agent_actions(method: &str) -> Vec<AgentAction> {
    if let Some(actions) = crate::families::registered_command_actions(method) {
        return actions;
    }
    // Dispatch and receipt recovery also serve typed actions outside model MCP.
    if method == SOURCE_CAPTURE_METHOD {
        return vec![AgentAction {
            method: SOURCE_CAPTURE_METHOD,
            capability: SOURCE_CAPTURE_METHOD,
            role: "worker",
            permission: Permission::Write,
        }];
    }
    if let Some(name) = NATIVE_HANDOFF_WORKER_COMMANDS
        .iter()
        .copied()
        .find(|name| *name == method)
    {
        return vec![AgentAction {
            method: name,
            capability: name,
            role: "worker",
            permission: Permission::Write,
        }];
    }
    if let Some(actions) = upload_actions(method) {
        return actions;
    }
    if let Some(worker) = authority_agent_action(method, false) {
        return [Some(worker), authority_agent_action(method, true)]
            .into_iter()
            .flatten()
            .collect();
    }
    if let Some(worker) = review_agent_action(method, false) {
        return std::iter::once(worker)
            .chain(
                review_agent_action(method, true).filter(|reviewer| reviewer.role != worker.role),
            )
            .collect();
    }
    if let Some(transfer) = PROJECT_TRANSFER_WORKERS.iter().find(|m| m.name() == method) {
        let name = transfer.name();
        return vec![AgentAction {
            method: name,
            capability: name,
            role: "worker",
            permission: if *transfer == TransferMethod::Receipt {
                Permission::Read
            } else {
                Permission::Write
            },
        }];
    }
    registered_action(method)
}

fn upload_actions(method: &str) -> Option<Vec<AgentAction>> {
    let name = ["upload_reserve", "upload_commit"]
        .into_iter()
        .find(|name| *name == method)?;
    Some(
        ["attachment_add", "import_preview", "project_icon_import"]
            .into_iter()
            .map(|capability| AgentAction {
                method: name,
                capability,
                role: "worker",
                permission: Permission::Write,
            })
            .collect(),
    )
}

fn registered_action(method: &str) -> Vec<AgentAction> {
    let name = PROJECT_COMMANDS
        .iter()
        .chain(TRIAGE_COMMANDS)
        .chain(COMMUNICATION_WORKER_COMMANDS)
        .chain(ACTIVITY_COMMANDS)
        .copied()
        .chain(BACKUP_WORKERS.iter().map(|m| m.name()))
        .chain(RETENTION_WORKERS.iter().map(|m| m.name()))
        .chain(MEDIA_AUTHORING_WORKERS.iter().map(|(name, _)| *name))
        .chain(
            checklist_domain::media_intake::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_domain::media_decisions::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .find(|name| *name == method);
    name.map(|name| AgentAction {
        method: name,
        capability: name,
        role: if name == "triage_orchestrate" {
            "orchestrator"
        } else {
            "worker"
        },
        permission: Permission::Write,
    })
    .into_iter()
    .collect()
}
