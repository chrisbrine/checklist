use super::*;

const KEY: &str = "FX-972";

fn selected() -> Value {
    let mut request = capture_request(None);
    let args = &mut request["params"]["arguments"];
    args["task_id"] = json!(KEY);
    args["additional_paths"] = json!(
        (0..8)
            .map(|i| format!("src/new {i}.rs"))
            .collect::<Vec<_>>()
    );
    request
}

fn keyed_ticket(key: &str, project: &str) -> Reply {
    let Reply::Json(status, mut ticket) = capture_ticket(ATTEMPT) else {
        unreachable!()
    };
    ticket["data"]["key"] = json!(key);
    ticket["data"]["project_id"] = json!(project);
    Reply::Json(status, ticket)
}

struct WithPaths;

impl SourceCapture for WithPaths {
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(StagedFile, Value)> {
        assert_eq!(
            json!(paths),
            selected()["params"]["arguments"]["additional_paths"]
        );
        SigningHost("fixture").stage(paths, deadline)
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, report: Value) -> io::Result<Value> {
        Ok(json!({"report": report}))
    }
}

#[tokio::test]
async fn source_key_pins_internal_id_and_preserves_additional_paths_and_replay() {
    let fixture = CaptureFixture::new();
    let (session, requests) = scripted_server_with(|origin| {
        let mut start = fixture.start(origin, put_ok());
        start[0] = keyed_ticket(KEY, "project");
        start
            .into_iter()
            .chain([
                fixture.published(),
                fixture.registered(),
                fixture.registered(),
                fixture.registered(),
            ])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let budget = Duration::from_secs(3);
    let (reply, announced) = exchange_request(&mut mcp, selected(), None, budget, WithPaths).await;
    fixture.assert_registered(&reply);
    let mut replay = selected();
    replay["params"]["_meta"] = capture_request(announced)["params"]["_meta"].take();
    let (reply, _) = exchange_request(&mut mcp, replay.clone(), announced, budget, WithPaths).await;
    fixture.assert_registered(&reply);
    replay["params"]["arguments"]["additional_paths"] = json!([]);
    let (wrong, _) = exchange_request(&mut mcp, replay, announced, budget, WithPaths).await;
    assert_eq!(structured(&wrong)["error"]["code"], "OPERATION_NOT_FOUND");
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 10);
    assert_eq!(
        requests[0].path,
        "/v1/projects/project/tickets/FX-972?source_attempt=true"
    );
    assert_eq!(requests[3].body["task_id"], "task");
    assert_eq!(requests[7].body["report"]["task_id"], "task");
}

#[test]
fn source_selection_identifies_invalid_fields_without_echoing_input() {
    for (field, value) in [
        ("additional_paths", json!("private")),
        ("additional_paths", json!(["a", "../private"])),
        ("additional_paths", json!(["/private"])),
        ("additional_paths", json!(["a/.Git/private"])),
        ("attempt_id", json!("private")),
        ("attempt_revision", json!(0)),
        ("ticket_revision", Value::Null),
        ("task_id", json!("")),
    ] {
        let mut request = selected();
        request["params"]["arguments"][field] = value;
        let reply = parse_selection(&request, &json!(1))
            .err()
            .expect("invalid selection");
        let error = &structured(&reply)["error"];
        assert_eq!(error["code"], "INVALID_INPUT");
        assert_eq!(error["details"]["field"], field);
        assert!(error["details"]["expected"].is_string());
        assert!(!reply.to_string().contains("private"));
    }
}

fn unavailable() -> Reply {
    Reply::Json(
        "503 Service Unavailable",
        json!({"error":{"code":"STORE_UNAVAILABLE","details":{}}}),
    )
}

#[tokio::test]
async fn source_registration_survives_unavailable_receipt_through_wait() {
    let fixture = CaptureFixture::new();
    let id = fixture.registration;
    let registered = || {
        Reply::Json(
            "200 OK",
            json!({"command_id":id,
        "command_outcome":"succeeded","data":{"capture_id":"proof","sha256":"ad".repeat(32)}}),
        )
    };
    let (session, requests) = scripted_server_with(|origin| {
        fixture
            .start(origin, put_ok())
            .into_iter()
            .chain([
                fixture.published(),
                registered(),
                unavailable(),
                capture_ticket(ATTEMPT),
                Reply::Json(
                    "409 Conflict",
                    json!({"command_id":id,"error":{"code":"RECEIPT_UNAVAILABLE","details":{
                        "reason":"receipt_read_failed","retryable":true,
                        "next_step":"Retry the same read."}}}),
                ),
                capture_ticket(ATTEMPT),
                registered(),
            ])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let (reply, announced) = exchange(&mut mcp, None, Duration::from_secs(3)).await;
    assert_eq!(announced, Some(id));
    assert_eq!(accepted_id(&reply), id);
    assert_eq!(structured(&reply)["waiting_reason"], "receipt_unavailable");
    assert!(!reply.to_string().contains("proof"));
    let waiting = operation(&mut mcp, "operation_wait", id, "project").await;
    assert_eq!(accepted_id(&waiting), id);
    assert_eq!(structured(&waiting)["wait"]["finished"], false);
    assert!(!waiting.to_string().contains("proof"));
    let done = operation(&mut mcp, "operation_get", id, "project").await;
    fixture.assert_registered(&done);
    assert_eq!(structured(&done)["data"]["capture_id"], "proof");
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 13);
    for index in [8, 10, 12] {
        assert_eq!(
            requests[index].path,
            format!("/v1/commands/{id}?project_id=project")
        );
    }
}

#[tokio::test]
async fn source_key_cannot_substitute_another_ticket_or_project() {
    for wrong in [keyed_ticket("FX-1", "project"), keyed_ticket(KEY, "other")] {
        let (session, requests) = scripted_server(vec![wrong]).await;
        let (reply, announced) = exchange_request(
            &mut Mcp::new(session),
            selected(),
            None,
            Duration::from_secs(2),
            WithPaths,
        )
        .await;
        assert_eq!(structured(&reply)["error"]["details"]["field"], "task_id");
        assert!(announced.is_none());
        assert_eq!(requests.await.unwrap().len(), 1);
    }
}

#[test]
fn additional_file_failure_is_actionable_and_path_free() {
    let failure = stage_failure(io::Error::other("SOURCE_ADDITIONAL_FILE_REQUIRED"));
    let reply = failure_reply(json!(1), failure);
    let error = &structured(&reply)["error"];
    assert_eq!(error["code"], "INVALID_INPUT");
    assert_eq!(error["details"]["field"], "additional_paths");
    assert!(error["message"].as_str().unwrap().contains("existing individual"));
    let missing = failure_reply(json!(2), stage_failure(io::Error::other("SOURCE_SCOPE_PATH_NOT_FOUND")));
    assert_eq!(structured(&missing)["error"]["details"]["field"], "include_paths");
    let tool = source_tool();
    assert!(tool["description"].as_str().unwrap().contains("ticket key"));
    assert_eq!(tool["inputSchema"]["properties"]["additional_paths"]["maxItems"], 50_000);
    assert_eq!(tool["inputSchema"]["properties"]["include_paths"]["minItems"], 1);
    assert_eq!(tool["inputSchema"]["properties"]["include_paths"]["maxItems"], 1_000);
}
