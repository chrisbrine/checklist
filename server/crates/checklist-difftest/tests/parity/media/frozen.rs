use super::{
    AUTHORING, Assembly, CAPS, Credentials, DECISIONS, INTAKE, PROJECT, adopt_type, agent, binding,
    create_round, create_type, failure, id, json_response, queued_data, queued_failure,
    queued_owner_data, seed_project, send,
};
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn run() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut fixture: Value = serde_json::from_str(INTAKE).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gb-frozen") {
        fixture["trace"] = swift;
    }
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let mut decisions: Value = serde_json::from_str(DECISIONS).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("3Gc") {
        decisions["trace"] = swift;
    }
    let (worker, peer) = enroll_intake_workers(&server).await;
    let draft = create_type(&server, &authoring).await;
    adopt_type(&server, &draft).await;
    let round = create_round(&server, id(&draft), "Frozen intake").await;
    let intake = check_intake_preview(&server, &worker, &peer, &round, &fixture).await;
    capture_revised_intake(&server, &worker, &intake, &fixture).await;
    let (open, selected) =
        publish_frozen_selection(&server, &worker, &round, &fixture, &decisions).await;
    let inspected = inspect_published_targets(&server, &round, &selected).await;
    decide_exact_target(
        &server,
        &worker,
        &round,
        &open,
        (&selected[0], &inspected[0]),
        &decisions,
    )
    .await;
}

async fn enroll_intake_workers(server: &Assembly) -> (Credentials, Credentials) {
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "media-intake", CAPS))
        .await;
    let peer = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "media-intake-peer", CAPS),
        )
        .await;

    (worker, peer)
}

async fn check_intake_preview(
    server: &Assembly,
    worker: &Credentials,
    peer: &Credentials,
    round: &Value,
    fixture: &Value,
) -> Value {
    let intake = queued_data(
        server,
        worker,
        agent(
            server,
            worker,
            "media_intake_preview",
            &json!({"round_id":id(round),"text":fixture["text"]}),
        )
        .await,
    )
    .await;
    assert_eq!(intake["rows"][0]["sha256"], fixture["sha256_first"]);
    assert_eq!(
        intake["rows"][2]["status"],
        fixture["trace"]["duplicate_status"]
    );
    let denial = send(server.get_query(
        "/v1/queries/media_intake_get",
        peer,
        &[("project_id", PROJECT), ("intake_id", id(&intake))],
    ))
    .await;
    failure(denial, &json!("FORBIDDEN")).await;
    let premature = agent(server, worker, "media_intake_capture", &json!({
        "intake_id":id(&intake),"expected_revision":intake["revision"],"plan_id":intake["plan_id"],
        "row_ids":[intake["rows"][0]["id"]],
    })).await;
    queued_failure(
        server,
        worker,
        premature,
        &fixture["trace"]["capture_before_confirm"],
    )
    .await;

    intake
}

async fn capture_revised_intake(
    server: &Assembly,
    worker: &Credentials,
    intake: &Value,
    fixture: &Value,
) {
    let revised = queued_data(
        server,
        worker,
        agent(
            server,
            worker,
            "media_intake_revise",
            &json!({
                "intake_id":id(intake),"expected_revision":intake["revision"],
                "resolutions":[{"row_id":intake["rows"][2]["id"],"disposition":"skip"}],
            }),
        )
        .await,
    )
    .await;
    assert!(revised["plan_id"] != intake["plan_id"] && revised["row_ids"] == intake["row_ids"]);
    let confirmed = queued_data(
        server,
        worker,
        agent(
            server,
            worker,
            "media_intake_confirm",
            &json!({
                "intake_id":id(&revised),"expected_revision":revised["revision"],
                "plan_id":revised["plan_id"],"plan_digest":revised["plan"]["digest"],
            }),
        )
        .await,
    )
    .await;
    let captured = queued_data(server, worker,agent(server, worker, "media_intake_capture", &json!({
        "intake_id":id(&confirmed),"expected_revision":confirmed["revision"],"plan_id":confirmed["plan_id"],
        "row_ids":[intake["rows"][0]["id"],intake["rows"][1]["id"],intake["rows"][3]["id"]],
    })).await).await;
    assert_eq!(captured["state"], fixture["trace"]["ready"]);
}

async fn publish_frozen_selection(
    server: &Assembly,
    worker: &Credentials,
    round: &Value,
    fixture: &Value,
    decisions: &Value,
) -> (Value, Vec<Value>) {
    let preview = queued_owner_data(
        server,
        "media_publication_preview",
        &json!({"round_id":id(round)}),
    )
    .await;
    let selected: Vec<Value> = preview["items"].as_array().expect("frozen selection").iter()
        .map(|item| json!({"item_id":item["item_id"],"target_id":item["target_id"],
            "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"]}))
        .collect();
    assert_eq!(
        selected.len() as u64,
        fixture["trace"]["published_items"].as_u64().unwrap()
    );
    let publish = json!({"round_id":id(round),"expected_revision":preview["round"]["revision"],
        "observed_context_token":preview["round"]["observed_context_token"], "items":selected});
    let denied = agent(server, worker, "media_round_publish", &publish).await;
    queued_failure(
        server,
        worker,
        denied,
        &decisions["trace"]["worker_publish"],
    )
    .await;
    let open = queued_owner_data(server, "media_round_publish", &publish).await;
    assert_eq!(open["state"], fixture["trace"]["published"]);
    assert_eq!(
        open["manifest"]["item_count"],
        fixture["trace"]["published_items"]
    );
    (open, selected)
}

async fn inspect_published_targets(
    server: &Assembly,
    round: &Value,
    selected: &[Value],
) -> Vec<Value> {
    let mut inspected = Vec::with_capacity(selected.len());
    for expected in selected {
        let item_id = expected["item_id"].as_str().unwrap();
        let (_, current) = json_response(
            server.get_query(
                "/v1/queries/media_item_get",
                &server.db.owner,
                &[
                    ("project_id", PROJECT),
                    ("round_id", id(round)),
                    ("item_id", item_id),
                ],
            ),
            StatusCode::OK,
        )
        .await;
        assert_eq!(current["data"]["id"], expected["item_id"]);
        assert_eq!(
            current["data"]["target"]["published_from_target_id"],
            expected["target_id"]
        );
        assert_eq!(
            current["data"]["target"]["review_basis_signature"],
            expected["review_basis_signature"]
        );
        inspected.push(current);
    }
    inspected
}

async fn decide_exact_target(
    server: &Assembly,
    worker: &Credentials,
    round: &Value,
    open: &Value,
    inspected: (&Value, &Value),
    decisions: &Value,
) {
    let (selected, current) = inspected;
    let item = selected["item_id"].as_str().expect("selected item");
    let target = &current["data"]["target"];
    assert_eq!(target["published_from_target_id"], selected["target_id"]);
    let decision = json!({
        "round_id":id(round),"expected_revision":open["revision"],
        "observed_context_token":open["observed_context_token"],
        "manifest_id":open["manifest"]["id"],"manifest_digest":open["manifest"]["digest"],
        "disposition":"accepted","items":[{
            "item_id":item,"expected_revision":current["data"]["revision"],
            "target_id":target["id"],"winner_id":target["candidate_ids"][0],
            "review_basis_signature":target["review_basis_signature"],
        }],
    });
    let mut stale = decision.clone();
    stale["items"][0]["target_id"] = selected["target_id"].clone();
    failure(
        server
            .owner_command("media_decide", Some(PROJECT), &stale)
            .await,
        &decisions["trace"]["changed_target"],
    )
    .await;
    failure(
        agent(server, worker, "media_decide", &decision).await,
        &decisions["trace"]["worker_decision"],
    )
    .await;
    let accepted = queued_owner_data(server, "media_decide", &decision).await;
    let accepted = &accepted["decisions"][0];
    assert_eq!(
        accepted["disposition"],
        decisions["trace"]["first_decision"]
    );
    assert_eq!(accepted["winner_id"], target["candidate_ids"][0]);
    assert_eq!(accepted["origin"], "human_ui");
}
