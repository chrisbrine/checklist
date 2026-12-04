#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the 3I production registry and HTTPS server"
)]
async fn role_catalog_and_scope_reload() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "catalog-worker", CAPS))
        .await;
    let reviewer = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "catalog-reviewer", CAPS),
        )
        .await;
    let orchestrator = server
        .enroll(
            &machine,
            &key,
            &binding("orchestrator", "catalog-orchestrator", CAPS),
        )
        .await;

    let worker_tools = direct_catalog(&server, &worker.access_token).await;
    let reviewer_tools = direct_catalog(&server, &reviewer.access_token).await;
    let orchestrator_tools = direct_catalog(&server, &orchestrator.access_token).await;
    for tools in [&worker_tools, &reviewer_tools, &orchestrator_tools] {
        assert_public_catalog_shape(tools);
    }
    assert_worker_tool_schema(&worker_tools);
    assert_role_specific_tools(&worker_tools, &reviewer_tools, &orchestrator_tools);
    assert_worker_message_schema(&worker_tools);
    assert_worker_scope(&server, &worker).await;

    let rebound = assert_reduced_catalog(&server, &machine, &key, &worker).await;
    assert_catalogs(
        "another issuer keeps its project catalog",
        &reviewer_tools,
        &direct_catalog(&server, &reviewer.access_token).await,
    );
    assert_assembled_refusal(
        &server,
        &rebound.access_token,
        "work_claim",
        json!({
            "command_id":uuid::Uuid::new_v4(),"project_id":PROJECT,
            "task_id":"synthetic-catalog-ticket","expected_revision":1,
        }),
        "FORBIDDEN",
    )
    .await;
    assert_revoked_catalog(&server, &rebound).await;
}

fn assert_public_catalog_shape(tools: &BTreeMap<String, Value>) {
    assert!(tools.contains_key("service_info"));
    for name in OWNER_ONLY.iter().chain(PRIVATE_HOOKS) {
        assert!(!tools.contains_key(*name), "unexpected model tool {name}");
    }
    for (name, tool) in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{name}");
    }
}

fn assert_worker_tool_schema(worker_tools: &BTreeMap<String, Value>) {
    assert!(worker_tools.contains_key("work_claim"));
    let submit = &worker_tools["work_submit"]["inputSchema"]["properties"];
    assert_eq!(submit["acceptance_revision"]["type"], "integer");
    assert_eq!(submit["evidence_manifest"]["type"], "object");
    assert!(
        worker_tools["codex_thread_start"]["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("task_id"))
    );
    assert_eq!(
        worker_tools["session_attach_task"]["inputSchema"]["properties"]["task_id"]["type"],
        "string"
    );
    for hidden in [
        "t3_thread_start",
        "source_capture_register",
        "task_handoff_prepare",
    ] {
        assert!(!worker_tools.contains_key(hidden));
    }
    assert_eq!(
        worker_tools["attachment_read"]["inputSchema"]["properties"]["object_version"],
        json!({"type":"integer","minimum":1})
    );
    assert_eq!(
        worker_tools["attachment_read_release"]["inputSchema"]["properties"]["read_hold_id"]["type"],
        "string"
    );
}

fn assert_role_specific_tools(
    worker_tools: &BTreeMap<String, Value>,
    reviewer_tools: &BTreeMap<String, Value>,
    orchestrator_tools: &BTreeMap<String, Value>,
) {
    assert!(!orchestrator_tools.contains_key("attachment_read_release"));
    assert!(!worker_tools.contains_key("review_record"));
    assert!(!worker_tools.contains_key("triage_orchestrate"));
    assert!(reviewer_tools.contains_key("review_record"));
    assert!(orchestrator_tools.contains_key("triage_orchestrate"));
}

fn assert_worker_message_schema(worker_tools: &BTreeMap<String, Value>) {
    let message = &worker_tools["message_send"];
    assert_eq!(message["annotations"]["readOnlyHint"], false);
    let schema = &message["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["command_id"]["format"], "uuid");
    let required = schema["required"]
        .as_array()
        .expect("message_send required inputs");
    assert!(required.iter().any(|field| field == "command_id"));
    assert!(!required.iter().any(|field| field == "task_id"));
    assert_eq!(
        worker_tools["message_mentions_prepare"]["inputSchema"]["properties"]["selections"]
            ["items"]["properties"]["target"]["oneOf"]
            .as_array().unwrap().len(),
        2
    );
}

async fn assert_worker_scope(server: &Assembly, worker: &Credentials) {
    let foreign = send(server.get(&format!("/v1/projects/{OTHER_PROJECT}/settings"), worker)).await;
    assert!(matches!(
        foreign.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    assert_assembled_refusal(
        server,
        &worker.access_token,
        "human_request_answer",
        json!({
            "command_id":uuid::Uuid::new_v4(),"project_id":PROJECT,
            "request_id":"request","expected_revision":1,"response":"answered",
            "answers":[{"question_id":"fixture-question","text":"Synthetic answer"}],
        }),
        "TOOL_UNAVAILABLE",
    )
    .await;
}

async fn assert_reduced_catalog(
    server: &Assembly,
    machine: &Credentials,
    key: &Key,
    worker: &Credentials,
) -> Credentials {
    let reduced_caps = ["project_list", "settings_read", "message_send"];
    let rebound = server
        .enroll(
            machine,
            key,
            &binding("worker", "catalog-worker", &reduced_caps),
        )
        .await;
    assert_eq!(rebound.issuer_id, worker.issuer_id);
    assert_ne!(rebound.issuer_generation, worker.issuer_generation);
    let evicted = send(modern(
        server,
        &worker.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(evicted.status(), StatusCode::UNAUTHORIZED);
    let reload = direct_catalog(server, &rebound.access_token).await;
    assert_eq!(
        reload.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "agent_resolve",
            "command_status",
            "message_send",
            "operation_get",
            "operation_wait",
            "project_list",
            "project_settings_get",
            "service_info"
        ]
    );
    rebound
}

async fn assert_revoked_catalog(server: &Assembly, rebound: &Credentials) {
    server.revoke(rebound, Some(PROJECT)).await;
    let revoked = send(server.get(&format!("/v1/projects/{PROJECT}/settings"), rebound)).await;
    assert!(matches!(
        revoked.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    let no_grant = send(modern(
        server,
        &rebound.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(no_grant.status(), StatusCode::UNAUTHORIZED);
    server.revoke(rebound, None).await;
    let response = send(modern(
        server,
        &rebound.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the paired Swift reference"
)]
async fn paired_enrolled_and_reviewer_catalogs() {
    let Some(reference) = swift_catalog() else {
        return;
    };
    let server = Assembly::start().await;
    let mut unapproved = 0;
    for (scope, roles, swift_scope) in [
        ("enrolled", &["worker"][..], "enrolled"),
        ("reviewer", &["reviewer"][..], "reviewer"),
        ("combined", &["worker", "reviewer"][..], "enrolled"),
    ] {
        let catalog = collect_role_catalog(&server, scope, roles).await;
        unapproved += compare_swift_catalog(scope, &catalog, &reference[swift_scope]["tools_list"]);
    }
    assert_eq!(
        unapproved, 0,
        "unexplained catalog differences across the enrolled scopes"
    );
}

async fn collect_role_catalog(
    server: &Assembly,
    scope: &str,
    roles: &[&str],
) -> BTreeMap<String, Value> {
    let capabilities: BTreeSet<_> = roles
        .iter()
        .flat_map(|role| checklist_api_registry::registry::catalog_capabilities(role))
        .collect();
    let capabilities: Vec<_> = capabilities.into_iter().collect();
    let mut role_tools = BTreeMap::new();
    // A machine workspace has a bounded capability list. Combine catalogs
    // from disjoint grants to observe the complete role vocabulary.
    for (part, capabilities) in capabilities.chunks(128).enumerate() {
        let name = format!("{scope}-{part}");
        let mut binding = binding(roles[0], &name, capabilities);
        binding
            .roles
            .extend(roles.iter().map(|role| (*role).to_owned()));
        binding.workspace_id = format!("catalog-{name}");
        let mut approval = machine_approval(checklist_domain::identity::Permission::Write);
        approval.workspaces[0].id = binding.workspace_id.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let (key, machine) = server.pair_machine_with_approval(&name, approval).await;
        let caller = server.enroll(&machine, &key, &binding).await;
        let tools = modern_catalog(&mut Mcp::new(server.session(&caller))).await;
        let https = direct_catalog(server, &caller.access_token).await;
        assert!(
            tools.keys().eq(https.keys()),
            "{scope} broker changed tool names"
        );
        for (tool, schema) in tools {
            if let Some(old) = role_tools.insert(tool, schema.clone()) {
                assert_eq!(old, schema);
            }
        }
    }
    role_tools
}
