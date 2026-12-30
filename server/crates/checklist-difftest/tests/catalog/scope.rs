#[checklist_test_pg::pg_test]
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
    assert!(!tools.contains_key("agent_resolve") && !tools.contains_key("agent_message_send"));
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

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled grant checks"
)]
async fn full_worker_grant_calls_new_catalog_tools_without_owner_authority() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(&["full"]).await;
    let mut attested = binding("worker", "full-worker", &["full"]);
    attested.roles.insert("reviewer".into());
    let worker = server.enroll(&machine, &key, &attested).await;
    let catalog = direct_catalog(&server, &worker.access_token).await;
    assert_public_catalog_shape(&catalog);
    assert!(catalog.contains_key("attachment_missing_list"));
    assert!(catalog.contains_key("review_record"));
    assert!(catalog.contains_key("triage_orchestrate"));
    let reply = catalog_tool(
        &server,
        &worker,
        "attachment_missing_list",
        json!({"project_id":PROJECT}),
    )
    .await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");

    let scoped_page = send(server.get("/v1/tickets", &worker)).await;
    assert_eq!(scoped_page.status(), StatusCode::OK);
    let view = json!({"view":{"surface":"tickets","status_filter":"all","tag_filter":"all",
        "group_by":"none","order_by":"manual"}});
    let filter = checklist_domain::identity::encode_secret(
        &checklist_domain::media_authoring::canonical_query_filter(&view).unwrap(),
    );
    let owner_page = send(server.get_query("/v1/tickets", &worker, &[("filter", &filter)])).await;
    assert_eq!(owner_page.status(), StatusCode::FORBIDDEN);
    assert_worker_scope(&server, &worker).await;
    assert_owner_answer_refused(&server, &worker).await;
    assert_owner_switch_refused(&server, &worker).await;

    let caps = ["project_list"];
    let attested = binding("worker", "explicit-worker", &caps);
    let explicit = server.enroll(&machine, &key, &attested).await;
    let catalog = direct_catalog(&server, &explicit.access_token).await;
    assert!(catalog.contains_key("project_list"));
    assert!(!catalog.contains_key("attachment_missing_list"));
}

async fn assert_owner_answer_refused(server: &Assembly, worker: &Credentials) {
    let answer = json!({
        "request_id":"request","expected_revision":1,"response":"answered",
        "answers":[{"question_id":"verify","text":"Synthetic answer"}],
    });
    let admission = server.mint(worker).await;
    let response = send(server.command(
        "human_request_answer",
        Some(PROJECT),
        &answer,
        worker,
        &admission,
    ))
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let request: (i64, String) = sqlx::query_as(
        "SELECT revision::bigint, state FROM checklist.human_requests
         WHERE project_id=$1 AND id='request'",
    )
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(request, (1, "open".into()));
}

async fn assert_owner_switch_refused(server: &Assembly, worker: &Credentials) {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&server.db.pool)
        .await
        .unwrap();
    support::assert_admitted_refusal(
        server,
        worker,
        "project_settings_save",
        json!({
            "project_id":PROJECT,"expected_revision":1,"reason":"Synthetic switch refusal",
            "name":"Must not save","policy":{"agent_rule_changes":"owner_only"},
        }),
        "HUMAN_CHANNEL_REQUIRED",
    )
    .await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled grant checks"
)]
async fn signed_grant_validates_catalog_without_a_count_limit() {
    let server = Assembly::start().await;
    let caps = checklist_api_registry::registry::catalog_capabilities("worker");
    assert!(caps.len() >= 129);
    assert_eq!(
        signed_machine_grant(&server, json!(caps)).await,
        StatusCode::OK
    );
    assert_eq!(
        signed_machine_grant(&server, json!(["full"])).await,
        StatusCode::OK
    );
    for rejected in [
        json!(["not_in_the_catalog"]),
        json!(["human_request_answer"]),
        json!(["agent_message_send"]),
        json!(["agent_resolve"]),
        json!(["full", "project_list"]),
        json!(["project_list", "project_list"]),
    ] {
        let status = signed_machine_grant(&server, rejected).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

async fn signed_machine_grant(server: &Assembly, caps: Value) -> StatusCode {
    use checklist_domain::identity::{EnrollmentPurpose, KeyPurpose, Permission};

    let key = Key::new();
    let key_id = format!("capability-grant-{}", uuid::Uuid::new_v4());
    let target = key.target(&key_id, KeyPurpose::MachineAttestation);
    let mut approval = json!(machine_approval(Permission::Write));
    approval["workspaces"][0]["capabilities"] = caps;
    let body =
        json!({"purpose":EnrollmentPurpose::MachineEnroll,"target":target,"machine":approval});
    let admission = server.mint(&server.db.owner).await;
    let path = "/v1/auth/machines/enrollments";
    let proof = server
        .owner_headers(
            "POST /v1/auth/machines/enrollments",
            None,
            &body,
            &admission,
        )
        .await;
    let request = server
        .request(Method::POST, path)
        .bearer_auth(&server.db.owner.access_token)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Checklist-Command-Id", admission.id.to_string())
        .header("Checklist-Command-Admission", &admission.proof)
        .body(body.to_string());
    send(assembly::sign(
        request,
        &server.db.owner,
        &proof,
        &server.db.owner_key,
    ))
    .await
    .status()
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

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled role catalogs"
)]
async fn enrolled_and_reviewer_catalogs_omit_private_and_owner_tools() {
    let server = Assembly::start().await;
    for (scope, roles) in [
        ("enrolled", &["worker"][..]),
        ("reviewer", &["reviewer"][..]),
        ("combined", &["worker", "reviewer"][..]),
    ] {
        let catalog = collect_role_catalog(&server, scope, roles).await;
        assert_catalog_omits_restricted(scope, &catalog);
    }
}

fn assert_catalog_omits_restricted(scope: &str, catalog: &BTreeMap<String, Value>) {
    assert!(!catalog.is_empty(), "{scope} catalog must not be empty");
    for hook in PRIVATE_HOOKS { assert!(!catalog.contains_key(*hook), "{scope} exposes {hook}"); }
    for name in OWNER_ONLY { assert!(!catalog.contains_key(*name), "{scope} exposes owner tool {name}"); }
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
    let mut binding = binding(roles[0], scope, &capabilities);
    binding
        .roles
        .extend(roles.iter().map(|role| (*role).to_owned()));
    binding.workspace_id = format!("catalog-{scope}");
    let mut approval = machine_approval(checklist_domain::identity::Permission::Write);
    approval.workspaces[0].id = binding.workspace_id.clone();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    let (key, machine) = server.pair_machine_with_approval(scope, approval).await;
    let caller = server.enroll(&machine, &key, &binding).await;
    let tools = modern_catalog(&mut Mcp::new(server.session(&caller))).await;
    let https = direct_catalog(server, &caller.access_token).await;
    assert!(
        tools.keys().eq(https.keys()),
        "{scope} broker changed tool names"
    );
    tools
}
