use super::{Tool, Value, json, read_roles, worker_read};
use crate::registry::mcp::pickup_actions;

const PICKUP_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

pub(super) fn extend(tools: &mut Vec<Tool>) {
    messages(tools);
    sessions(tools);
    policy(tools);
    requests(tools);
    directions(tools);
    receipts(tools);
}

fn messages(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::write("message_send", &["command_id", "project_id", "task_id", "triage_id", "epic_id", "body", "recipient", "kind", "reply_to", "mention_target", "owner_request_ref", "audience", "correction_of", "content", "purpose", "action_requested", "related_task_ids", "evidence_refs", "expects_reply", "expected_reply_from", "expected_reply_action"], &["command_id", "project_id", "body"])
            .roles(&["worker", "reviewer"])
            .property("recipient", json!({"type":"object","properties":{"kind":{"const":"session"},"session_id":{"type":"string"}},
                "required":["kind","session_id"],"additionalProperties":false}))
            .described("Save a note in the scoped project. Supply a ticket, Triage, Epic or exact recipient session when relevant."),
        Tool::write("message_mentions_prepare", &["command_id", "project_id", "task_id", "triage_id", "audience", "recipient", "body", "reply_to", "selections"], &["command_id", "project_id", "body"]).roles(&["worker", "reviewer"])
            .described("Preview recipients and delivery capabilities and resolve ordinary ticket-note tags without sending.")
            .property("selections", mention_selections()),
        Tool::write("message_ack", &["command_id", "project_id", "delivery_id", "stage", "reaction"], &["command_id", "project_id", "delivery_id"]).with_actions(pickup_actions("message_ack")),
        Tool::write("wait_notice_prepare", &["command_id", "project_id", "source_task_id", "source_triage_id", "event_kind", "event_id", "result_summary", "evidence_refs", "wait_ids", "next_step"], &["command_id", "project_id", "event_kind"]).roles(&PICKUP_ROLES),
        Tool::write("wait_notice_send", &["command_id", "project_id", "notice_plan_id", "destination_keys", "body_overrides"], &["command_id", "project_id", "notice_plan_id"]).roles(&PICKUP_ROLES),
        Tool::read("message_delivery_list", &["project_id", "message_id", "task_id", "triage_id"], &["project_id", "message_id"]).roles(&["worker", "reviewer"]),
        Tool::read("history_list", &["project_id", "task_id", "triage_id", "epic_id", "conversation_id", "entity", "cursor", "limit"], &["project_id"]).roles(&["worker", "reviewer"]),
        Tool::read("changes_list", &["project_id", "task_id", "triage_id", "scope", "cursor", "limit"], &[]).with_actions(read_roles(worker_read("changes_list"), PICKUP_ROLES)),
    ]);
}

fn sessions(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("session_inbox", &["project_id", "attempt_id", "cursor", "limit", "view", "task_id", "triage_id", "action_types", "since_cursor", "delivery_id", "message_id", "notification_ref"], &[])
            .with_actions(pickup_actions("session_inbox")),
        Tool::read("session_list", &["project_id", "task_id"], &["project_id"])
            .described("List project sessions, optionally scoped to one ticket.")
            .with_actions(read_roles(worker_read("session_list"), PICKUP_ROLES)),
        Tool::command("session_attach_task", &["task_id"], &[])
            .roles(&["worker", "reviewer"])
            .described("Attach the calling verified session to an open ticket without claiming or assigning it."),
        Tool::command("session_update", &["expected_revision"], &["state", "observation", "roles"]).roles(&PICKUP_ROLES)
            .described("Update your verified session at its current revision.")
            .property("observation", json!({"type":["string","object"]})),
    ]);
}

fn policy(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("policy_get", &["project_id", "revision"], &["project_id"])
            .roles(&["worker", "reviewer"]),
        Tool::read(
            "policy_preview",
            &["project_id", "policy", "mode"],
            &["project_id", "policy"],
        )
        .described("Validate project rules and preview their effect without writing."),
        Tool::command("policy_propose", &["policy"], &["mode"])
            .described("Save a project policy proposal with its preview digest."),
        Tool::command(
            "policy_apply",
            &["expected_revision", "reason"],
            &["policy", "mode", "proposal_id", "digest"],
        )
        .described(
            "Apply revised project rules or an unchanged proposal at the current project revision.",
        ),
        Tool::command(
            "policy_acknowledge",
            &["attempt_id", "claim_token", "reason"],
            &["task_id", "expected_revision"],
        )
        .roles(&["worker", "reviewer"])
        .described("Acknowledge the pending rules for your claim after a fresh checkpoint."),
    ]);
}

fn requests(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read(
            "human_request_get",
            &["project_id", "request_id"],
            &["project_id", "request_id"],
        )
        .with_actions(read_roles(worker_read("human_request_get"), PICKUP_ROLES)),
        Tool::command(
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
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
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
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "human_request_snooze",
            &["request_id", "expected_revision"],
            &["snooze_until", "reason"],
        ),
        Tool::command(
            "human_request_cancel",
            &["request_id", "expected_revision"],
            &["reason"],
        )
        .roles(&["worker", "reviewer"]),
    ]);
}

fn directions(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::command(
            "direction_waive",
            &["message_id", "reason"],
            &["task_id", "review_id", "attempt_id", "manifest_id"],
        ),
        Tool::command(
            "orchestrator_designation_apply_answer",
            &["request_id", "response_id"],
            &[],
        ),
    ]);
}

fn receipts(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read(
            "command_status",
            &["command_id", "project_id"],
            &["command_id"],
        )
        .described("Read the durable receipt for the original command UUID.")
        .with_actions(read_roles(worker_read("project_list"), PICKUP_ROLES)),
        Tool::read(
            "operation_get",
            &["operation_id", "project_id"],
            &["operation_id"],
        )
        .described("Read the exact durable operation and its original result.")
        .with_actions(read_roles(worker_read("project_list"), PICKUP_ROLES)),
        Tool::read(
            "operation_wait",
            &["operation_id", "project_id", "timeout_seconds"],
            &["operation_id"],
        )
        .described("Read the exact durable operation and its original result.")
        .with_actions(read_roles(worker_read("project_list"), PICKUP_ROLES)),
    ]);
}

fn mention_selections() -> Value {
    let identifier = json!({"type":"string","minLength":1,"maxLength":4000});
    json!({"type":"array","maxItems":50,"items":{
        "type":"object","required":["start","end","target"],"additionalProperties":false,
        "properties":{
            "start":{"type":"integer","minimum":0,"maximum":65536},
            "end":{"type":"integer","minimum":1,"maximum":65536},
            "target":{"oneOf":[
                {"type":"object","required":["kind","task_id"],"additionalProperties":false,
                 "properties":{"kind":{"const":"ticket"},"task_id":identifier}},
                {"type":"object","required":["kind","session_id","authorization_generation"],
                 "additionalProperties":false,
                 "properties":{"kind":{"const":"session"},"session_id":identifier,
                               "authorization_generation":identifier}},
            ]},
        },
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str) -> Value {
        let mut tools = Vec::new();
        extend(&mut tools);
        tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap()
            .definition()
    }

    #[test]
    fn communication_wire_fixtures_keep_exact_routing_and_rich_content() {
        let send = definition("message_send");
        let properties = &send["inputSchema"]["properties"];
        let recipient = &properties["recipient"];
        assert_eq!(recipient["additionalProperties"], false);
        assert_eq!(recipient["required"], json!(["kind", "session_id"]));
        assert_eq!(recipient["properties"]["kind"]["enum"], json!(["session"]));
        assert_eq!(
            properties["audience"]["enum"],
            json!(["all", "holder", "orchestrator"])
        );
        assert_eq!(properties["audience"]["default"], "all");
        assert_eq!(properties["body"]["maxLength"], 65536);
        assert_eq!(properties["owner_request_ref"]["type"], "object");
        assert_eq!(
            properties["content"]["properties"]["blocks"]["maxItems"],
            32
        );
        assert_eq!(send["annotations"]["idempotentHint"], true);
    }

    #[test]
    fn communication_wire_fixtures_keep_legacy_forms_and_bounded_wait() {
        let revise = definition("human_request_revise");
        let properties = &revise["inputSchema"]["properties"];
        assert_eq!(properties["patch"]["type"], "object");
        for field in ["title", "blocking", "questions", "target_digest"] {
            assert!(properties.get(field).is_none());
        }
        let snooze = definition("human_request_snooze");
        assert_eq!(
            snooze["inputSchema"]["properties"]["snoozed"]["type"],
            "boolean"
        );
        assert!(
            snooze["inputSchema"]["properties"]
                .get("snooze_until")
                .is_none()
        );
        let wait = definition("operation_wait");
        let timeout = &wait["inputSchema"]["properties"]["timeout_seconds"];
        assert_eq!(timeout["minimum"], 0);
        assert_eq!(timeout["maximum"], 45);
    }

    #[test]
    fn deletion_example_uses_the_mcp_wait_parameter() {
        use crate::registry::mcp::calls::receipt_wait;
        use std::time::Duration;

        let example: Value = serde_json::from_str(include_str!(
            "../../../../../../../examples/media-round-deletion.json"
        ))
        .unwrap();
        let mut args = example["operation_wait"]["params"].clone();
        let wait = definition("operation_wait");
        let schema = &wait["inputSchema"];
        assert!(checklist_domain::catalog_rules::validate_arguments(schema, &args).is_ok());
        args["timeout_seconds"] = json!(0.25);
        assert_eq!(
            receipt_wait("operation_wait", &args).unwrap(),
            Some(Duration::from_millis(250))
        );
    }
}

#[cfg(test)]
mod capability_tests {
    const FAMILY_CAPS: &[(&str, &str, [bool; 3])] = &[
        ("agent_resolve", "agent_resolve", [false, false, false]),
        (
            "agent_message_send",
            "agent_message_send",
            [false, false, false],
        ),
        ("message_send", "message_send", [true, true, false]),
        ("message_mentions_prepare", "message_mentions_prepare", [true, true, false]),
        ("message_ack", "message_ack", [true, true, true]),
        ("wait_notice_prepare", "wait_notice_prepare", [true, true, true]),
        ("wait_notice_send", "wait_notice_send", [true, true, true]),
        ("message_delivery_list", "message_delivery_list", [true, true, false]),
        ("history_list", "history_list", [true, true, false]),
        ("changes_list", "changes_list", [true, true, true]),
        ("session_inbox", "session_inbox", [true, true, true]),
        ("session_list", "session_list", [true, true, true]),
        (
            "session_attach_task",
            "session_attach_task",
            [true, true, false],
        ),
        ("session_update", "session_update", [true, true, true]),
        ("policy_get", "policy_get", [true, true, false]),
        ("policy_preview", "policy_preview", [true, false, false]),
        ("policy_propose", "policy_propose", [true, false, false]),
        ("policy_apply", "policy_apply", [true, false, false]),
        (
            "policy_acknowledge",
            "policy_acknowledge",
            [true, true, false],
        ),
        ("human_request_get", "human_request_get", [true, true, true]),
        (
            "human_request_create",
            "human_request_create",
            [true, true, false],
        ),
        (
            "human_request_revise",
            "human_request_revise",
            [true, true, false],
        ),
        (
            "human_request_snooze",
            "human_request_snooze",
            [true, false, false],
        ),
        (
            "human_request_cancel",
            "human_request_cancel",
            [true, true, false],
        ),
        ("direction_waive", "direction_waive", [true, false, false]),
        (
            "orchestrator_designation_apply_answer",
            "orchestrator_designation_apply_answer",
            [true, false, false],
        ),
        ("command_status", "project_list", [true, true, true]),
        ("operation_get", "project_list", [true, true, true]),
        ("operation_wait", "project_list", [true, true, true]),
        (
            "codex_thread_start",
            "codex_thread_start",
            [true, false, false],
        ),
    ];

    #[test]
    fn communication_and_host_capability_fixtures_cover_every_family_route() {
        use crate::registry::catalog_capabilities;
        for (column, role) in ["worker", "reviewer", "orchestrator"]
            .into_iter()
            .enumerate()
        {
            let capabilities = catalog_capabilities(role);
            for (route, capability, expected) in FAMILY_CAPS {
                assert_eq!(
                    capabilities.contains(capability),
                    expected[column],
                    "{role}/{route}"
                );
            }
        }
        let assistant = catalog_capabilities("assistant");
        assert!(assistant.is_empty());
        assert!(
            FAMILY_CAPS
                .iter()
                .all(|(_, cap, _)| !assistant.contains(cap))
        );
    }

    #[test]
    fn disabled_assistant_contact_routes_stay_out_of_discovery_and_grants() {
        use crate::registry::mcp::{
            find_tool, known_agent_capability, named_read_schema, schema::wire_definition,
        };
        for route in ["agent_resolve", "agent_message_send"] {
            assert!(find_tool(route).is_none(), "{route} must not be published");
            assert!(
                !known_agent_capability(route),
                "{route} must not be grantable"
            );
            assert!(
                wire_definition(route).is_some(),
                "{route} historical wire contract must stay preserved"
            );
        }
        assert!(named_read_schema("agent_resolve").is_some());
    }
}
