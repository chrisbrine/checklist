use super::*;
use checklist_client::commands::Session;
use checklist_store_identity::Credentials;

pub(super) async fn run() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [
        "human_request_create",
        "orchestrator_designation_apply_answer",
        "session_inbox",
        "message_ack",
        "message_send",
        "project_list",
    ];
    let worker = new_worker(&server, "designation-home-project", &caps).await;
    let designation = set_designation(&server, 0, Some(&worker.issuer_id)).await;
    seed_answer_project(&server).await;
    let (creation, request, receipt_path) = create_foreign_request(&server, &worker).await;
    let (response_id, delivery_id) = answer_foreign_request(&server, &worker, &request).await;
    let ack = acknowledge_answer(&server, &worker, &delivery_id).await;
    let session = server.session(&worker);
    let old_cursor = designation_cursor(&session).await;
    let args = json!({"request_id":request["id"],"response_id":response_id});
    apply_answer(&server, &worker, &args).await;
    check_rotated_stream(&server, &session, &old_cursor).await;
    let revision = designation["data"]["revision"].as_i64().unwrap() + 1;
    let raced_id = race_revocation(&server, &worker, &creation, revision).await;
    check_stale_answer(
        &server,
        &worker,
        ack,
        args,
        revision,
        (&receipt_path, raced_id),
    )
    .await;
}

async fn seed_answer_project(server: &Assembly) {
    let mut tx = server.db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES ($1)")
        .bind(OTHER_PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES ($1,'foreign-epic','FX-E1',1,'Synthetic answer project')",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES ($1,'queued',1,'Queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
        VALUES ($1,'foreign-request-ticket','FX-1',1,'foreign-epic','queued','Foreign request','ready','question')")
        .bind(OTHER_PROJECT).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn foreign_call(
    server: &Assembly,
    worker: &Credentials,
    method: &str,
    args: Value,
) -> (StatusCode, Value) {
    let admitted = server.mint(worker).await;
    let reply = send(server.command(method, Some(OTHER_PROJECT), &args, worker, &admitted)).await;
    server.terminal(worker, Some(OTHER_PROJECT), reply).await
}

async fn create_foreign_request(server: &Assembly, worker: &Credentials) -> (Value, Value, String) {
    // The fixed designation question (CL-532, docs/mcp-contract.md).
    let session = &worker.issuer_id;
    let prompt = format!(
        "Grant this session ({session}) access to all projects as the Checklist orchestrator?"
    );
    let creation = json!({
        "task_id":"foreign-request-ticket","title":"Designation authorization",
        "questions":[{"id":"access","type":"choice","prompt":prompt,
            "options":[{"id":"grant","label":"Grant"},{"id":"decline","label":"Decline"}]}],
    });
    let creation_id = server.mint(worker).await;
    let (_, requested) = json_response(
        server.command(
            "human_request_create",
            Some(OTHER_PROJECT),
            &creation,
            worker,
            &creation_id,
        ),
        StatusCode::OK,
    )
    .await;
    let request = requested["data"].clone();
    let receipt_path = format!("/v1/commands/{}", creation_id.id);
    let (_, receipt) = json_response(
        server.get(
            &format!("{receipt_path}?project_id={OTHER_PROJECT}"),
            worker,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(receipt["data"], request);
    json_response(
        server.get(&format!("{receipt_path}?project_id={PROJECT}"), worker),
        StatusCode::NOT_FOUND,
    )
    .await;
    let (status, _) = foreign_call(
        server,
        worker,
        "message_send",
        json!({
            "task_id":"foreign-request-ticket","body":"Outside the Human Request scope",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    (creation, request, receipt_path)
}

async fn answer_foreign_request(
    server: &Assembly,
    worker: &Credentials,
    request: &Value,
) -> (Value, Value) {
    let reply = server
        .owner_command(
            "human_request_answer",
            Some(OTHER_PROJECT),
            &json!({
                "request_id":request["id"],"expected_revision":request["revision"],
                "answers":[{"question_id":"access","option_ids":["grant"]}],
            }),
        )
        .await;
    let (status, answer) = server
        .terminal(&server.db.owner, Some(OTHER_PROJECT), reply)
        .await;
    assert_eq!(status, StatusCode::OK);
    let delivery = &answer["data"]["message"]["deliveries"][0];
    assert_eq!(delivery["recipient_session_id"], worker.issuer_id);
    let bound: bool = sqlx::query_scalar(
        "SELECT COALESCE(d.details->'recipient_grant' = jsonb_build_object(
            'project_grant_generation', g.generation,
            'designation', jsonb_build_object('id', o.id, 'generation', o.generation)
         ), false)
         FROM checklist.deliveries d
         JOIN checklist.orchestrator_designations o ON o.session_id=d.recipient_session_id AND o.current
         JOIN checklist.project_grants g ON g.issuer_id=o.session_id AND g.project_id=o.home_project_id
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(delivery["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(
        bound,
        "the routed delivery must carry its exact designation and home grant"
    );
    let foreign_grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(&worker.issuer_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(foreign_grants, 0);
    (
        answer["data"]["responses"][0]["id"].clone(),
        delivery["id"].clone(),
    )
}

async fn acknowledge_answer(server: &Assembly, worker: &Credentials, delivery_id: &Value) -> Value {
    let ack = json!({"delivery_id":delivery_id});
    let ack_id = server.mint(worker).await;
    let acknowledge = || server.command("message_ack", Some(OTHER_PROJECT), &ack, worker, &ack_id);
    let (_, acknowledged) = json_response(acknowledge(), StatusCode::OK).await;
    assert_eq!(acknowledged["command_id"], ack_id.id.to_string());
    assert_eq!(acknowledged["data"]["id"], *delivery_id);
    assert_eq!(acknowledged["data"]["state"], "acknowledged");
    let (_, replayed) = json_response(acknowledge(), StatusCode::OK).await;
    assert_eq!(replayed, acknowledged);

    ack
}

async fn apply_answer(server: &Assembly, worker: &Credentials, args: &Value) {
    let (status, first) = foreign_call(
        server,
        worker,
        "orchestrator_designation_apply_answer",
        args.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let expected: Value = crate::assembly::reference::fixture(
        "3E",
        include_str!("../../../fixtures/3E/scenarios.json"),
    );
    assert_eq!(first["data"]["status"], expected["designation"]["applied"]);
    assert_eq!(first["data"]["already_applied"], false);
    let (home, answer): (String, String) = sqlx::query_as(
        "SELECT home_project_id,answer_project_id FROM checklist.orchestrator_designations WHERE current",
    ).fetch_one(&server.db.pool).await.unwrap();
    assert_eq!((home.as_str(), answer.as_str()), (PROJECT, OTHER_PROJECT));
    let (status, replayed) = foreign_call(
        server,
        worker,
        "orchestrator_designation_apply_answer",
        args.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replayed["data"]["already_applied"], true);
}

async fn check_rotated_stream(server: &Assembly, session: &Session, old_cursor: &str) {
    assert_stale_designation_cursor(session, old_cursor).await;
    let fresh_cursor = designation_cursor(session).await;
    let home_ticket = queued_ticket(server, "Designation stream catch-up").await;
    let home_note = owner_project_json(
        server,
        "message_send",
        &json!({
            "task_id":home_ticket,"body":"Catch up under the new designation",
        }),
        StatusCode::OK,
    )
    .await;
    let mut catch_up = Events::connect(session, Start::Resume(&fresh_cursor))
        .await
        .unwrap();
    let Event::Change { data, .. } = designation_frame(&mut catch_up).await else {
        panic!("new designation cursor missed the home project change");
    };
    assert_eq!(data["project_id"], PROJECT);
    assert_eq!(data["entity_id"], home_note["data"]["id"]);
    assert!(matches!(
        designation_frame(&mut catch_up).await,
        Event::Ready { .. }
    ));
    drop(catch_up);
}

async fn assert_stale_designation_cursor(session: &Session, old_cursor: &str) {
    match Events::connect(session, Start::Resume(old_cursor)).await {
        Err(Error::Http(StatusCode::CONFLICT)) => (),
        Ok(mut stream) => assert!(matches!(designation_frame(&mut stream).await, Event::Reset)),
        Err(error) => panic!("unexpected stale designation cursor result: {error}"),
    }
}

async fn race_revocation(
    server: &Assembly,
    worker: &Credentials,
    creation: &Value,
    revision: i64,
) -> Uuid {
    let raced_id = server.mint(worker).await;
    let mut fence = server.db.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut fence, OTHER_PROJECT)
        .await
        .unwrap();
    let raced_creation = send(server.command(
        "human_request_create",
        Some(OTHER_PROJECT),
        creation,
        worker,
        &raced_id,
    ));
    tokio::pin!(raced_creation);
    tokio::select! {
        () = wait_for_work_waiters(server, 1) => (),
        _ = &mut raced_creation => panic!("foreign write did not reach the target work fence"),
    }
    let revoked = set_designation(server, revision, None).await;
    assert!(revoked["data"]["designation"].is_null());
    set_designation(server, revision + 1, Some(&worker.issuer_id)).await;
    fence.commit().await.unwrap();
    crate::assembly::response_json(raced_creation.await, StatusCode::FORBIDDEN).await;
    raced_id.id
}

async fn check_stale_answer(
    server: &Assembly,
    worker: &Credentials,
    ack: Value,
    args: Value,
    revision: i64,
    (receipt_path, raced_id): (&str, Uuid),
) {
    let (status, stale_ack) = foreign_call(server, worker, "message_ack", ack).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(stale_ack["error"]["code"], "FORBIDDEN");
    assert_rejected_race(server, raced_id).await;
    let (status, stale) = foreign_call(
        server,
        worker,
        "orchestrator_designation_apply_answer",
        args.clone(),
    )
    .await;
    assert!(!status.is_success());
    assert_eq!(
        stale["error"]["code"],
        "ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED"
    );
    assert_eq!(stale["error"]["details"]["reason"], "revoked_after_answer");
    set_designation(server, revision + 2, None).await;
    let scoped_receipt = format!("{receipt_path}?project_id={OTHER_PROJECT}");
    let (_, refused_receipt) =
        json_response(server.get(&scoped_receipt, worker), StatusCode::FORBIDDEN).await;
    assert_eq!(refused_receipt["error"]["code"], "FORBIDDEN");
    assert!(refused_receipt.get("data").is_none());
    let (status, _) = foreign_call(
        server,
        worker,
        "orchestrator_designation_apply_answer",
        args,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

async fn assert_rejected_race(server: &Assembly, raced_id: Uuid) {
    let outcome: (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.human_requests
                 WHERE project_id=$1 AND task_id='foreign-request-ticket'),
                EXISTS (SELECT FROM checklist.commands WHERE command_id=$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(raced_id.to_string())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(outcome, (1, false));
}

async fn set_designation(server: &Assembly, revision: i64, session: Option<&str>) -> Value {
    let args = match session {
        Some(id) => json!({"action":"designate","expected_revision":revision,"session_id":id}),
        None => json!({"action":"revoke","expected_revision":revision}),
    };
    let reply = server
        .owner_command("checklist_orchestrator_set", None, &args)
        .await;
    crate::assembly::response_json(reply, StatusCode::OK)
        .await
        .1
}

async fn designation_cursor(session: &checklist_client::commands::Session) -> String {
    let mut stream = Events::connect(session, Start::Current).await.unwrap();
    let Event::Ready { cursor } = designation_frame(&mut stream).await else {
        panic!("designation event coverage did not become ready");
    };
    cursor
}

async fn designation_frame(stream: &mut Events) -> Event {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("designation event frame deadline")
        .unwrap()
        .unwrap()
}
