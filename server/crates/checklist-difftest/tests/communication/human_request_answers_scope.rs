//! CL-709 regression tests for takeover-before-answer routing, saved-for-pickup
//! continuation delivery, and `human_request_get` grant, project, and visibility scope.

use super::*;

#[checklist_test_pg::pg_test]
async fn takeover_before_answer_and_saved_for_pickup_deliver_exact_content_to_current_handlers() {
    let c = Case::with_capabilities(FULL_CAPS).await;
    let server = TestServer::start(&c).await;
    let (req_id, req_rev) = seed_request_before_takeover(&c).await;
    let (new_holder, new_orch) = replace_handlers_before_answer(&c).await;

    let answered = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({
                "request_id": req_id,
                "expected_revision": req_rev,
                "response": "answered",
                "explanation": "Delivered after takeover",
                "answers": [{"question_id": "route", "option_ids": ["direct"]}],
            }),
        )
        .await
        .unwrap();
    let recipients: Vec<&str> = answered["message"]["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["recipient_session_id"].as_str().unwrap())
        .collect();
    assert_eq!(recipients.len(), 2, "{recipients:?}");
    assert!(recipients.contains(&new_holder.issuer_id.as_str()));
    assert!(recipients.contains(&new_orch.issuer_id.as_str()));
    for token in [&new_holder.access_token, &new_orch.access_token] {
        let (is_err, inbox) = server
            .mcp_call(token, "session_inbox", json!({"project_id": PROJECT}))
            .await;
        assert!(!is_err, "{inbox}");
        let msg = inbox_message_for_request(&inbox, &req_id);
        assert!(
            msg["body"]
                .as_str()
                .unwrap()
                .contains("Direct path (direct)")
        );
        assert_eq!(
            msg["human_response"]["answers"][0]["selected_options"],
            json!([{"id": "direct", "label": "Direct path"}])
        );
    }
    assert_saved_for_pickup_answer(&c, &server, &new_holder).await;
}

async fn seed_request_before_takeover(c: &Case) -> (String, Value) {
    seed_ticket(c, "takeover-task", "ID-10", true).await;
    workflow(
        c,
        &c.agents[HOLDER].access_token,
        "work_claim",
        json!({"task_id":"takeover-task","expected_revision":1,"phase":"implementation"}),
    )
    .await;
    let req = c
        .worker(
            HOLDER,
            "human_request_create",
            json!({
                "task_id": "takeover-task",
                "title": "Before takeover",
                "questions": [{
                    "id": "route",
                    "type": "choice",
                    "prompt": "Which route?",
                    "options": [{"id": "direct", "label": "Direct path"}],
                }],
            }),
        )
        .await
        .unwrap();
    (id(&req).to_owned(), req["revision"].clone())
}

async fn replace_handlers_before_answer(c: &Case) -> (Credentials, Credentials) {
    let new_holder = enroll_agent(c, "new-holder", &["worker"], FULL_CAPS).await;
    let new_orch = enroll_agent(c, "new-orch", &["orchestrator"], FULL_CAPS).await;
    let rev = ticket_rev(c, "takeover-task").await;
    workflow(
        c,
        &new_holder.access_token,
        "work_takeover",
        json!({"task_id":"takeover-task","expected_revision":rev,"reason":"Replace holder"}),
    )
    .await;
    let trev = triage_rev(c, "triage").await;
    workflow(
        c,
        &new_orch.access_token,
        "triage_orchestrate",
        json!({"triage_id":"triage","expected_revision":trev,"action":"takeover","reason":"Replace orchestrator"}),
    )
    .await;
    revoke_project_grant(c, c.sid(HOLDER)).await;
    revoke_project_grant(c, c.sid(ORCHESTRATOR)).await;
    (new_holder, new_orch)
}

async fn assert_saved_for_pickup_answer(c: &Case, server: &TestServer, claimant: &Credentials) {
    let req = c
        .worker(
            OTHER,
            "human_request_create",
            json!({
                "task_id": FREE,
                "title": "Pickup answer",
                "questions": [{"id": "detail", "type": "text", "prompt": "What next?"}],
            }),
        )
        .await
        .unwrap();
    revoke_project_grant(c, c.sid(OTHER)).await;
    let answered = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({
                "request_id": id(&req),
                "expected_revision": req["revision"],
                "response": "answered",
                "answers": [{"question_id": "detail", "text": "Wait for pickup claimant"}],
            }),
        )
        .await
        .unwrap();
    assert_eq!(answered["message"]["delivery_status"], "saved_for_pickup");
    workflow(
        c,
        &claimant.access_token,
        "work_claim",
        json!({"task_id": FREE, "expected_revision": 1, "phase": "implementation"}),
    )
    .await;
    let (is_err, inbox) = server
        .mcp_call(
            &claimant.access_token,
            "session_inbox",
            json!({"project_id": PROJECT}),
        )
        .await;
    assert!(!is_err, "{inbox}");
    let msg = inbox_message_for_request(&inbox, id(&req));
    assert!(
        msg["body"]
            .as_str()
            .unwrap()
            .contains("Wait for pickup claimant")
    );
    assert_eq!(
        msg["human_response"]["answers"][0]["text"],
        "Wait for pickup claimant"
    );
}

#[checklist_test_pg::pg_test]
async fn human_request_get_enforces_grants_roles_project_ticketless_and_trashed_scope() {
    let c = Case::with_capabilities(FULL_CAPS).await;
    let server = TestServer::start(&c).await;
    let req = c.new_request("Scoped read", "Approve scope?").await;
    c.owner(
        Some(PROJECT),
        "human_request_answer",
        json!({
            "request_id": id(&req),
            "expected_revision": req["revision"],
            "response": "answered",
            "answers": [
                {"question_id": "owner-choice", "text": "Scoped text"},
                {"question_id": "evidence", "result": "passed"},
            ],
        }),
    )
    .await
    .unwrap();
    for (name, role) in [("w", "worker"), ("r", "reviewer"), ("o", "orchestrator")] {
        let agent = enroll_agent(
            &c,
            &format!("scope-{name}"),
            &[role],
            &["human_request_get"],
        )
        .await;
        let tools = server.mcp_list(&agent.access_token).await;
        assert!(
            tools.iter().any(|t| t["name"] == "human_request_get"),
            "{role}"
        );
        let (is_err, read) = server
            .mcp_call(
                &agent.access_token,
                "human_request_get",
                json!({"project_id": PROJECT, "request_id": id(&req)}),
            )
            .await;
        assert!(!is_err, "{role}: {read}");
        assert_eq!(read["responses"][0]["answers"][0]["text"], "Scoped text");
        assert!(read.get("owner_actions").is_none() && read.get("owner_snoozed").is_none());
    }
    assert_capability_and_project_refusals(&c, &server, id(&req)).await;
    assert_hidden_trashed_and_revoked_refusals(&c, &server, id(&req)).await;
}

async fn assert_capability_and_project_refusals(c: &Case, server: &TestServer, request_id: &str) {
    let no_cap = enroll_agent(c, "no-read-cap", &["worker"], &["session_inbox"]).await;
    assert!(
        !server
            .mcp_list(&no_cap.access_token)
            .await
            .iter()
            .any(|t| t["name"] == "human_request_get")
    );
    let (is_err, denied) = server
        .mcp_call(
            &no_cap.access_token,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": request_id}),
        )
        .await;
    assert!(is_err && denied["error"]["code"] == "FORBIDDEN", "{denied}");
    let (status, _) = server
        .http_get_request(&no_cap.access_token, PROJECT, request_id)
        .await;
    assert_eq!(status, 403);

    let reader = enroll_agent(
        c,
        "foreign-project-reader",
        &["worker"],
        &["human_request_get"],
    )
    .await;
    let (is_err, foreign) = server
        .mcp_call(
            &reader.access_token,
            "human_request_get",
            json!({"project_id": OTHER_PROJECT, "request_id": request_id}),
        )
        .await;
    assert!(
        is_err && foreign["error"]["code"] == "FORBIDDEN",
        "{foreign}"
    );
}

async fn assert_hidden_trashed_and_revoked_refusals(
    c: &Case,
    server: &TestServer,
    request_id: &str,
) {
    let reader = enroll_agent(c, "scoped-reader", &["worker"], &["human_request_get"]).await;
    assert_hidden_and_owner_diagnostic(c, server, &reader.access_token).await;
    assert_trashed_and_revoked(c, server, &reader, request_id).await;
}

async fn assert_hidden_and_owner_diagnostic(c: &Case, server: &TestServer, reader_token: &str) {
    seed_foreign_and_ticketless_requests(c).await;
    for hidden in ["foreign-req", "route-conflict:cl-709"] {
        let (is_err, missing) = server
            .mcp_call(
                reader_token,
                "human_request_get",
                json!({"project_id": PROJECT, "request_id": hidden}),
            )
            .await;
        assert!(
            is_err && missing["error"]["code"] == "NOT_FOUND",
            "{hidden}: {missing}"
        );
    }
    let (owner_status, owner_diag) = server
        .http_get_request(
            &c.fixture.owner.access_token,
            PROJECT,
            "route-conflict:cl-709",
        )
        .await;
    assert_eq!(owner_status, 200, "{owner_diag}");
    assert!(owner_diag["data"]["owner_actions"].is_array());
    assert_eq!(owner_diag["data"]["owner_snoozed"], false);
}

async fn assert_trashed_and_revoked(
    c: &Case,
    server: &TestServer,
    reader: &Credentials,
    request_id: &str,
) {
    sqlx::query("UPDATE checklist.tickets SET trashed=true WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    let (is_err, trashed) = server
        .mcp_call(
            &reader.access_token,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": request_id}),
        )
        .await;
    assert!(
        is_err && trashed["error"]["code"] == "NOT_FOUND",
        "{trashed}"
    );

    revoke_project_grant(c, &reader.issuer_id).await;
    let revoked_mcp = server
        .mcp_status(
            &reader.access_token,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": request_id}),
        )
        .await;
    assert!(matches!(revoked_mcp, 401 | 403), "{revoked_mcp}");
    let (revoked_http, _) = server
        .http_get_request(&reader.access_token, PROJECT, request_id)
        .await;
    assert!(matches!(revoked_http, 401 | 403), "{revoked_http}");
}

async fn seed_foreign_and_ticketless_requests(c: &Case) {
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'f-epic','OTH-E1',1,'Other')")
        .bind(OTHER_PROJECT).execute(&c.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) VALUES($1,'f-open',1,'Open','queued',1)")
        .bind(OTHER_PROJECT).execute(&c.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness) VALUES($1,'f-task','OTH-1',1,'f-epic','f-open','Foreign','ready')")
        .bind(OTHER_PROJECT).execute(&c.fixture.pool).await.unwrap();
    sqlx::query(
        r#"INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
             requester_label,form_revision,blocking,state,created_at,form,details)
           VALUES
             ($1,'route-conflict:cl-709',1,NULL,'system','Checklist host',1,false,'pending',
              clock_timestamp(),'{"title":"Host diagnostic","questions":[],"file_requests":[],"blocking":false}',
              '{"host_diagnostic":{"kind":"route_conflict"}}'),
             ($2,'foreign-req',1,'f-task','system','Foreign',1,false,'pending',
              clock_timestamp(),'{"title":"Foreign","questions":[],"file_requests":[],"blocking":false}','{}')"#,
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}
