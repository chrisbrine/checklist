use super::*;

const ROLES: &[(&str, &[&str])] = &[
    ("worker", &["worker"]),
    ("reviewer", &["reviewer"]),
    ("combined", &["worker", "reviewer"]),
    ("orchestrator", &["orchestrator"]),
];

// Supply the same capability names to each attestation. This makes the
// explicit role the only input that varies across the four enrolled cases.
const TOOLS: &[(&str, [bool; 4])] = &[
    ("service_info", [true, true, true, true]),
    ("project_list", [true, true, true, false]),
    ("command_status", [true, true, true, true]),
    ("session_inbox", [true, true, true, true]),
    ("session_list", [true, true, true, true]),
    ("message_ack", [true, true, true, true]),
    ("message_mentions_prepare", [true, true, true, false]),
    ("human_request_create", [true, true, true, false]),
    ("human_request_revise", [true, true, true, false]),
    ("human_request_cancel", [true, true, true, false]),
    ("human_request_snooze", [true, false, true, false]),
    ("work_claim", [true, true, true, false]),
    ("work_submit", [true, false, true, false]),
    ("work_health_respond", [true, true, true, false]),
    ("finding_severity_set", [true, true, true, false]),
    ("finding_waive", [true, true, true, false]),
    ("task_create", [true, true, true, false]),
    ("review_context", [true, true, true, false]),
    ("review_record", [false, true, true, false]),
    ("review_draft_save", [false, true, true, false]),
    ("review_evidence_add", [false, true, true, false]),
    ("batch_review_record", [false, true, true, false]),
    ("triage_orchestrate", [false, false, false, true]),
    ("codex_thread_start", [true, false, true, false]),
    ("media_round_publish", [true, false, true, false]),
    ("backup_create", [true, false, true, false]),
    ("attachment_add", [true, false, true, false]),
    ("attachment_update", [true, false, true, false]),
    ("attachment_missing_list", [true, false, true, false]),
    ("attachment_missing_settle", [true, false, true, false]),
    ("storage_missing_list", [true, false, true, false]),
    ("storage_missing_settle", [true, false, true, false]),
    ("project_icon_import", [true, false, true, false]),
    ("project_settings_save", [true, false, true, false]),
];

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled scope, MCP, and command admission paths"
)]
async fn catalog_role_matrix_reaches_scoped_calls() {
    let server = Assembly::start().await;
    let caps: Vec<_> = TOOLS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !matches!(*name, "service_info" | "command_status"))
        .collect();
    let (key, machine) = server.machine(&caps).await;
    let mut callers = Vec::new();
    for (column, (label, roles)) in ROLES.iter().enumerate() {
        let mut attested = binding(roles[0], &format!("catalog-matrix-{label}"), &caps);
        attested
            .roles
            .extend(roles.iter().map(|role| (*role).to_owned()));
        let caller = server.enroll(&machine, &key, &attested).await;
        assert_role_tools(&server, &caller, column, label).await;
        callers.push(caller);
    }
    let task = catalog_ticket(&server, "Catalog role matrix").await;
    for reviewer in &callers[1..=2] {
        assert_reviewer_request(&server, reviewer, &task).await;
    }
    assert_claim_phase_requires_its_role(&server, &callers[0], &task, "review").await;
    assert_claim_phase_requires_its_role(&server, &callers[1], &task, "implementation").await;
}

async fn assert_role_tools(server: &Assembly, caller: &Credentials, column: usize, label: &str) {
    let access = &caller.access_token;
    let catalog = direct_catalog(server, access).await;
    for (tool, granted) in TOOLS {
        assert_eq!(
            catalog.contains_key(*tool),
            granted[column],
            "{label}/{tool}"
        );
        // This invalid field can reach input validation only after tools/call
        // authorizes the selected tool. Use valid calls below as well.
        let code = if granted[column] {
            "INVALID_INPUT"
        } else {
            "FORBIDDEN"
        };
        assert_assembled_refusal(server, access, tool, json!({"unknown_field":true}), code).await;
    }
    for disabled in ["agent_resolve", "agent_message_send"] {
        assert!(!catalog.contains_key(disabled), "{label}/{disabled}");
        assert_assembled_refusal(
            server,
            access,
            disabled,
            json!({"project_id":PROJECT}),
            "TOOL_UNAVAILABLE",
        )
        .await;
    }
    for (tool, arguments) in [
        ("service_info", json!({})),
        ("session_list", json!({"project_id":PROJECT})),
        ("session_inbox", json!({"project_id":PROJECT})),
    ] {
        let reply = catalog_tool(server, caller, tool, arguments).await;
        assert_eq!(reply["result"]["isError"], false, "{label}/{tool}");
    }
}

async fn assert_reviewer_request(server: &Assembly, reviewer: &Credentials, task: &Value) {
    let tool = "human_request_create";
    let issued = server.mint(reviewer).await;
    let args = json!({
        "project_id":PROJECT,"task_id":task,"title":"Synthetic reviewer question",
        "blocking":false,"questions":[{"id":"verify","prompt":"Is this synthetic fixture ready?"}],
    });
    let request = metadata_tool(
        server,
        &reviewer.access_token,
        tool,
        issued.id,
        Some(&issued.proof),
        args.clone(),
    );
    let (_, response) = json_response(request, StatusCode::OK).await;
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        response["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    let receipt = json!({"name":"command_status","arguments":{"command_id":issued.id}});
    let (_, replay) = json_response(
        modern(server, &reviewer.access_token, "tools/call", receipt)
            .header("Mcp-Name", "command_status"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        replay["result"]["structuredContent"],
        response["result"]["structuredContent"]
    );
    let mut foreign = args;
    foreign["project_id"] = json!(OTHER_PROJECT);
    foreign.as_object_mut().unwrap().remove("command_id");
    super::support::assert_admitted_refusal(server, reviewer, tool, foreign, "FORBIDDEN").await;
}

async fn assert_claim_phase_requires_its_role(
    server: &Assembly,
    caller: &Credentials,
    task: &Value,
    phase: &str,
) {
    let issued = server.mint(caller).await;
    let args = json!({"project_id":PROJECT,"task_id":task,"expected_revision":1,"phase":phase});
    let request = metadata_tool(
        server,
        &caller.access_token,
        "work_claim",
        issued.id,
        Some(&issued.proof),
        args,
    );
    let (_, reply) = json_response(request, StatusCode::OK).await;
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );
}
