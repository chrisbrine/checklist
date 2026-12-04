use checklist_domain::identity::Permission;
use checklist_store_runtime::identity::AgentAction;

pub(in crate::registry) const PROJECT_COMMANDS: &[&str] = &[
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

pub(in crate::registry) const COMPATIBILITY_COMMANDS: &[&str] = &[
    "policy_propose",
    "policy_apply",
    "policy_acknowledge",
    "session_update",
    "project_icon_clear",
];

pub(in crate::registry) fn agent_actions(method: &str) -> Vec<AgentAction> {
    if let Some(actions) = super::super::mcp::registered_command_actions(method) {
        return actions;
    }
    // Dispatch and receipt recovery also serve typed actions outside model MCP.
    if method == checklist_api::source_capture::METHOD {
        return vec![checklist_api::source_capture::ACTION];
    }
    if let Some(action) = checklist_api::native_handoff::agent_action(method) {
        return vec![action];
    }
    if let Some(actions) = upload_actions(method) {
        return actions;
    }
    if let Some(worker) = checklist_api::authority::agent_action(method, false) {
        return [
            Some(worker),
            checklist_api::authority::agent_action(method, true),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    if let Some(worker) = checklist_api::review::agent_action(method, false) {
        return std::iter::once(worker)
            .chain(
                checklist_api::review::agent_action(method, true)
                    .filter(|reviewer| reviewer.role != worker.role),
            )
            .collect();
    }
    if method == "project_create" {
        return Vec::new();
    }
    if let Some(method) = checklist_api::project_transfer::WORKER_COMMANDS
        .iter()
        .find(|m| m.name() == method)
    {
        return vec![checklist_store_runtime::project_transfer::action(*method)];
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
        .chain(checklist_api::triages::COMMANDS)
        .chain(checklist_api::communication::WORKER_COMMANDS)
        .chain(checklist_api::activity::COMMANDS)
        .copied()
        .chain(
            checklist_api::backup_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            checklist_api::retention_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            checklist_store_media_authoring::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store_media_intake::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store_media_decisions::METHODS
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
