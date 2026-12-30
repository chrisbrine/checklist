use super::{
    AUTHORITY, claim_args, claim_authority, data, queued_ticket, seed_project, wire, worker_intent,
};
use crate::{
    assembly::{Assembly, binding, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store_identity::Credentials;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

pub(super) async fn weighted_child_lane_fences_a_sibling_until_the_first_child_releases() {
    let baseline = serde_json::from_str(AUTHORITY).expect("checked-in baseline fixture");
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "UPDATE checklist.projects SET details=details || '{\"policy\":{\"lane_capacities\":{\"worker\":3}}}'::jsonb WHERE id=$1",
    ).bind(PROJECT).execute(&server.db.pool).await.unwrap();
    let caps = [
        "work_claim",
        "work_delegate",
        "work_child_accept",
        "work_release",
    ];
    let (key, machine) = server.machine(&caps).await;
    let parent_binding = binding("worker", "weighted-parent", &caps);
    let parent = server.enroll(&machine, &key, &parent_binding).await;
    let mut children = Vec::new();
    for name in ["weighted-first", "weighted-second"] {
        let mut child = parent_binding.clone();
        child.subagent = Some(name.into());
        child.parent_session = Some(parent.issuer_id.clone());
        children.push(server.enroll(&machine, &key, &child).await);
    }
    let (claimed, offers) = reserve_child_lanes(&server, &parent, &children).await;
    check_sibling_release(&server, &children, &claimed, &offers, &baseline).await;
}

async fn reserve_child_lanes(
    server: &Assembly,
    parent: &Credentials,
    children: &[Credentials],
) -> (Value, Vec<Value>) {
    let task = queued_ticket(server, "Weighted child reservations").await;
    let mut claim = claim_args(&task, 1);
    claim["lane_scopes"] = json!([{"lane_id":"worker","units":3}]);
    let claimed = data(
        worker_intent(server, parent, "work_claim", &claim).await,
        "claim weighted parent lane",
    )
    .await;
    let mut offers = Vec::new();
    for child in children {
        let mut offer = claim_authority(&claimed);
        offer["child_session_id"] = json!(child.issuer_id);
        offer["lane_scopes"] = json!([{"lane_id":"worker","units":2}]);
        offers.push(
            data(
                worker_intent(server, parent, "work_delegate", &offer).await,
                "offer a two-unit child lane",
            )
            .await,
        );
    }
    (claimed, offers)
}

async fn check_sibling_release(
    server: &Assembly,
    children: &[Credentials],
    claimed: &Value,
    offers: &[Value],
    baseline: &Value,
) {
    let first = accept_child_offer(
        server,
        &children[0],
        &json!({"delegation_id":offers[0]["id"]}),
        "first child uses two units",
    )
    .await;
    let second_offer = json!({"delegation_id":offers[1]["id"]});
    let original = server.mint(&children[1]).await;
    let attempt = || {
        server.command(
            "work_child_accept",
            Some(PROJECT),
            &second_offer,
            &children[1],
            &original,
        )
    };
    let (status, refusal) = wire(send(attempt()).await).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refusal["error"]["code"],
        baseline["children"]["sibling_full"]
    );
    assert_eq!(refusal["error"]["details"]["lane_id"], "worker");
    release_child_lane(server, &children[0], &first, baseline).await;
    let (_, replay) = wire(send(attempt()).await).await;
    assert_eq!(replay, refusal);
    let second = accept_child_offer(
        server,
        &children[1],
        &second_offer,
        "sibling now fits the parent lane",
    )
    .await;
    assert_eq!(second["lane_scopes"][0]["units"], 2);
    assert_eq!(second["task"]["active_attempt_id"], claimed["id"]);
}

pub(super) async fn accepted_child_progress_keeps_parent_authority_and_owner_answer_reconciles_known_wait()
 {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [
        "work_claim",
        "work_delegate",
        "work_child_accept",
        "work_checkpoint",
        "work_health_get",
        "history_list",
        "human_request_create",
        "session_inbox",
    ];
    let (key, machine) = server.machine(&caps).await;
    let parent_binding = binding("worker", "health-parent", &caps);
    let parent = server.enroll(&machine, &key, &parent_binding).await;
    let mut child_binding = parent_binding;
    child_binding.subagent = Some("health-child".into());
    child_binding.parent_session = Some(parent.issuer_id.clone());
    let child = server.enroll(&machine, &key, &child_binding).await;
    let ticket = queued_ticket(&server, "Current parent and accepted child").await;
    let (claimed, accepted) = checkpoint_child(&server, &parent, &child, &ticket).await;
    let request = create_owner_request(&server, &parent, &ticket).await;
    let request_id = request["id"].as_str().expect("exact owner request ID");
    let etag =
        check_parent_health(&server, &ticket, &parent, &claimed, &accepted, request_id).await;
    record_owner_responses(&server, &parent, &request, request_id).await;
    check_answered_wait(&server, &ticket, &claimed, request_id, etag).await;
}

async fn checkpoint_child(
    server: &Assembly,
    parent: &Credentials,
    child: &Credentials,
    ticket: &str,
) -> (Value, Value) {
    let claimed = data(
        worker_intent(server, parent, "work_claim", &claim_args(ticket, 1)).await,
        "parent claims ticket",
    )
    .await;
    let mut delegation = claim_authority(&claimed);
    delegation["child_session_id"] = json!(child.issuer_id);
    let offer = data(
        worker_intent(server, parent, "work_delegate", &delegation).await,
        "send real delegation",
    )
    .await;
    let accepted = accept_child_offer(
        server,
        child,
        &json!({"delegation_id":offer["id"]}),
        "brokered child accepts delegation",
    )
    .await;
    let mut progress = claim_authority(&accepted);
    progress["progress"] = json!("Synthetic child made a distinct checkpoint");
    data(
        worker_intent(server, child, "work_checkpoint", &progress).await,
        "child checkpoint",
    )
    .await;
    (claimed, accepted)
}

async fn create_owner_request(server: &Assembly, parent: &Credentials, ticket: &str) -> Value {
    data(
        worker_intent(
            server,
            parent,
            "human_request_create",
            &json!({
                "task_id":ticket,"title":"Owner response","blocking":true,"questions":[
                    {"id":"owner-choice","prompt":"What should happen?"},
                    {"id":"evidence","type":"check","prompt":"Was the demo checked?"}
                ],
            }),
        )
        .await,
        "worker creates blocking owner request",
    )
    .await
}

async fn check_parent_health(
    server: &Assembly,
    ticket: &str,
    parent: &Credentials,
    claimed: &Value,
    accepted: &Value,
    request_id: &str,
) -> header::HeaderValue {
    let owner = &server.db.owner;
    let health = format!("/v1/projects/{PROJECT}/tickets/{ticket}/health");
    let (headers, before) = json_response(server.get(&health, owner), StatusCode::OK).await;
    let info = &before["data"];
    assert_eq!(info["current_target"]["id"], claimed["id"]);
    assert_eq!(info["current_target"]["session_id"], parent.issuer_id);
    assert_eq!(info["last_progress_clock"], "attempt");
    let child_progress: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('second',health_progress_at) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
           FROM checklist.attempts WHERE project_id=$1 AND id=$2",
    ).bind(PROJECT).bind(accepted["id"].as_str().unwrap()).fetch_one(&server.db.pool).await.unwrap();
    let observed = time::OffsetDateTime::parse(
        info["last_progress_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let child_time = time::OffsetDateTime::parse(
        &child_progress,
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(observed, child_time);
    assert!(
        info["known_waits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|wait| wait["id"] == request_id)
    );
    assert_eq!(info["native_wake"], "unavailable");
    headers[header::ETAG].clone()
}

async fn record_owner_responses(
    server: &Assembly,
    parent: &Credentials,
    request: &Value,
    request_id: &str,
) {
    let answer = json!({
        "request_id":request_id,"expected_revision":request["revision"],"response":"answered",
        "explanation":"Inspection still pending","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"not_checked"}],
    });
    let (_, forged) =
        wire(worker_intent(server, parent, "human_request_answer", &answer).await).await;
    assert!(matches!(
        forged["error"]["code"].as_str(),
        Some("FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED")
    ));
    let paired: Value = serde_json::from_str(include_str!("../../../fixtures/3E/scenarios.json")).expect("checked-in baseline fixture");
    let partial = data(
        server
            .owner_command("human_request_answer", Some(PROJECT), &answer)
            .await,
        "signed partial owner response",
    )
    .await;
    assert_eq!(partial["state"], paired["request"]["state_after_partial"]);
    assert_eq!(
        partial["responses"][0]["origin"],
        paired["request"]["partial_origin"]
    );
    assert_eq!(
        partial["responses"][0]["complete"],
        paired["request"]["partial_complete"]
    );
    let mut final_answer = answer;
    final_answer["expected_revision"] = partial["revision"].clone();
    final_answer["answers"][1]["result"] = json!("passed");
    let final_response = data(
        server
            .owner_command("human_request_answer", Some(PROJECT), &final_answer)
            .await,
        "signed final owner response",
    )
    .await;
    assert_eq!(final_response["state"], paired["request"]["final_state"]);
    assert_eq!(
        final_response["responses"][1]["complete"],
        paired["request"]["final_complete"]
    );
}

async fn check_answered_wait(
    server: &Assembly,
    ticket: &str,
    claimed: &Value,
    request_id: &str,
    etag: header::HeaderValue,
) {
    let owner = &server.db.owner;
    let health = format!("/v1/projects/{PROJECT}/tickets/{ticket}/health");
    let (_, refreshed) = json_response(
        server
            .get(&health, owner)
            .header(reqwest::header::IF_NONE_MATCH, etag),
        StatusCode::OK,
    )
    .await;
    assert_eq!(refreshed["data"]["current_target"]["id"], claimed["id"]);
    assert!(
        !refreshed["data"]["known_waits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|wait| wait["id"] == request_id)
    );
    let (_, history) = json_response(
        server.get_query(
            &format!("/v1/projects/{PROJECT}/history"),
            owner,
            &[("task_id", ticket)],
        ),
        StatusCode::OK,
    )
    .await;
    let events = history["events"]
        .as_array()
        .or_else(|| history["data"]["events"].as_array())
        .expect("bounded history events");
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "work_checkpoint")
    );
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "human_request_answered")
    );
}

async fn release_child_lane(
    server: &Assembly,
    child: &Credentials,
    first: &Value,
    baseline: &Value,
) {
    let mut release = claim_authority(first);
    release["reason"] = json!("Release two units for the sibling");
    let released = data(
        worker_intent(server, child, "work_release", &release).await,
        "release the first child lane",
    )
    .await;
    assert_eq!(released["state"], baseline["children"]["child_release"]);
}

async fn accept_child_offer(
    server: &Assembly,
    child: &Credentials,
    offer: &Value,
    step: &str,
) -> Value {
    data(
        worker_intent(server, child, "work_child_accept", offer).await,
        step,
    )
    .await
}
