#[path = "assembly/mod.rs"]
#[allow(
    dead_code,
    reason = "catalog and parity use different parts of the assembled fixture"
)]
mod assembly;
#[path = "identity/fixtures.rs"]
#[allow(
    dead_code,
    reason = "the shared enrollment fixture also supports other gates"
)]
mod identity_fixture;
#[path = "catalog/stdio.rs"]
mod stdio;

use assembly::{Assembly, binding, json_response, send};
use checklist_client::commands::mcp::{Mcp, PROTOCOL};
use identity_fixture::{Key, OTHER_PROJECT, PROJECT, machine_approval};
use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const PRIVATE_HOOKS: &[&str] = &["codex_hook_confirm", "codex_hook_pickup"];
const OWNER_ONLY: &[&str] = &[
    "human_request_answer",
    "checklist_orchestrator_set",
    "backup_retention_set",
    "restore_preview",
    "restore_create",
    "clear_file",
    "clear_schedule_apply",
    "media_publication_preview",
    "task_purge_preview",
    "task_purge",
    "export_project",
];
const CAPS: &[&str] = &[
    "settings_read",
    "project_list",
    "task_context",
    "message_send",
    "message_mentions_prepare",
    "attachment_read",
    "attachment_read_release",
    "session_inbox",
    "message_delivery_list",
    "work_claim",
    "work_submit",
    "codex_thread_start",
    "session_attach_task",
    "review_claim",
    "review_record",
    "review_context",
    "triage_orchestrate",
    "history_list",
    "work_health_get",
];

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled production route manifest"
)]
async fn deployment_manifest_matches_the_public_listener_and_keeps_private_paths_closed() {
    use checklist_api::registry::{Access, deployment_routes};

    let server = Assembly::start().await;
    let routes = deployment_routes().expect("unique deployment method and path pairs");
    assert!(
        routes
            .windows(2)
            .all(|window| (window[0].method, window[0].path.as_str())
                < (window[1].method, window[1].path.as_str()))
    );
    let by_access = |access: Access| -> Vec<_> {
        routes
            .iter()
            .filter(|route| route.access == access)
            .map(|route| (route.method, route.path.as_str()))
            .collect()
    };
    assert_eq!(
        by_access(Access::Operator),
        [
            ("GET", "/health/ready"),
            ("GET", "/metrics"),
            ("GET", "/readyz"),
        ]
    );
    assert_eq!(
        by_access(Access::ShimPrivate),
        [
            ("GET", "/v1/host/hooks/codex/pickup"),
            ("POST", "/v1/host/hooks/codex/confirm"),
        ]
    );
    let client = by_access(Access::Client);
    for path in [
        "/v1/auth/owner/reauth/challenge",
        "/v1/auth/owner/reauth/finish",
    ] {
        assert_eq!(
            client
                .iter()
                .filter(|(_, candidate)| *candidate == path)
                .copied()
                .collect::<Vec<_>>(),
            [("POST", path)]
        );
    }

    for route in routes {
        let path = concrete_route(&route.path);
        let reply =
            send(server.request(Method::from_bytes(route.method.as_bytes()).unwrap(), &path)).await;
        let status = reply.status();
        match route.access {
            Access::Client => assert!(
                !matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ) || matches!(
                    (route.method, route.path.as_str()),
                    ("GET" | "DELETE", "/mcp")
                ),
                "{} {} returned {status}",
                route.method,
                route.path,
            ),
            Access::Operator | Access::ShimPrivate => assert!(
                matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                ),
                "{} {} exposed through the public origin",
                route.method,
                route.path,
            ),
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled reauthentication"
)]
async fn owner_reauth_challenge_issue_is_durably_bounded_and_recovery_still_works() {
    use checklist_domain::identity::Envelope;
    use uuid::Uuid;

    let server = Assembly::start().await;
    let issuer = &server.db.owner.issuer_id;
    let challenge = || {
        server
            .request(Method::POST, "/v1/auth/owner/reauth/challenge")
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({"issuer_id":issuer}).to_string())
    };
    let replies = futures_util::future::join_all((0..8).map(|_| send(challenge()))).await;
    let mut issued = std::collections::BTreeSet::new();
    for reply in replies {
        let (_, reply) = assembly::response_json(reply, StatusCode::OK).await;
        let envelope: Envelope = serde_json::from_value(reply["data"].clone()).unwrap();
        issued.insert(envelope.challenge_id);
    }
    assert_eq!(issued.len(), 4);
    let count = || {
        sqlx::query_as::<_, (i64, i64)>("SELECT count(*),count(b.challenge_id)
            FROM checklist.auth_challenges c LEFT JOIN checklist.identity_challenge_bindings b ON b.challenge_id=c.id
            WHERE c.issuer_id=$1 AND c.purpose='owner_reauth'")
            .bind(issuer).fetch_one(&server.db.pool)
    };
    assert_eq!(count().await.unwrap(), (4, 4));
    let (headers, reply) = json_response(challenge(), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(count().await.unwrap(), (4, 4));

    let mut envelope: Envelope = serde_json::from_value(reply["data"].clone()).unwrap();
    assert!(issued.contains(&envelope.challenge_id));
    envelope.command_id = Uuid::new_v4();
    let finish = |key: &Key| {
        server
            .request(Method::POST, "/v1/auth/owner/reauth/finish")
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"issuer_id":issuer,"challenge_id":envelope.challenge_id,
                    "command_id":envelope.command_id,"signature":key.wire_signature(&envelope),
                })
                .to_string(),
            )
    };
    assert_eq!(
        send(finish(&Key::new())).await.status(),
        StatusCode::FORBIDDEN
    );
    let (headers, current) = json_response(finish(&server.db.owner_key), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let recovered = current["data"]["access_token"].as_str().unwrap();
    json_response(
        server
            .request(Method::GET, "/v1/projects")
            .bearer_auth(recovered),
        StatusCode::OK,
    )
    .await;
    assert!(
        !send(finish(&server.db.owner_key))
            .await
            .status()
            .is_success()
    );
    assert_eq!(count().await.unwrap(), (4, 4));
    sqlx::query(
        "UPDATE checklist.auth_challenges SET expires_at=clock_timestamp()-interval '1 second'
         WHERE issuer_id=$1 AND purpose='owner_reauth'",
    )
    .bind(issuer)
    .execute(&server.db.pool)
    .await
    .unwrap();
    json_response(challenge(), StatusCode::OK).await;
    assert_eq!(count().await.unwrap(), (1, 1));
}

fn concrete_route(template: &str) -> String {
    let fixture_id = "7cf9246d-b6b6-489a-adc7-3f34b667f3ef";
    let mut segments = Vec::new();
    for segment in template.split('/') {
        let value = match segment {
            "{project_id}" => PROJECT,
            "{page}" | "{part}" | "{ordinal}" => "1",
            value if value.starts_with('{') && value.ends_with('}') => fixture_id,
            value => value,
        };
        segments.push(value);
    }
    segments.join("/")
}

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
        assert!(tools.contains_key("service_info"));
        for name in OWNER_ONLY.iter().chain(PRIVATE_HOOKS) {
            assert!(!tools.contains_key(*name), "unexpected model tool {name}");
        }
        for (name, tool) in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{name}");
        }
    }
    assert!(worker_tools.contains_key("work_claim"));
    let submit = &worker_tools["work_submit"]["inputSchema"]["properties"];
    assert_eq!(submit["acceptance_revision"]["type"], "integer");
    assert_eq!(submit["evidence_manifest"]["type"], "object");
    for tool in ["codex_thread_start", "session_attach_task"] {
        assert!(worker_tools[tool]["inputSchema"]["required"].as_array().unwrap().contains(&json!("task_id")));
    }
    for hidden in ["t3_thread_start", "source_capture_register", "task_handoff_prepare"] {
        assert!(!worker_tools.contains_key(hidden));
    }
    assert_eq!(
        worker_tools["attachment_read"]["inputSchema"]["properties"]["object_version"],
        json!({"type":"integer","minimum":1})
    );
    assert!(
        worker_tools["attachment_read_release"]["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("read_hold_id"))
    );
    assert!(!reviewer_tools.contains_key("attachment_read"));
    assert!(!orchestrator_tools.contains_key("attachment_read_release"));
    assert!(!worker_tools.contains_key("review_record"));
    assert!(!worker_tools.contains_key("triage_orchestrate"));
    assert!(reviewer_tools.contains_key("review_record"));
    assert!(orchestrator_tools.contains_key("triage_orchestrate"));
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

    let foreign =
        send(server.get(&format!("/v1/projects/{OTHER_PROJECT}/settings"), &worker)).await;
    assert!(matches!(
        foreign.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    assert_assembled_refusal(
        &server,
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

    let reduced_caps = ["project_list", "settings_read", "message_send"];
    let rebound = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "catalog-worker", &reduced_caps),
        )
        .await;
    assert_eq!(rebound.issuer_id, worker.issuer_id);
    assert_ne!(rebound.issuer_generation, worker.issuer_generation);
    let evicted = send(modern(
        &server,
        &worker.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(evicted.status(), StatusCode::UNAUTHORIZED);
    let reload = direct_catalog(&server, &rebound.access_token).await;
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
    server.revoke(&rebound, Some(PROJECT)).await;
    let revoked = send(server.get(&format!("/v1/projects/{PROJECT}/settings"), &rebound)).await;
    assert!(matches!(
        revoked.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    let no_grant = send(modern(
        &server,
        &rebound.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(no_grant.status(), StatusCode::UNAUTHORIZED);
    server.revoke(&rebound, None).await;
    let response = send(modern(
        &server,
        &rebound.access_token,
        "tools/list",
        json!({}),
    ))
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "requires the paired Swift reference")]
async fn paired_enrolled_and_reviewer_catalogs() {
    let Some(reference) = assembly::reference::swift_catalog() else {
        return;
    };
    let server = Assembly::start().await;
    let mut catalogs = BTreeMap::new();
    for role in ["worker", "reviewer", "orchestrator"] {
        let capabilities = checklist_api::registry::catalog_capabilities(role);
        let capabilities: Vec<_> = capabilities.into_iter().collect();
        let mut role_tools = BTreeMap::new();
        // A machine workspace has a bounded capability list. Combine catalogs
        // from disjoint grants to observe the complete role vocabulary.
        for (part, capabilities) in capabilities.chunks(128).enumerate() {
            let name = format!("{role}-{part}");
            let mut binding = binding(role, &name, capabilities);
            binding.workspace_id = format!("catalog-{name}");
            let mut approval = machine_approval(checklist_domain::identity::Permission::Write);
            approval.workspaces[0].id = binding.workspace_id.clone();
            approval.workspaces[0].capabilities = binding.capabilities.clone();
            let (key, machine) = server.pair_machine_with_approval(&name, approval).await;
            let caller = server
                .enroll(&machine, &key, &binding)
                .await;
            let tools = modern_catalog(&mut Mcp::new(server.session(&caller))).await;
            let https = direct_catalog(&server, &caller.access_token).await;
            assert!(tools.keys().eq(https.keys()), "{role} broker changed tool names");
            for (tool, schema) in tools {
                if let Some(old) = role_tools.insert(tool, schema.clone()) {
                    assert_eq!(old, schema);
                }
            }
        }
        catalogs.insert(role, role_tools);
    }
    let mut unapproved = 0;
    for (scope, role) in [("enrolled", "worker"), ("reviewer", "reviewer")] {
        unapproved += compare_swift_catalog(
            scope,
            &catalogs[role],
            &reference[scope]["tools_list"],
            &catalogs,
        );
    }
    assert_eq!(
        unapproved, 0,
        "unexplained catalog differences across the enrolled and reviewer scopes"
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled signed command path"
)]
async fn invalid_owner_proof_is_forbidden_without_a_command_receipt() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let wrong_signer = Key::new();
    for (method, args) in [
        (
            "project_edit",
            json!({"expected_revision":1,"name":"Synthetic project edit"}),
        ),
        (
            "task_purge_preview",
            json!({"task_id":"synthetic-task","expected_revision":1}),
        ),
    ] {
        let issued = server.mint(owner).await;
        let envelope = server
            .owner_headers(method, Some(PROJECT), &args, &issued)
            .await;
        let request = assembly::sign(
            server.command(method, Some(PROJECT), &args, owner, &issued),
            owner,
            &envelope,
            &wrong_signer,
        );
        let (_, error) = json_response(request, StatusCode::FORBIDDEN).await;
        assert_eq!(error["error"]["code"], "OWNER_PROOF_REFUSED", "{method}");
        assert!(error.get("command_id").is_none());
        assert!(error.get("command_outcome").is_none());
        let present: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1)")
                .bind(issued.id.to_string())
                .fetch_one(&server.db.pool)
                .await
                .unwrap();
        assert!(!present, "{method}");
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled owner receipts"
)]
async fn revoked_owner_grant_keeps_exact_command_and_operation_recovery_ids() {
    use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose};

    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let key = Key::new();
    let target = key.target("other-owner-device", KeyPurpose::OwnerSigning);
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let enrollment = identity_fixture::sign_command(
        &server.db,
        "POST /v1/auth/owner/enrollments",
        None,
        &json!({"purpose":purpose,"target":target,"machine":null}),
    )
    .await;
    let (_, approval) = server
        .db
        .service
        .approve_enrollment(
            &owner.access_token,
            enrollment.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .unwrap();
    let other = identity_fixture::pair(
        &server.db.service,
        Audience::Owner,
        &approval.unwrap(),
        &key,
    )
    .await;
    let edit = server.mint(owner).await;
    let args = json!({"expected_revision":1,"name":"Synthetic receipt recovery"});
    let proof = server
        .owner_headers("project_edit", Some(PROJECT), &args, &edit)
        .await;
    let submit = || {
        assembly::sign(
            server.command("project_edit", Some(PROJECT), &args, owner, &edit),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (_, committed) = json_response(submit(), StatusCode::OK).await;
    assert_eq!(committed["command_id"], edit.id.to_string());
    let (_, operation) = assembly::response_json(
        server
            .owner_command(
                "task_purge_preview",
                Some(PROJECT),
                &json!({"task_id":"synthetic-task","expected_revision":1}),
            )
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    let op_id = operation["operation_id"].as_str().unwrap();
    let op_command = operation["command_id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&owner.issuer_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    for (request, expected) in [
        (submit(), edit.id.to_string()),
        (
            server.get(&format!("/v1/commands/{}", edit.id), owner),
            edit.id.to_string(),
        ),
        (
            server.get(&format!("/v1/commands/{op_command}"), owner),
            op_command.to_owned(),
        ),
        (
            server.get(&format!("/v1/operations/{op_id}"), owner),
            op_command.to_owned(),
        ),
        (
            server.get_query(
                &format!("/v1/operations/{op_id}/wait"),
                owner,
                &[("wait_seconds", "1")],
            ),
            op_command.to_owned(),
        ),
    ] {
        let (_, reply) = json_response(request, StatusCode::CONFLICT).await;
        assert_eq!(reply["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(reply["command_id"], expected);
        assert!(reply.get("data").is_none());
    }
    let (_, mismatch) = json_response(
        server.command(
            "project_edit",
            Some(PROJECT),
            &json!({"expected_revision":1,"name":"A different intent"}),
            owner,
            &edit,
        ),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(mismatch.get("command_id").is_none());
    let (_, wrong_method) = json_response(
        server.command("project_archive", Some(PROJECT), &args, owner, &edit),
        StatusCode::FORBIDDEN,
    ).await;
    assert!(wrong_method.get("command_id").is_none());
    let (_, wrong_scope) = json_response(
        server.command("project_edit", Some(OTHER_PROJECT), &args, owner, &edit),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(wrong_scope["error"]["code"], "IDEMPOTENCY_CONFLICT");
    assert!(wrong_scope.get("command_id").is_none());
    let (_, wrong_device) = json_response(
        server.get(&format!("/v1/commands/{}", edit.id), &other),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(wrong_device.get("command_id").is_none());
    let (_, unknown) = json_response(
        server.get(&format!("/v1/commands/{}", uuid::Uuid::new_v4()), owner),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert!(unknown.get("command_id").is_none());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.commands WHERE command_id=$1")
            .bind(edit.id.to_string())
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let project: (String, i64) =
        sqlx::query_as("SELECT name,revision FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(project, ("Synthetic receipt recovery".to_owned(), 2));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled MCP command admission"
)]
async fn mcp_command_metadata_supplies_the_id_and_refuses_argument_disagreement() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "metadata-command", CAPS))
        .await;
    let recipient = server
        .enroll(&machine, &key, &binding("worker", "metadata-recipient", CAPS))
        .await;
    let admitted = server.mint(&worker).await;
    let disputed = server.mint(&worker).await;
    let conflicting_metadata = uuid::Uuid::new_v4();
    let call = |id, proof: Option<&str>, arguments: Value| {
        let mut metadata = json!({"checklist/command-id":id});
        if let Some(proof) = proof {
            metadata["checklist/command-admission"] = json!(proof);
        }
        modern(
            &server,
            &worker.access_token,
            "tools/call",
            json!({
                "name":"message_send","arguments":arguments,
                "_meta":metadata,
            }),
        )
        .header("Mcp-Name", "message_send")
    };
    let args = json!({"project_id":PROJECT,"body":"Synthetic metadata note",
        "recipient":{"kind":"session","session_id":recipient.issuer_id}});
    let refused = json_response(call(disputed.id, None, args.clone()), StatusCode::OK).await.1;
    let refusal = &refused["result"]["structuredContent"];
    assert_eq!(refusal["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    assert_eq!(refusal["command_id"], json!(disputed.id));
    assert_eq!(refusal["command_outcome"], "unknown");
    let first = json_response(
        call(admitted.id, Some(&admitted.proof), args.clone()),
        StatusCode::OK,
    )
    .await
    .1;
    assert_eq!(
        first["result"]["structuredContent"]["command_id"],
        admitted.id.to_string()
    );
    assert_eq!(
        first["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    let replay = json_response(call(admitted.id, None, args.clone()), StatusCode::OK)
        .await
        .1;
    assert_eq!(replay["result"], first["result"]);
    let mut conflict = args;
    conflict["command_id"] = json!(disputed.id);
    let reply = json_response(
        call(conflicting_metadata, Some(&disputed.proof), conflict),
        StatusCode::OK,
    )
    .await
    .1;
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "INVALID_INPUT"
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.commands
        WHERE command_id=ANY($1)",
    )
    .bind(vec![
        admitted.id.to_string(),
        disputed.id.to_string(),
        conflicting_metadata.to_string(),
    ])
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled HTTPS event stream"
)]
async fn quiet_https_event_stream_delivers_two_heartbeats() {
    let server = Assembly::start().await;
    let mut reply = send(
        server
            .get("/v1/events", &server.db.owner)
            .timeout(std::time::Duration::from_secs(45)),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "text/event-stream");

    let mut wire = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(40), async {
        while wire
            .windows(b": heartbeat\n\n".len())
            .filter(|frame| *frame == b": heartbeat\n\n")
            .count()
            < 2
        {
            let bytes = reply
                .chunk()
                .await
                .unwrap()
                .expect("quiet HTTPS stream closed before its heartbeat");
            wire.extend_from_slice(&bytes);
            assert!(wire.len() < 4096, "the quiet stream must stay bounded");
        }
    })
    .await
    .expect("the quiet HTTPS stream must deliver successive heartbeats");
    assert!(wire.starts_with(b"event: ready\n"));
}

#[tokio::test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "requires assembled project reads")]
async fn global_project_reads_refuse_unbounded_grant_coverage() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    sqlx::query(
        "WITH added AS (
           INSERT INTO checklist.projects
             (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
              settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
           SELECT 'coverage-' || n,1,'Coverage fixture','ID','owner_only',1,1,1,1,30,1,1,1
           FROM generate_series(1,2048) n RETURNING id
         )
         INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
         SELECT id,$1,1,'[]' FROM added",
    )
    .bind(&owner.issuer_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (_, reply) = json_response(server.get("/v1/projects", owner), StatusCode::CONFLICT).await;
    assert_eq!(reply["error"]["code"], "CONFLICT");
    json_response(
        server.get(&format!("/v1/projects/{PROJECT}/taxonomy"), owner),
        StatusCode::OK,
    ).await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the 3I production registry and HTTPS server"
)]
async fn transport_profiles_and_private_hooks() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "transport-worker", CAPS))
        .await;
    let alternate = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "transport-alternate", CAPS),
        )
        .await;
    let access = &worker.access_token;

    let malformed = server
        .request(Method::POST, "/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{invalid");
    let anonymous = send(malformed.try_clone().unwrap()).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let bad_origin = send(
        malformed
            .try_clone()
            .unwrap()
            .bearer_auth(access)
            .header(header::ORIGIN, "https://outside.invalid"),
    )
    .await;
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let wrong_audience = send(malformed.bearer_auth(&machine.access_token)).await;
    assert_eq!(wrong_audience.status(), StatusCode::UNAUTHORIZED);

    let modern_get = send(
        server
            .get("/mcp", &worker)
            .header("Mcp-Protocol-Version", PROTOCOL),
    )
    .await;
    assert_eq!(modern_get.status(), StatusCode::METHOD_NOT_ALLOWED);
    let modern_reply = send(modern(&server, access, "tools/list", json!({}))).await;
    assert_eq!(modern_reply.status(), StatusCode::OK);
    assert!(!modern_reply.headers().contains_key("mcp-session-id"));
    let actual = direct_catalog(&server, access).await;

    for version in ["2025-11-25", "2025-03-26"] {
        let initialize = rpc(
            1,
            "initialize",
            json!({
                "protocolVersion":version, "capabilities":{},
                "clientInfo":{"name":"checklist-3i","version":"1"},
            }),
        );
        let (headers, reply) =
            json_response(legacy(&server, access, &initialize), StatusCode::OK).await;
        assert_eq!(reply["result"]["protocolVersion"], version);
        assert_ne!(
            reply["result"]["capabilities"]["tools"]["listChanged"],
            true
        );
        let session = headers["mcp-session-id"]
            .to_str()
            .expect("legacy session header");
        assert!(!session.is_empty());
        let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let notification = send(
            legacy(&server, access, &notify)
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        let list = rpc(2, "tools/list", json!({}));
        let cross_issuer = send(
            legacy(&server, &alternate.access_token, &list)
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert!(matches!(
            cross_issuer.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ));
        let mut items = BTreeMap::new();
        let mut cursor = Value::Null;
        for _ in 0..16 {
            let params = list_params(&cursor);
            let (_, reply) = json_response(
                legacy(&server, access, &rpc(2, "tools/list", params))
                    .header("Mcp-Protocol-Version", version)
                    .header("Mcp-Session-Id", session),
                StatusCode::OK,
            )
            .await;
            cursor = append_tools(&mut items, &reply);
            if cursor.is_null() {
                break;
            }
        }
        assert!(cursor.is_null(), "legacy catalog exceeds 16 pages");
        assert_catalogs("legacy versus modern HTTPS", &actual, &items);
        let (_, invalid_cursor) = json_response(
            legacy(
                &server,
                access,
                &rpc(3, "tools/list", json!({"cursor":"stale"})),
            )
            .header("Mcp-Protocol-Version", version)
            .header("Mcp-Session-Id", session),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(invalid_cursor["error"]["code"], -32602);
        let mut stream = send(
            server
                .get("/mcp", &worker)
                .header(header::ACCEPT, "text/event-stream")
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert_eq!(stream.status(), StatusCode::OK);
        assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
        let heartbeat = tokio::time::timeout(std::time::Duration::from_secs(2), stream.chunk())
            .await
            .expect("legacy GET first frame")
            .expect("legacy frame read")
            .expect("legacy stream opened");
        assert!(heartbeat.starts_with(b":"));
        drop(stream);
        let deleted = send(
            server
                .request(Method::DELETE, "/mcp")
                .bearer_auth(access)
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert!(deleted.status().is_success());
        let removed = send(
            legacy(&server, access, &list)
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert_eq!(removed.status(), StatusCode::NOT_FOUND);
    }

    let (headers, reply) = json_response(
        modern(&server, access, "resources/list", json!({})),
        StatusCode::OK,
    )
    .await;
    assert!(!headers.contains_key("mcp-session-id"));
    let resources = reply["result"]["resources"]
        .as_array()
        .expect("resources/list");
    for uri in ["checklist://service/status", "checklist://projects"] {
        assert!(resources.iter().any(|resource| resource["uri"] == uri));
    }
    let unknown = send(modern(
        &server,
        access,
        "nonexistent_test_method",
        json!({}),
    ))
    .await;
    assert!(matches!(
        unknown.status(),
        StatusCode::OK | StatusCode::BAD_REQUEST
    ));
    let reply: Value = serde_json::from_slice(&unknown.bytes().await.unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply.get("result").is_none());

    for (method, path) in [
        (Method::POST, "/v1/host/hooks/codex/confirm"),
        (Method::GET, "/v1/host/hooks/codex/pickup"),
        (Method::GET, "/readyz"),
        (Method::GET, "/metrics"),
    ] {
        let forbidden = send(server.request(method, path).bearer_auth(access)).await;
        assert_eq!(
            forbidden.status(),
            StatusCode::NOT_FOUND,
            "{path} must not be publicly forwarded"
        );
    }
    for method in PRIVATE_HOOKS {
        assert_assembled_refusal(
            &server, &worker.access_token, method, json!({
                "project_id":PROJECT,"command_id":uuid::Uuid::new_v4(),"session_id":worker.issuer_id,
            }), "TOOL_UNAVAILABLE",
        ).await;
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled broker challenge and enroll routes"
)]
async fn broker_challenge_rejects_copied_binding_without_key() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let binding = binding("worker", "copied-binding", CAPS);
    let (_, challenge) = json_response(
        server
            .request(Method::POST, "/v1/auth/agents/challenge")
            .bearer_auth(&machine.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_string(&binding).unwrap()),
        StatusCode::OK,
    )
    .await;
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let denied = send(server.agent_finish(&machine, &Key::new(), &binding, &envelope)).await;
    assert!(matches!(
        denied.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let admitted = server.enroll(&machine, &key, &binding).await;
    json_response(
        server.get(&format!("/v1/projects/{PROJECT}/settings"), &admitted),
        StatusCode::OK,
    )
    .await;
}

fn rpc(id: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn modern(server: &Assembly, bearer: &str, method: &str, mut params: Value) -> RequestBuilder {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    params["_meta"]["io.modelcontextprotocol/clientInfo"] =
        json!({"name":"checklist-3i","version":"1"});
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    server
        .request(Method::POST, "/mcp")
        .bearer_auth(bearer)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .body(rpc(1, method, params).to_string())
}

fn legacy(server: &Assembly, bearer: &str, body: &Value) -> RequestBuilder {
    server
        .request(Method::POST, "/mcp")
        .bearer_auth(bearer)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .body(body.to_string())
}

fn list_params(cursor: &Value) -> Value {
    if cursor.is_null() {
        json!({})
    } else {
        json!({"cursor":cursor})
    }
}

async fn modern_catalog(mcp: &mut Mcp) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::new();
    let mut cursor = Value::Null;
    for _ in 0..16 {
        let out = mcp
            .exchange(rpc(1, "tools/list", list_params(&cursor)))
            .await;
        let next = append_tools(&mut items, &out);
        if next.is_null() {
            return items;
        }
        assert_ne!(next, cursor, "catalog cursor made no progress");
        cursor = next;
    }
    panic!("modern catalog exceeds 16 pages");
}

async fn direct_catalog(server: &Assembly, bearer: &str) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::new();
    let mut cursor = Value::Null;
    for _ in 0..16 {
        let (_, out) = json_response(
            modern(server, bearer, "tools/list", list_params(&cursor)),
            StatusCode::OK,
        )
        .await;
        let next = append_tools(&mut items, &out);
        if next.is_null() {
            return items;
        }
        assert_ne!(next, cursor, "HTTPS catalog cursor made no progress");
        cursor = next;
    }
    panic!("HTTPS catalog exceeds 16 pages");
}

fn append_tools(entries: &mut BTreeMap<String, Value>, reply: &Value) -> Value {
    assert_eq!(reply["jsonrpc"], "2.0");
    assert!(
        reply.get("error").is_none(),
        "catalog returned a protocol error"
    );
    let result = &reply["result"];
    for tool in result["tools"].as_array().expect("catalog tools array") {
        let name = tool["name"].as_str().expect("tool name");
        assert!(
            entries.insert(name.to_owned(), tool.clone()).is_none(),
            "duplicate tool {name}"
        );
    }
    if let Some(cursor) = result["nextCursor"].as_str() {
        assert!(!cursor.is_empty());
    }
    result["nextCursor"].clone()
}

fn compare_swift_catalog(
    role: &str,
    rust: &BTreeMap<String, Value>,
    swift: &Value,
    role_catalogs: &BTreeMap<&str, BTreeMap<String, Value>>,
) -> usize {
    let mut baseline = BTreeMap::new();
    assert!(
        append_tools(&mut baseline, swift).is_null(),
        "{role} Swift catalog must be complete"
    );
    for hook in PRIVATE_HOOKS {
        assert!(
            !baseline.contains_key(*hook),
            "{role} Swift catalog exposes {hook}"
        );
        assert!(
            !rust.contains_key(*hook),
            "{role} Rust catalog exposes {hook}"
        );
    }
    for name in OWNER_ONLY {
        assert!(
            !rust.contains_key(*name),
            "{role} model catalog exposes owner tool {name}"
        );
    }
    let mut differences = Vec::new();
    let names: BTreeSet<_> = rust.keys().chain(baseline.keys()).collect();
    for name in names {
        catalog_differences(
            name,
            "",
            baseline.get(name),
            rust.get(name),
            &mut differences,
        );
    }
    let mut unexplained = 0;
    for (name, path, old, new) in &differences {
        let reason = if path.is_empty() && new.is_none() && OWNER_ONLY.contains(name) {
            Some("owner actions use the signed owner HTTP route (server API authentication)")
        } else if path.is_empty()
            && new.is_none()
            && role_catalogs
                .values()
                .any(|tools| tools.contains_key(*name))
        {
            Some("the Rust catalog restricts this tool to another role (server API MCP scope)")
        } else if matches!(role, "enrolled" | "reviewer")
            && path == "/inputSchema/properties/command_id/description"
            && new.and_then(Value::as_str).is_some_and(|description| description.starts_with(
                "Omit for a new command so the broker can obtain a server-issued ID."
            ))
        {
            Some("the Rust broker supplies a server-issued command ID for new writes (server command admission)")
        } else if matches!(role, "enrolled" | "reviewer")
            && path == "/inputSchema/required"
            && let (Some(old), Some(new)) = (old.and_then(Value::as_array), new.and_then(Value::as_array))
        {
            let old_required: BTreeSet<_> = old.iter().filter_map(Value::as_str).collect();
            let new_required: BTreeSet<_> = new.iter().filter_map(Value::as_str).collect();
            if old_required == new_required {
                Some("JSON Schema required properties are an unordered set")
            } else if old_required.difference(&new_required).copied().eq(["command_id"])
                && new_required.is_subset(&old_required)
            {
                Some("the Rust broker supplies a server-issued command ID for new writes (server command admission)")
            } else {
                None
            }
        } else {
            intended_catalog_change(role, name, path, old.is_some(), new.is_some())
        };
        unexplained += usize::from(reason.is_none());
        let difference = json!({
            "scope":role,"tool":name,"field":if path.is_empty() { "/" } else { path },
            "swift_present":old.is_some(),"rust_present":new.is_some(),
            "swift":old,"rust":new,"reason":reason,
        });
        println!("CATALOG_DIFF {difference}");
    }
    println!(
        "CATALOG_SUMMARY {role} swift={} rust={} differences={} unexplained={unexplained}",
        baseline.len(),
        rust.len(),
        differences.len()
    );
    unexplained
}

type CatalogDifference<'a> = (&'a str, String, Option<&'a Value>, Option<&'a Value>);

fn catalog_differences<'a>(
    tool: &'a str,
    pointer: &str,
    old: Option<&'a Value>,
    new: Option<&'a Value>,
    differences: &mut Vec<CatalogDifference<'a>>,
) {
    if old == new {
        return;
    }
    if let (Some(old), Some(new)) = (
        old.and_then(Value::as_object),
        new.and_then(Value::as_object),
    ) {
        let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        for key in keys {
            let key_pointer = key.replace('~', "~0").replace('/', "~1");
            catalog_differences(
                tool,
                &format!("{pointer}/{key_pointer}"),
                old.get(key),
                new.get(key),
                differences,
            );
        }
    } else {
        differences.push((tool, pointer.to_owned(), old, new));
    }
}

fn intended_catalog_change(
    role: &str,
    name: &str,
    path: &str,
    swift: bool,
    rust: bool,
) -> Option<&'static str> {
    match (role, name, path, swift, rust) {
        ("disconnected" | "setup", "service_info", "/description", true, true) => Some(
            "legacy local bootstrap and Rust verified-machine setup use different connection guidance",
        ),
        ("enrolled" | "reviewer", "project_create", "", true, false) => Some(
            "the broker exposes first-project creation only in verified setup; the owner has a signed HTTP route",
        ),
        (_, "source_review_execute", "", true, false) => {
            Some("the server API retires the Swift source execution tool")
        }
        (_, "session_register", "", true, false) => {
            Some("session registration requires the machine-attested enrollment endpoint")
        }
        _ => None,
    }
}

fn assert_catalogs(role: &str, rust: &BTreeMap<String, Value>, baseline: &BTreeMap<String, Value>) {
    assert_eq!(
        rust.keys().collect::<Vec<_>>(),
        baseline.keys().collect::<Vec<_>>(),
        "{role} catalog tool names"
    );
    for (name, tool) in rust {
        assert_eq!(
            tool, &baseline[name],
            "{role}/{name} catalog definition differs"
        );
    }
}

async fn assert_assembled_refusal(
    server: &Assembly,
    bearer: &str,
    tool: &str,
    args: Value,
    code: &str,
) {
    let (_, reply) = json_response(
        modern(
            server,
            bearer,
            "tools/call",
            json!({"name":tool,"arguments":args}),
        )
        .header("Mcp-Name", tool),
        StatusCode::OK,
    )
    .await;
    assert!(reply.get("error").is_none(), "expected an MCP tool error");
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(reply["result"]["structuredContent"]["error"]["code"], code);
    assert_eq!(reply["result"]["content"][0]["type"], "text");
}

#[test]
fn catalog_pages_preserve_case_sensitive_names_and_complete_tool_schema() {
    let schema = json!({"name":"message_send","inputSchema":{"type":"object",
        "additionalProperties":false},"annotations":{"readOnlyHint":false}});
    let first = json!({"jsonrpc":"2.0","result":{"tools":[schema],"nextCursor":"page-2"}});
    let last = json!({"jsonrpc":"2.0","result":{"tools":[{"name":"Message_Send"}]}});
    let mut entries = BTreeMap::new();
    assert_eq!(append_tools(&mut entries, &first), "page-2");
    assert!(append_tools(&mut entries, &last).is_null());
    assert_eq!(entries["message_send"], schema);
    assert_eq!(entries.len(), 2);
}
