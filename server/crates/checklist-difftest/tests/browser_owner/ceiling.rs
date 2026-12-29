use super::*;

pub(super) const BROWSER_WRITES: [&str; 4] = [
    "human_request_answer",
    "human_request_cancel",
    "human_request_snooze",
    "message_send",
];

pub(super) const ALL_WRITABLE_ACTIONS: [&str; 5] = [
    "*",
    "human_request_answer",
    "human_request_cancel",
    "human_request_snooze",
    "message_send",
];

pub(super) const DENIED_HOST_COMMANDS: [&str; 6] = [
    "agent_message_send",
    "codex_thread_start",
    "session_attach_task",
    "source_capture_register",
    "t3_thread_start",
    "task_handoff_prepare",
];

pub(super) fn media_methods() -> impl Iterator<Item = &'static str> {
    use checklist_domain::{media_decisions, media_intake};
    use checklist_store_media_authoring as authoring;
    authoring::METHODS
        .iter()
        .map(|m| m.name())
        .chain(media_intake::METHODS.iter().map(|m| m.name()))
        .chain(media_decisions::METHODS.iter().map(|m| m.name()))
}

#[test]
fn browser_owner_routes_admit_all_owner_commands_and_refuse_host_only_commands() {
    use checklist_api_identity::browser::owner_route;
    use std::collections::BTreeSet;
    let expected = BROWSER_WRITES.into_iter().collect::<BTreeSet<_>>();
    let listed = BrowserAction::ALL.map(BrowserAction::method);
    assert_eq!(BTreeSet::from(listed), expected);
    for method in media_methods()
        .chain(BROWSER_WRITES)
        .chain(["task_create", "task_edit", "project_create", "epic_create", "triage_create"])
    {
        let path = format!("/v1/commands/{method}");
        assert!(owner_route(&Method::POST, &path), "owner route must admit {path}");
    }
    for denied in DENIED_HOST_COMMANDS {
        let path = format!("/v1/commands/{denied}");
        assert!(!owner_route(&Method::POST, &path), "host-only route must be refused: {path}");
    }
    for ok_get in ["/v1/queries/integration_providers", "/v1/service", "/v1/owner/workspace", "/v1/backups/b1"] {
        assert!(owner_route(&Method::GET, ok_get), "owner GET route must be admitted: {ok_get}");
    }
    for ok_post in [
        "/v1/projects/p1/uploads",
        "/v1/projects/p1/uploads/00000000-0000-4000-8000-000000000001/commit",
        "/v1/integrations/credentials/stage",
        "/v1/auth/owner/enrollments",
    ] {
        assert!(owner_route(&Method::POST, ok_post), "owner HTTP POST must be admitted: {ok_post}");
    }
    for blocked in [
        "/mcp",
        "/v1/auth/owner/challenges",
        "/v1/auth/agents/challenge",
        "/v1/integrations/webhooks/gitea/link-1",
    ] {
        assert!(!owner_route(&Method::POST, blocked), "must remain fenced: {blocked}");
    }
}
