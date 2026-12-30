use crate::{
    assembly::{Assembly, send, sign},
    identity_fixture::PROJECT,
    linked_round::{linked_draft, owner},
    steps::{agent, project_query, query, rows, run, text},
    tickets::{queued_ticket, seed_project},
};
use reqwest::StatusCode;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: assembled HTTPS, PostgreSQL and Garage"
)]
async fn s2_owner_cycle() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "W2 owner decision").await;
    let worker = agent(&server, "w2-requester", &["human_request_create"]).await;
    let request = run(
        &server,
        &worker,
        "human_request_create",
        json!({
            "task_id":ticket, "title":"Choose the next owner action", "blocking":true,
            "questions":[{"id":"next","prompt":"What should happen next?"}],
        }),
    )
    .await;
    assert_eq!(request["state"], "pending");
    let round = linked_draft(&server, &ticket).await;
    let (ready, parked) = draft_items(&server, text(&round, "id")).await;
    assert_inbox(&server, &request, &round, &ready, &parked).await;

    let answer = answer_request(&server, &request).await;
    assert_eq!(answer["state"], "answered");
    assert_eq!(answer["responses"][0]["origin"], "human_ui");
    let published = publish(&server, &round, &ready, &parked).await;
    assert_eq!(published["state"], "open");
    assert_eq!(published["manifest"]["item_count"], 1);
    let item = read_item(&server, &round, &ready).await;
    let withheld = read_item(&server, &round, &parked).await;
    assert_eq!(item["published"], true);
    assert_eq!(
        item["target"]["manifest_id"],
        text(&published["manifest"], "id")
    );
    assert_eq!(
        item["target"]["review_basis_signature"],
        ready["draft_target"]["review_basis_signature"]
    );
    assert_eq!(
        item["target"]["published_from_target_id"],
        ready["draft_target"]["id"]
    );
    assert_eq!(withheld["published"], false);
    assert!(withheld["target"]["published_from_target_id"].is_null());

    let accepted = decide(&server, &published, &item).await;
    assert_eq!(accepted["decisions"][0]["disposition"], "accepted");
    assert_eq!(accepted["decisions"][0]["origin"], "human_ui");
    assert_eq!(
        accepted["decisions"][0]["winner_id"],
        item["target"]["candidate_ids"][0]
    );
}

async fn draft_items(server: &Assembly, round: &str) -> (Value, Value) {
    let fixture: Value =
        serde_json::from_str(include_str!("../../fixtures/3Ga/scoped-authoring.json")).unwrap();
    let example = rows(&fixture, "steps")
        .iter()
        .find(|step| step["id"] == "initial-item")
        .unwrap();
    let mut args = example["params"].clone();
    args["round_id"] = json!(round);
    let ready = owner(server, "media_item_create", args.clone()).await;
    args["title"] = json!("Still waiting for a candidate");
    args["candidates"] = json!([]);
    let parked = owner(server, "media_item_create", args).await;
    assert_ne!(ready["id"], parked["id"]);
    (ready, parked)
}

async fn assert_inbox(
    server: &Assembly,
    request: &Value,
    round: &Value,
    ready: &Value,
    parked: &Value,
) {
    let inbox = query(
        server,
        &server.db.owner,
        "/v1/workspace",
        &[("surface", "requests"), ("owner_inbox_status", "open")],
    )
    .await;
    let visible = rows(&inbox["owner_inbox"], "rows");
    assert!(visible.iter().any(|row| row["id"] == request["id"]));
    assert!(visible.iter().all(|row| row["kind"] != "media"
        && row["id"] != ready["id"]
        && row["id"] != parked["id"]));
    let media = query(
        server,
        &server.db.owner,
        "/v1/workspace",
        &[
            ("surface", "requests"),
            ("owner_inbox_status", "open"),
            ("owner_inbox_kind", "media"),
        ],
    )
    .await;
    let media_rows = rows(&media["owner_inbox"], "rows");
    assert!(media_rows.iter().any(|row| row["kind"] == "media"
        && row["id"] == ready["id"]
        && row["round_id"] == round["id"]
        && row["round_state"] == "draft"
        && row["publication_ready"] == true));
    assert!(
        media_rows
            .iter()
            .all(|row| row["id"] != parked["id"] && row["id"] != request["id"])
    );
}

async fn answer_request(server: &Assembly, request: &Value) -> Value {
    let detail = query(
        server,
        &server.db.owner,
        &format!("/v1/projects/{PROJECT}/requests/{}", text(request, "id")),
        &[],
    )
    .await;
    signed_with_lost_body(server, "human_request_answer", json!({
        "request_id":request["id"], "expected_revision":detail["revision"],
        "form_revision":detail["form_revision"], "form_identity":detail["form_identity"],
        "response":"answered", "answers":[{"question_id":"next","text":"Publish the ready candidate"}],
    })).await
}

async fn publish(server: &Assembly, round: &Value, ready: &Value, parked: &Value) -> Value {
    let preview = owner(
        server,
        "media_publication_preview",
        json!({"round_id":round["id"]}),
    )
    .await;
    let items = rows(&preview, "items");
    // The preview includes every Draft item; only publication-ready rows are signed.
    assert_eq!(items.len(), 2);
    let selected: Vec<_> = items
        .iter()
        .filter(|item| item["publication_ready"] == true)
        .collect();
    assert_eq!(selected.len(), 1);
    let item = selected[0];
    assert_preview_item(item, ready, true);
    let withheld = items
        .iter()
        .find(|item| item["item_id"] == parked["id"])
        .unwrap();
    assert_preview_item(withheld, parked, false);
    signed_with_lost_body(server, "media_round_publish", json!({
        "round_id":round["id"], "expected_revision":preview["round"]["revision"],
        "observed_context_token":preview["round"]["observed_context_token"], "items":[{
            "item_id":item["item_id"], "expected_revision":item["expected_revision"],
            "target_id":item["target_id"], "review_basis_signature":item["review_basis_signature"],
        }],
    })).await
}

fn assert_preview_item(preview: &Value, item: &Value, ready: bool) {
    assert_eq!(preview["item_id"], item["id"]);
    assert_eq!(preview["expected_revision"], item["revision"]);
    assert_eq!(preview["target_id"], item["draft_target"]["id"]);
    assert_eq!(
        preview["review_basis_signature"],
        item["draft_target"]["review_basis_signature"]
    );
    assert_eq!(preview["publication_ready"], ready);
}

async fn read_item(server: &Assembly, round: &Value, item: &Value) -> Value {
    let current = project_query(
        server,
        &server.db.owner,
        "/v1/queries/media_item_get",
        &[
            ("round_id", text(round, "id")),
            ("item_id", text(item, "id")),
        ],
    )
    .await;
    assert_eq!(current["id"], item["id"]);
    current
}

async fn decide(server: &Assembly, published: &Value, item: &Value) -> Value {
    let target = &item["target"];
    assert!(target["published_from_target_id"].is_string());
    signed_with_lost_body(server, "media_decide", json!({
        "round_id":published["id"], "expected_revision":published["revision"],
        "observed_context_token":published["observed_context_token"],
        "manifest_id":published["manifest"]["id"], "manifest_digest":published["manifest"]["digest"],
        "disposition":"accepted", "items":[{
            "item_id":item["id"], "expected_revision":item["revision"], "target_id":target["id"],
            "winner_id":target["candidate_ids"][0], "review_basis_signature":target["review_basis_signature"],
        }],
    })).await
}

async fn signed_with_lost_body(server: &Assembly, method: &str, args: Value) -> Value {
    let owner = &server.db.owner;
    let admission = server.mint(owner).await;
    let proof = server
        .owner_headers(method, Some(PROJECT), &args, &admission)
        .await;
    let response = send(sign(
        server.command(method, Some(PROJECT), &args, owner, &admission),
        owner,
        &proof,
        &server.db.owner_key,
    ))
    .await;
    let status = response.status();
    if !status.is_success() {
        let (_, error) = crate::assembly::response_json(response, status).await;
        panic!("{method} returned {status}: {}", error["error"]["code"]);
    }
    if method == "media_round_publish" {
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    // Lose the response body after admission. Recover using the already-known command ID.
    drop(response);
    let receipt = send(server.get(&format!("/v1/commands/{}", admission.id), owner)).await;
    let (_, receipt) = crate::assembly::response_json(receipt, StatusCode::OK).await;
    assert_eq!(receipt["command_id"], admission.id.to_string());
    // An accepted command has an operation even if command status already sees its result.
    let recovered = if status == StatusCode::ACCEPTED {
        server
            .wait_for_terminal(owner, Some(PROJECT), &receipt)
            .await
    } else {
        receipt
    };
    assert_eq!(recovered["command_outcome"], "succeeded");
    recovered["data"].clone()
}
