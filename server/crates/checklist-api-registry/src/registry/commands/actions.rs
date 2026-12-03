use checklist_domain::identity::Permission;
use checklist_store::identity::AgentAction;

pub(in crate::registry) const PROJECT_COMMANDS: &[&str] = &[
    "project_create",
    "project_edit",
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
    if method == checklist_api_http::source_capture::METHOD {
        return vec![checklist_api_http::source_capture::ACTION];
    }
    if let Some(action) = checklist_api_http::native_handoff::agent_action(method) {
        return vec![action];
    }
    if method == "message_ack" {
        return checklist_store::communication::pickup_actions("message_ack").into();
    }
    if let Some(&method) = COMPATIBILITY_COMMANDS.iter().find(|&&name| name == method) {
        let roles: &[&str] = match method {
            "policy_acknowledge" => &["worker", "reviewer"],
            "session_update" => &["worker", "reviewer", "orchestrator"],
            _ => &["worker"],
        };
        return roles
            .iter()
            .map(|role| AgentAction {
                method,
                capability: method,
                role,
                permission: Permission::Write,
            })
            .collect();
    }
    if let Some(actions) = alias_or_attachment(method) {
        return actions;
    }
    if let Some(worker) = checklist_api_http::authority::agent_action(method, false) {
        return [
            Some(worker),
            checklist_api_http::authority::agent_action(method, true),
        ]
        .into_iter()
        .flatten()
        .collect();
    }
    if let Some(worker) = checklist_api_http::review::agent_action(method, false) {
        return std::iter::once(worker)
            .chain(
                checklist_api_http::review::agent_action(method, true)
                    .filter(|reviewer| reviewer.role != worker.role),
            )
            .collect();
    }
    if method == "project_create" {
        return Vec::new();
    }
    if let Some(method) = checklist_api_http::project_transfer::WORKER_COMMANDS
        .iter()
        .find(|m| m.name() == method)
    {
        return vec![checklist_store::project_transfer::action(*method)];
    }
    registered_action(method)
}

fn alias_or_attachment(method: &str) -> Option<Vec<AgentAction>> {
    let alias = match method {
        "group_edit" => Some(("group_edit", &["epic_edit", "triage_edit"][..])),
        "triage_save" => Some(("triage_save", &["triage_create", "triage_edit"][..])),
        "triage_membership" => Some(("triage_membership", &["group_membership"][..])),
        _ => None,
    };
    if let Some((name, capabilities)) = alias {
        return Some(
            capabilities
                .iter()
                .map(|capability| AgentAction {
                    method: name,
                    capability,
                    role: "worker",
                    permission: Permission::Write,
                })
                .collect(),
        );
    }
    if let Some(name) = [
        "upload_reserve",
        "upload_commit",
        "attachment_read",
        "attachment_read_release",
    ]
    .into_iter()
    .find(|name| *name == method)
    {
        let scope = match name {
            "upload_reserve" => &["attachment_add", "import_preview"][..],
            "upload_commit" => &["attachment_add", "import_preview"][..],
            _ => std::slice::from_ref(&name),
        };
        return Some(
            scope
                .iter()
                .map(|capability| AgentAction {
                    method: name,
                    capability,
                    role: "worker",
                    permission: if name == "attachment_read" {
                        Permission::Read
                    } else {
                        Permission::Write
                    },
                })
                .collect(),
        );
    }
    None
}

fn registered_action(method: &str) -> Vec<AgentAction> {
    let name = PROJECT_COMMANDS
        .iter()
        .chain(checklist_api_http::triages::COMMANDS)
        .chain(checklist_api_http::communication::WORKER_COMMANDS)
        .chain(checklist_api_http::activity::COMMANDS)
        .copied()
        .chain(
            checklist_api_http::backup_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            checklist_api_http::retention_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            checklist_store::media_authoring::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store::media_intake::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store::media_decisions::METHODS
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
