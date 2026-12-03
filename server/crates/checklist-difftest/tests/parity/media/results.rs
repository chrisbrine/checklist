use super::{
    AUTHORING, Assembly, Credentials, PROJECT, agent, binding, failure, id, json_response,
    owner_data, queued_data, queued_ticket, seed_project, step,
};
use crate::assembly::sign;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

pub(super) async fn run() {
    let swift = crate::assembly::reference::paired("3Gc-linked-results");
    let server = Assembly::start().await;
    seed_project(&server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let first = queued_ticket(&server, "Round destination").await;
    let second = queued_ticket(&server, "Item destination").await;
    let holder = claim_result_ticket(&server, &first).await;
    let (round, alpha, beta) = create_linked_items(&server, &authoring, &first, &second).await;
    let round_id = id(&round);
    let open = publish_linked_items(&server, round_id).await;
    let decided = decide_linked_items(&server, round_id, &open, &alpha, &beta).await;
    let sent = send_initial_result(&server, round_id).await;
    assert_initial_delivery(&server, &sent, &first, &second, &holder, swift.as_ref()).await;
    refuse_unchanged_result(&server, round_id, swift.as_ref()).await;
    withdraw_linked_item(&server, round_id, &open, &beta, &decided).await;
    assert_withdrawn_results(&server, round_id, &second, swift.as_ref()).await;
}

async fn claim_result_ticket(server: &Assembly, first: &str) -> Credentials {
    let capabilities = &["work_claim", "session_inbox"];
    let (key, machine) = server.machine(capabilities).await;
    let holder = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "media-result-holder", capabilities),
        )
        .await;
    let claim = agent(
        server,
        &holder,
        "work_claim",
        &json!({"task_id":first,"expected_revision":1}),
    )
    .await;
    queued_data(server, &holder, claim).await;
    holder
}

async fn create_linked_items(
    server: &Assembly,
    authoring: &Value,
    first: &str,
    second: &str,
) -> (Value, Value, Value) {
    let draft = owner_data(
        server,
        "media_type_create",
        &step(authoring, "draft")["params"],
    )
    .await;
    owner_data(server, "media_type_adopt", &json!({
        "type_id":id(&draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    })).await;
    let round = owner_data(
        server,
        "media_round_create",
        &json!({
            "type_id":id(&draft),"title":"Results round","task_id":first,
        }),
    )
    .await;
    let round_id = id(&round);
    let mut args = step(authoring, "initial-item")["params"].clone();
    args["round_id"] = json!(round_id);
    args["title"] = json!("First selection");
    let alpha = owner_data(server, "media_item_create", &args).await;
    args["title"] = json!("Second selection");
    let beta = owner_data(server, "media_item_create", &args).await;
    owner_data(server, "media_item_link_task", &json!({
        "round_id":round_id,"item_id":id(&beta),"expected_revision":beta["revision"],"task_id":second,
    })).await;
    (round, alpha, beta)
}

async fn publish_linked_items(server: &Assembly, round_id: &str) -> Value {
    let preview = owner_data(
        server,
        "media_publication_preview",
        &json!({"round_id":round_id}),
    )
    .await;
    let members = preview["items"].as_array().unwrap();
    let selection: Vec<_> = members.iter().map(|item| json!({
        "item_id":item["item_id"],"target_id":item["target_id"],
        "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"],
    })).collect();
    owner_data(
        server,
        "media_round_publish",
        &json!({
            "round_id":round_id,"expected_revision":preview["round"]["revision"],
            "observed_context_token":preview["round"]["observed_context_token"],"items":selection,
        }),
    )
    .await
}

async fn decide_linked_items(
    server: &Assembly,
    round_id: &str,
    open: &Value,
    alpha: &Value,
    beta: &Value,
) -> Value {
    let mut decisions = Vec::new();
    for item in [alpha, beta] {
        let (_, current) = json_response(
            server.get_query(
                "/v1/queries/media_item_get",
                &server.db.owner,
                &[
                    ("project_id", PROJECT),
                    ("round_id", round_id),
                    ("item_id", id(item)),
                ],
            ),
            StatusCode::OK,
        )
        .await;
        let target = &current["data"]["target"];
        decisions.push(json!({
            "item_id":id(item),"expected_revision":current["data"]["revision"],
            "target_id":target["id"],"winner_id":target["candidate_ids"][0],
            "review_basis_signature":target["review_basis_signature"],
        }));
    }
    let decision = json!({
        "round_id":round_id,"expected_revision":open["revision"],
        "observed_context_token":open["observed_context_token"],"manifest_id":open["manifest"]["id"],
        "manifest_digest":open["manifest"]["digest"],"disposition":"accepted","items":decisions,
    });
    apply_reserved_bulk(server, &decision).await
}

async fn round_header(server: &Assembly, round_id: &str) -> (header::HeaderMap, Value) {
    json_response(
        server.get_query(
            "/v1/queries/media_round_header",
            &server.db.owner,
            &[("project_id", PROJECT), ("round_id", round_id)],
        ),
        StatusCode::OK,
    )
    .await
}

async fn send_result(server: &Assembly, round_id: &str) -> Value {
    let (_, current) = round_header(server, round_id).await;
    owner_data(
        server,
        "media_round_send_result",
        &json!({
            "round_id":round_id,"expected_revision":current["data"]["revision"],
        }),
    )
    .await
}

async fn send_initial_result(server: &Assembly, round_id: &str) -> Value {
    let sent = send_result(server, round_id).await;
    assert_eq!(sent["changed_only"], false);
    assert_eq!(sent["unsent_item_count"], 0);
    assert_eq!(sent["sends"].as_array().unwrap().len(), 2);
    sent
}

async fn assert_initial_delivery(
    server: &Assembly,
    sent: &Value,
    first: &str,
    second: &str,
    holder: &Credentials,
    swift: Option<&Value>,
) {
    let mut initial = Vec::new();
    for (task, own, other) in [
        (first, "First selection", "Second selection"),
        (second, "Second selection", "First selection"),
    ] {
        let row = sent["sends"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == task)
            .unwrap();
        assert_result_route(server, row, (task == first).then_some(holder)).await;
        assert_eq!(row["item_count"], 1);
        let (body, trusted): (String, bool) = sqlx::query_as(
            "SELECT body,author_kind='owner' AND owner_proof_id IS NOT NULL
             FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
        )
        .bind(PROJECT)
        .bind(task)
        .bind(row["message_id"].as_str().unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        assert!(body.contains(own));
        assert!(!body.contains(other));
        assert!(trusted);
        initial.push(
            json!({"state":row["delivery_state"],"items":row["item_count"],
            "own_only":body.contains(own) && !body.contains(other),"owner_origin":trusted}),
        );
    }
    if let Some(swift) = swift {
        assert_eq!(json!(initial), swift["initial"]);
        assert_eq!(sent["changed_only"], swift["changed_only_initial"]);
    }
}

async fn assert_result_route(server: &Assembly, row: &Value, holder: Option<&Credentials>) {
    let message = row["message_id"].as_str().unwrap();
    if let Some(holder) = holder {
        assert_eq!(row["delivery_state"], "queued");
        assert_eq!(row["recipients"].as_array().unwrap().len(), 1);
        assert_eq!(row["recipients"][0]["session_id"], holder.issuer_id);
        super::super::delivery::assert_deliveries(
            server,
            message,
            "queued",
            &[(holder, "handler")],
        )
        .await;
    } else {
        assert_eq!(row["delivery_state"], "saved_for_pickup");
        assert_eq!(row["recipients"], json!([]));
        super::super::delivery::assert_deliveries(server, message, "queued", &[]).await;
    }
}

async fn refuse_unchanged_result(server: &Assembly, round_id: &str, swift: Option<&Value>) {
    let (_, current) = round_header(server, round_id).await;
    let repeat = server
        .owner_command(
            "media_round_send_result",
            Some(PROJECT),
            &json!({
                "round_id":round_id,"expected_revision":current["data"]["revision"],
            }),
        )
        .await;
    let empty = json!("MEDIA_ROUND_NOTHING_NEW");
    failure(repeat, swift.map_or(&empty, |value| &value["repeat"])).await;
}

async fn withdraw_linked_item(
    server: &Assembly,
    round_id: &str,
    open: &Value,
    beta: &Value,
    decided: &Value,
) {
    let item_view = || {
        server.get_query(
            "/v1/queries/media_item_get",
            &server.db.owner,
            &[
                ("project_id", PROJECT),
                ("round_id", round_id),
                ("item_id", id(beta)),
            ],
        )
    };
    let (_, item) = json_response(item_view(), StatusCode::OK).await;
    owner_data(server, "media_item_link_task", &json!({
        "round_id":round_id,"item_id":id(beta),"expected_revision":item["data"]["revision"],"task_id":null,
    })).await;
    let (_, item) = json_response(item_view(), StatusCode::OK).await;
    let (_, current) = round_header(server, round_id).await;
    let decision = decided["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["item_id"] == id(beta))
        .unwrap();
    owner_data(server, "media_decision_withdraw", &json!({
        "round_id":round_id,"expected_revision":current["data"]["revision"],
        "observed_context_token":current["data"]["observed_context_token"],
        "manifest_id":open["manifest"]["id"],"manifest_digest":open["manifest"]["digest"],
        "items":[{"item_id":id(beta),"expected_revision":item["data"]["revision"],"decision_id":decision["id"]}],
    })).await;
}

async fn assert_withdrawn_results(
    server: &Assembly,
    round_id: &str,
    second: &str,
    swift: Option<&Value>,
) {
    let sent = send_result(server, round_id).await;
    assert_eq!(sent["changed_only"], true);
    assert_eq!(sent["sends"].as_array().unwrap().len(), 1);
    assert_eq!(sent["sends"][0]["task_id"], second);
    let body: String = sqlx::query_scalar(
        "SELECT body FROM checklist.messages WHERE project_id=$1 AND task_id=$2 AND id=$3",
    )
    .bind(PROJECT)
    .bind(second)
    .bind(sent["sends"][0]["message_id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(body.contains("Second selection: Pending — decision withdrawn"));
    if let Some(swift) = swift {
        assert_eq!(sent["changed_only"], swift["changed_only_after_withdrawal"]);
        assert_eq!(
            json!(body.contains("Second selection: Pending — decision withdrawn")),
            swift["withdrawn_text"]
        );
    }
}

async fn apply_reserved_bulk(server: &Assembly, decision: &Value) -> Value {
    use checklist_domain::identity::Envelope;
    use uuid::Uuid;

    let plan = owner_data(server, "media_bulk_prepare", decision).await;
    let chunk = &plan["chunks"][0];
    let id = Uuid::parse_str(chunk["command_id"].as_str().unwrap()).unwrap();
    let args = json!({"operation_id":plan["id"],"chunk_id":chunk["id"]});
    let owner = &server.db.owner;
    let request = |id, proof: &Envelope| {
        let mut body = args.clone();
        body["project_id"] = json!(PROJECT);
        body["command_id"] = json!(id);
        let request = server
            .request(reqwest::Method::POST, "/v1/commands/media_bulk_apply")
            .bearer_auth(&owner.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string());
        sign(request, owner, proof, &server.db.owner_key)
    };
    let unrelated = Uuid::new_v4();
    let proof = server
        .owner_headers_for_id("media_bulk_apply", Some(PROJECT), &args, unrelated)
        .await;
    let (_, denied) = json_response(request(unrelated, &proof), StatusCode::CONFLICT).await;
    assert_eq!(denied["error"]["code"], "COMMAND_ADMISSION_REQUIRED");

    let proof = server
        .owner_headers_for_id("media_bulk_apply", Some(PROJECT), &args, id)
        .await;
    let (_, committed) = json_response(request(id, &proof), StatusCode::OK).await;
    assert_eq!(committed["command_id"], json!(id));
    assert_eq!(committed["data"]["chunk"]["state"], "committed");
    assert_eq!(committed["data"]["chunk"]["command_id"], json!(id));
    let (_, replay) = json_response(request(id, &proof), StatusCode::OK).await;
    assert_eq!(replay, committed);
    committed["data"].clone()
}
