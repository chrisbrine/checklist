use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Access {
    Client,
    Operator,
    ShimPrivate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Route {
    pub method: &'static str,
    pub path: String,
    pub access: Access,
}

/// Exact method pairs for proxy generation. The dynamic command and query
/// router patterns never enter this list.
pub fn deployment_routes() -> Result<Vec<Route>, &'static str> {
    let mut pairs = BTreeMap::new();
    let mut insert = |method, path: &str, access| {
        let previous = pairs.insert((method, path.to_owned()), access);
        if previous.is_some_and(|existing| existing != access) {
            return Err("conflicting deployment route class");
        }
        Ok(())
    };
    for path in [
        "/health/live",
        "/healthz",
        "/v1/service",
        "/v1/workspace/bootstrap",
        crate::owner_inbox::PATH,
        "/v1/orchestrator",
        "/v1/projects",
        "/v1/tickets",
        "/v1/projects/{project_id}/taxonomy",
        "/v1/projects/{project_id}/policy",
        super::reads::SESSION_LIST,
        "/v1/projects/{project_id}/epics",
        "/v1/projects/{project_id}/tickets",
        "/v1/projects/{project_id}/tickets/{task_ref}",
        "/v1/projects/{project_id}/relations",
        "/v1/projects/{project_id}/tickets/{task_ref}/relations",
        crate::triages::LIST_PATH,
        crate::owner_settings_slice::SETTINGS_PATH,
        crate::communication::PROJECT_INBOX,
        crate::communication::ALL_PROJECTS_INBOX,
        crate::communication::DELIVERIES,
        crate::communication::REQUEST,
        crate::agents::ROSTER_PATH,
        crate::agents::RECEIVED_PATH,
        crate::activity::EVENTS_PATH,
        crate::activity::HISTORY_PATH,
        crate::activity::HEALTH_PATH,
        "/v1/commands/{command_id}",
        "/v1/operations/{operation_id}",
        "/v1/operations/{operation_id}/wait",
        "/v1/backups/{backup_id}",
        "/v1/queries/project_resolve",
        "/v1/queries/import_receipt_get",
        crate::object_routes::ATTACHMENT_METADATA_PATH,
        super::objects::SCHEDULE,
        super::objects::RESULT,
        super::objects::PART,
        "/mcp",
        "/v1/queries/storage_status",
        "/v1/projects/{project_id}/tickets/{task_id}/context",
        "/v1/queries/task_context",
        crate::review::REVIEW_CONTEXT,
        "/v1/projects/{project_id}/review-requests/{review_request_id}",
        crate::review::BATCH_LIST,
        crate::review::BATCH_GET,
        crate::review::REVIEW_BATCH_INPUTS,
    ] {
        insert("GET", path, Access::Client)?;
    }
    insert("DELETE", "/mcp", Access::Client)?;
    for path in [
        "/mcp",
        "/v1/command-admissions",
        super::reads::POLICY_PREVIEW,
        "/v1/auth/owner/pair/challenge",
        "/v1/auth/owner/pair/finish",
        "/v1/auth/owner/challenges",
        crate::identity::OWNER_REAUTH_CHALLENGE,
        crate::identity::OWNER_REAUTH_FINISH,
        "/v1/auth/owner/enrollments",
        "/v1/auth/machines/enrollments",
        "/v1/auth/machines/pair/challenge",
        "/v1/auth/machines/pair",
        "/v1/auth/agents/challenge",
        "/v1/auth/agents/enroll",
        "/v1/auth/token/challenge",
        "/v1/auth/token/refresh",
        "/v1/auth/issuers/{id}/revoke",
        "/v1/auth/issuers/{id}/key-approvals",
        "/v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
        crate::owner_settings_slice::SAVE_PATH,
        crate::object_routes::RESERVE_PATH,
        crate::object_routes::COMMIT_PATH,
        crate::object_routes::ATTACHMENT_READ_PATH,
        crate::object_routes::ATTACHMENT_RELEASE_PATH,
        super::objects::APPLY,
        super::objects::EXPORT,
        "/v1/commands/media_original_read",
        "/v1/commands/backup_attention_dismiss",
        "/v1/commands/t3_thread_start",
        "/v1/commands/source_capture_register",
        "/v1/commands/codex_thread_start",
        "/v1/commands/session_attach_task",
        "/v1/commands/task_handoff_prepare",
        "/v1/host/observations",
        "/v1/host/deliveries/lease",
        "/v1/host/deliveries/{delivery_id}/result",
        crate::review::REVIEW_PREPARE,
    ] {
        insert("POST", path, Access::Client)?;
    }
    for name in super::commands::PROJECT_COMMANDS
        .iter()
        .chain(super::commands::COMPATIBILITY_COMMANDS)
        .chain(crate::authority::COMMANDS)
        .chain(crate::authority::OWNER_COMMANDS)
        .chain(crate::review::OWNER_COMMANDS)
        .chain(crate::review::WORKER_COMMANDS)
        .chain(crate::review::REVIEWER_COMMANDS)
        .chain(crate::triages::COMMANDS)
        .chain(crate::communication::WORKER_COMMANDS)
        .chain(crate::communication::OWNER_COMMANDS)
        .chain(crate::activity::COMMANDS)
        .copied()
        .chain(
            crate::backup_records::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            crate::backup_records::WORKER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            crate::retention_records::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            crate::project_transfer::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
    {
        insert("POST", &format!("/v1/commands/{name}"), Access::Client)?;
    }
    for name in crate::backup_records::OWNER_QUERIES
        .iter()
        .map(|entry| entry.name())
        .chain(
            crate::retention_records::QUERIES
                .iter()
                .map(|entry| entry.name()),
        )
    {
        insert("GET", &format!("/v1/queries/{name}"), Access::Client)?;
    }
    for (name, read) in checklist_store::media_authoring::METHODS
        .iter()
        .map(|entry| (entry.name(), entry.read()))
        .chain(
            checklist_store::media_intake::METHODS
                .iter()
                .map(|entry| (entry.name(), entry.name() == "media_intake_get")),
        )
        .chain(
            checklist_store::media_decisions::METHODS
                .iter()
                .map(|entry| (entry.name(), entry.read())),
        )
    {
        let (verb, group) = if read {
            ("GET", "queries")
        } else {
            ("POST", "commands")
        };
        insert(verb, &format!("/v1/{group}/{name}"), Access::Client)?;
    }
    for path in ["/health/ready", "/readyz", "/metrics"] {
        insert("GET", path, Access::Operator)?;
    }
    insert("POST", "/v1/host/hooks/codex/confirm", Access::ShimPrivate)?;
    insert("GET", "/v1/host/hooks/codex/pickup", Access::ShimPrivate)?;
    Ok(pairs
        .into_iter()
        .map(|((method, path), access)| Route {
            method,
            path,
            access,
        })
        .collect())
}
