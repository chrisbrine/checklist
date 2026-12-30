//! CL-709 ME-132 reproduction test: mixed choice + free-text answer delivery,
//! post-takeover discovery via `tools/list` and `task_context`, and MCP/HTTP `human_request_get`.

use super::*;

#[checklist_test_pg::pg_test]
async fn me_132_mixed_answer_delivers_exact_content_and_reads_after_takeover() {
    let c = Case::with_capabilities(FULL_CAPS).await;
    let server = TestServer::start(&c).await;
    seed_ticket(&c, "me-132", "ME-132", true).await;
    workflow(
        &c,
        &c.agents[HOLDER].access_token,
        "work_claim",
        json!({"task_id":"me-132","expected_revision":1,"phase":"implementation"}),
    )
    .await;
    let request = create_me_132_request(&c).await;
    let owner_text = "  Keep warm lantern lighting.\nNo text overlays.  ";
    let explanation = "Prefer high contrast for mobile.";
    let answered = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({
                "request_id": id(&request),
                "expected_revision": request["revision"],
                "response": "answered",
                "explanation": explanation,
                "answers": [
                    {"question_id": "image_source", "option_ids": ["generate"]},
                    {"question_id": "direction", "text": owner_text},
                ],
            }),
        )
        .await
        .unwrap();
    assert_eq!(c.copies(&answered["message"]), ["holder", "orchestrator"]);
    assert_me_132_inbox_deliveries(&c, &server, id(&request), owner_text, explanation).await;
    let successor = takeover_me_132_as_successor(&c).await;
    assert_me_132_successor_reads(
        &server,
        &successor,
        (&request, &answered),
        (owner_text, explanation),
    )
    .await;
}

async fn create_me_132_request(c: &Case) -> Value {
    c.worker(
        ORCHESTRATOR,
        "human_request_create",
        json!({
            "task_id": "me-132",
            "title": "ME-132 image source",
            "questions": [
                {
                    "id": "image_source",
                    "type": "choice",
                    "prompt": "Which image source should we use?",
                    "options": [
                        {"id": "stock", "label": "Use curated stock art"},
                        {"id": "generate", "label": "Generate bespoke art"},
                    ],
                },
                {"id": "direction", "type": "text", "prompt": "Any visual constraints?"},
            ],
        }),
    )
    .await
    .unwrap()
}

async fn assert_me_132_inbox_deliveries(
    c: &Case,
    server: &TestServer,
    request_id: &str,
    owner_text: &str,
    explanation: &str,
) {
    for agent in [ORCHESTRATOR, HOLDER] {
        let (is_err, inbox) = server
            .mcp_call(
                &c.agents[agent].access_token,
                "session_inbox",
                json!({"project_id": PROJECT}),
            )
            .await;
        assert!(!is_err, "{inbox}");
        let msg = inbox_message_for_request(&inbox, request_id);
        let body = msg["body"].as_str().unwrap();
        assert!(
            body.contains("Ticket metadata: ME-132. Human response saved for form 1: answered.")
        );
        assert!(body.contains("Generate bespoke art (generate)"), "{body}");
        assert!(body.contains(owner_text), "{body}");
        assert!(body.contains(explanation), "{body}");
        let hr = &msg["human_response"];
        assert_eq!(hr["answers"][0]["option_ids"], json!(["generate"]));
        assert_eq!(
            hr["answers"][0]["selected_options"],
            json!([{"id": "generate", "label": "Generate bespoke art"}])
        );
        assert_eq!(hr["answers"][0]["options"].as_array().unwrap().len(), 2);
        assert_eq!(hr["answers"][1]["text"], owner_text);
        assert_eq!(hr["explanation"], explanation);
    }
}

async fn takeover_me_132_as_successor(c: &Case) -> Credentials {
    let successor = enroll_agent(
        c,
        "me-132-successor",
        &["worker", "orchestrator"],
        FULL_CAPS,
    )
    .await;
    let rev = ticket_rev(c, "me-132").await;
    workflow(
        c,
        &successor.access_token,
        "work_takeover",
        json!({"task_id":"me-132","expected_revision":rev,"reason":"Successor taking over"}),
    )
    .await;
    let trev = triage_rev(c, "triage").await;
    workflow(
        c,
        &successor.access_token,
        "triage_orchestrate",
        json!({"triage_id":"triage","expected_revision":trev,"action":"takeover","reason":"New orchestrator"}),
    )
    .await;
    successor
}

async fn assert_me_132_successor_reads(
    server: &TestServer,
    successor: &Credentials,
    (request, answered): (&Value, &Value),
    (owner_text, explanation): (&str, &str),
) {
    let tools = server.mcp_list(&successor.access_token).await;
    let tool = tools
        .iter()
        .find(|t| t["name"] == "human_request_get")
        .unwrap();
    assert!(tool["description"].as_str().unwrap().starts_with("Work: "));
    assert_eq!(tool["annotations"]["readOnlyHint"], true);

    let (is_err, ctx) = server
        .mcp_call(
            &successor.access_token,
            "task_context",
            json!({"project_id": PROJECT, "task_id": "me-132", "detail_level": "full"}),
        )
        .await;
    assert!(!is_err, "{ctx}");
    let rec = ctx["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["record_type"] == "request" && r["id"] == request["id"])
        .expect("request record in task_context");
    assert_eq!(rec["latest_response_id"], answered["responses"][0]["id"]);

    let (is_err, read) = server
        .mcp_call(
            &successor.access_token,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": id(request)}),
        )
        .await;
    assert!(!is_err, "{read}");
    assert_me_132_request_read(&read, answered, owner_text, explanation);

    let (status, http) = server
        .http_get_request(&successor.access_token, PROJECT, id(request))
        .await;
    assert_eq!(status, 200, "{http}");
    assert_me_132_request_read(&http["data"], answered, owner_text, explanation);
}

fn assert_me_132_request_read(read: &Value, answered: &Value, owner_text: &str, explanation: &str) {
    assert_eq!(read["task_key"], "ME-132");
    assert!(read.get("owner_actions").is_none() && read.get("owner_snoozed").is_none());
    assert_eq!(read["questions"][0]["options"].as_array().unwrap().len(), 2);
    let resp = &read["responses"][0];
    assert_eq!(resp["id"], answered["responses"][0]["id"]);
    assert_eq!(resp["continuation_message_id"], answered["message"]["id"]);
    assert_eq!(
        resp["answers"][0]["selected_options"],
        json!([{"id": "generate", "label": "Generate bespoke art"}])
    );
    assert_eq!(resp["answers"][1]["text"], owner_text);
    assert_eq!(resp["explanation"], explanation);
}
