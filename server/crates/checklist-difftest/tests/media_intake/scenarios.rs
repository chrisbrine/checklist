#[path = "frozen.rs"]
mod frozen;
#[path = "large.rs"]
mod large;

pub(crate) use frozen::frozen;
pub(crate) use large::large_round;

use super::{
    commands::{capture, confirm, publication},
    harness::{Harness, User},
};
use crate::identity_fixture::PROJECT;
use checklist_domain::media_authoring::sha256;
use checklist_store::media_authoring::Method as Authoring;
use checklist_store::media_intake::Method::*;
use serde_json::{Value, json};

async fn mixed_draft_page(h: &Harness, args: Value) -> Value {
    if std::env::var("CHECKLIST_CAPTURE_MIXED_DRAFT").as_deref() != Ok("1") {
        return h.preview_args(User::Owner, &args).await.unwrap();
    }

    // Use the same owner preview request, retaining the HTTP body before decoding it.
    let mut body = args;
    body["project_id"] = json!(PROJECT);
    let response = h
        .client
        .post(format!("{}/v1/commands/media_publication_preview", h.base))
        .bearer_auth(&h.fixture.owner.access_token)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let bytes = response.bytes().await.unwrap();
    println!("MIXED_DRAFT_PAGE {}", std::str::from_utf8(&bytes).unwrap());
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    envelope["data"].clone()
}

pub(crate) async fn mixed_draft() {
    let h = Harness::new(|_| None).await;
    let round = h.create_round("Mixed Draft").await;
    let round_id = round["id"].as_str().unwrap();
    let b = add_unselected_item(&h, round_id).await;
    let seed = b"checklist.media.publication.selection.v1";
    assert_unready_selection(&h, round_id, seed).await;
    let a = create_item(
        &h,
        &json!({"round_id":round_id,"title":"A",
        "candidates":[{"slots":[{"slot_id":"text","text":"Ready inline A"}]}]}),
    )
    .await;
    let (last, row, ready_count) = check_mixed_preview_pages(&h, round_id, &a, &b).await;
    assert_selection_digest(&last, &row, ready_count, seed);
    publish_ready_item(&h, round_id, &a, &b, &last).await;
}

pub(crate) async fn limits() {
    let h = Harness::new(|_| None).await;
    let round = h.create_round("Bounded intake").await;
    let source = (0..202)
        .map(|index| format!("Line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let preview = h
        .command(
            User::Worker,
            Preview,
            &json!({"round_id":round["id"],"text":source}),
        )
        .await
        .unwrap();
    let id = &preview["id"];
    assert_eq!(preview["rows"].as_array().unwrap().len(), 50);
    assert_eq!(preview["row_count"], 202);
    let page1 = h
        .get(User::Worker, PROJECT, &json!({"intake_id":id,"limit":200}))
        .await
        .unwrap();
    assert_eq!(page1["rows"].as_array().unwrap().len(), 200);
    let cursor = &page1["next_cursor"];
    let tail = h
        .get(
            User::Worker,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor}),
        )
        .await
        .unwrap();
    assert_page_limits(&h, id, cursor, &tail).await;
    assert_capture_limit(&h, &preview, &page1, &tail).await;
}

async fn add_unselected_item(h: &Harness, round_id: &str) -> Value {
    create_item(
        h,
        &json!({"round_id":round_id,"title":"An unrelated Draft"}),
    )
    .await
}

async fn create_item(h: &Harness, args: &Value) -> Value {
    let method = Authoring::ItemCreate;
    let signed =
        crate::identity_fixture::sign_command(&h.fixture, method.name(), Some(PROJECT), args).await;
    let receipt = h
        .fixture
        .service
        .write_media(
            &h.fixture.owner.access_token,
            method,
            PROJECT,
            args,
            signed.mutation(),
        )
        .await
        .unwrap_or_else(|fault| panic!("{fault:?}"));
    use checklist_store::admission::{ReceiptBody, ReceiptOutcome, Terminal};
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) = receipt.outcome
    else {
        panic!("Draft item creation failed")
    };
    data
}

pub(crate) async fn intake_etag() {
    let h = Harness::new(|_| None).await;
    let worker = User::Worker;
    let round = h.create_round("Use a scoped HTTP intake validator").await;
    let text = (0..51)
        .map(|index| format!("ETag line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let intake = h
        .command(
            worker,
            Preview,
            &json!({"round_id":round["id"],"text":text}),
        )
        .await
        .unwrap();
    let query = json!({"intake_id":intake["id"],"limit":200});
    let tag = assert_etag_read_scope(&h, &query, &intake).await;
    assert_etag_controls_confirmation(&h, &intake, &query, &tag).await;
}

pub(crate) async fn publication_and_revision() {
    let h = Harness::new(|_| None).await;
    for publish_first in [false, true] {
        let round = h
            .create_round("Publish and revise the skipped duplicate")
            .await;
        let round_id = round["id"].as_str().unwrap();
        let owner = User::Owner;
        let (captured, skipped) = capture_with_skipped_duplicate(&h, round_id).await;
        let preview = h.preview(owner, round_id).await.unwrap();
        let publish = publication(&preview);
        let signed = h.sign(owner, Publish, &publish).await;
        let accepted = h.send(owner, Publish, &publish, &signed).await.unwrap();
        let pending = h.start(owner, Publish, &accepted).await;
        let revised =
            order_publication_and_revision(&h, pending, &captured, &skipped, publish_first).await;
        let result = h.send(owner, Publish, &publish, &signed).await;
        assert_winning_records(&h, round_id, &captured, (revised, result), publish_first).await;
    }
}

async fn check_mixed_preview_pages(
    h: &Harness,
    round_id: &str,
    a: &Value,
    b: &Value,
) -> (Value, Value, usize) {
    let first = mixed_draft_page(h, json!({"round_id":round_id,"limit":1})).await;
    assert_eq!(first["has_more"], true);
    assert!(first["selection"].is_null());
    let last = mixed_draft_page(
        h,
        json!({"round_id":round_id,"limit":1,"cursor":first["next_cursor"]}),
    )
    .await;
    assert_eq!(last["has_more"], false);
    assert!(last["next_cursor"].is_null());
    assert!(
        last["round"] == first["round"],
        "preview round header changed across pages"
    );
    assert_eq!(last["round"]["state"], "draft");
    assert_eq!(last["round"]["id"], round_id);
    assert_eq!(last["round"]["project_id"], PROJECT);
    let (row, ready_count) = check_mixed_rows(&first, &last, a, b);
    (last, row, ready_count)
}

async fn publish_ready_item(h: &Harness, round_id: &str, a: &Value, b: &Value, last: &Value) {
    let published = h
        .command(
            User::Owner,
            Publish,
            &json!({"round_id":round_id,
        "expected_revision":last["round"]["revision"],
        "observed_context_token":last["round"]["observed_context_token"],"selection":last["selection"]}),
        )
        .await
        .unwrap();
    assert_eq!(published["state"], "open");
    assert_eq!(published["manifest"]["item_count"], 1);
    for (item, is_published) in [(a, true), (b, false)] {
        let read = h
            .read_authoring(
                User::Owner,
                Authoring::ItemGet,
                &json!({"round_id":round_id,"item_id":item["id"]}),
            )
            .await;
        assert_eq!(read["published"], is_published);
        assert_eq!(
            read["revision"].as_i64().unwrap(),
            item["revision"].as_i64().unwrap() + i64::from(is_published)
        );
    }
}

async fn assert_capture_limit(h: &Harness, preview: &Value, page1: &Value, tail: &Value) {
    let id = &preview["id"];
    let cursor = &page1["next_cursor"];
    let confirmed = h
        .command(User::Worker, Confirm, &confirm(preview))
        .await
        .unwrap();
    assert_eq!(
        h.get(
            User::Worker,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor})
        )
        .await
        .unwrap_err(),
        "CURSOR_RESET"
    );
    let more = [
        page1["row_ids"].as_array().unwrap().as_slice(),
        &tail["row_ids"].as_array().unwrap()[..1],
    ]
    .concat();
    assert_eq!(
        h.command(User::Worker, Capture, &capture(&confirmed, json!(more)))
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
    let result = h
        .command(
            User::Worker,
            Capture,
            &capture(&confirmed, page1["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "partial");
    let result = h
        .command(
            User::Worker,
            Capture,
            &capture(&result, tail["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "captured");
}

async fn assert_etag_controls_confirmation(h: &Harness, intake: &Value, query: &Value, tag: &str) {
    let mut command = confirm(intake);
    command["if_match"] = json!(tag);
    let confirmed = h.command(User::Worker, Confirm, &command).await.unwrap();
    assert_eq!(confirmed["state"], "capturing");
    assert_eq!(
        h.command(User::Worker, Confirm, &command)
            .await
            .unwrap_err(),
        "REVISION_CONFLICT"
    );
    let updated = h
        .get_response(User::Worker, PROJECT, query, Some(tag))
        .await;
    assert_eq!(updated.status(), reqwest::StatusCode::OK);
    assert_ne!(updated.headers()["etag"].to_str().unwrap(), tag);
    let wildcard = h
        .get_response(User::Worker, PROJECT, query, Some("*"))
        .await;
    assert_eq!(wildcard.status(), reqwest::StatusCode::OK);
    assert_eq!(wildcard.headers()["etag"], updated.headers()["etag"]);
    let mut stale_basis = confirm(&confirmed);
    stale_basis["if_match"] = json!(format!(
        "\"{}-{}",
        confirmed["revision"],
        tag.split_once('-').unwrap().1
    ));
    assert_eq!(
        h.command(User::Worker, Confirm, &stale_basis)
            .await
            .unwrap_err(),
        "REVISION_CONFLICT"
    );
}

async fn order_publication_and_revision(
    h: &Harness,
    pending: super::harness::Pending,
    captured: &Value,
    skipped: &Value,
    publish_first: bool,
) -> Result<Value, String> {
    let revise = json!({"intake_id":captured["id"],"expected_revision":captured["revision"],
        "resolutions":[{"row_id":skipped,"disposition":"skip","title":"Reviewed skip"}]});
    if publish_first {
        h.finish(Publish, pending).await.unwrap();
        h.command(User::Worker, Revise, &revise).await
    } else {
        let revised = h.command(User::Worker, Revise, &revise).await;
        h.finish(Publish, pending).await.unwrap();
        revised
    }
}

async fn capture_with_skipped_duplicate(h: &Harness, round_id: &str) -> (Value, Value) {
    let intake = h
        .command(
            User::Worker,
            Preview,
            &json!({"round_id":round_id,"text":"Keep\nKeep"}),
        )
        .await
        .unwrap();
    let skipped = intake["rows"][1]["id"].clone();
    let intake = h.command(User::Worker, Revise, &json!({"intake_id":intake["id"],
            "expected_revision":intake["revision"],"resolutions":[{"row_id":skipped,"disposition":"skip"}]}))
            .await.unwrap();
    let confirmed = h
        .command(User::Worker, Confirm, &confirm(&intake))
        .await
        .unwrap();
    let captured = h
        .command(
            User::Worker,
            Capture,
            &capture(&confirmed, json!([confirmed["rows"][0]["id"]])),
        )
        .await
        .unwrap();
    (captured, skipped)
}

async fn assert_unready_selection(h: &Harness, round_id: &str, seed: &[u8]) {
    let unready = h.preview(User::Owner, round_id).await.unwrap();
    assert_eq!(unready["items"][0]["publication_ready"], false);
    assert_eq!(unready["selection"]["item_count"], 0);
    assert_eq!(unready["selection"]["digest"], sha256(seed));
    assert!(
        unready["selection"]["window"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

fn assert_selection_digest(last: &Value, row: &Value, ready_count: usize, seed: &[u8]) {
    let terminal = &last["selection"];
    assert_eq!(terminal["item_count"].as_u64(), Some(ready_count as u64));
    let mut frame = ring::digest::digest(&ring::digest::SHA256, seed)
        .as_ref()
        .to_vec();
    for value in [
        row["item_id"].as_str().unwrap(),
        &row["expected_revision"].to_string(),
        row["target_id"].as_str().unwrap(),
        row["review_basis_signature"].as_str().unwrap(),
    ] {
        checklist_domain::media_authoring::atom(&mut frame, value);
    }
    assert_eq!(terminal["digest"], sha256(&frame));
    assert!(terminal["window"].as_str().is_some_and(|s| !s.is_empty()));
}

async fn assert_page_limits(h: &Harness, id: &Value, cursor: &Value, tail: &Value) {
    assert_eq!(tail["rows"].as_array().unwrap().len(), 2);
    assert_eq!(tail["rows"][0]["source_index"], 200);
    assert_eq!(tail["has_more"], false);
    assert_eq!(
        h.get(
            User::Owner,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor})
        )
        .await
        .unwrap_err(),
        "CURSOR_RESET"
    );
    assert_eq!(
        h.get(User::Worker, PROJECT, &json!({"intake_id":id,"limit":201}))
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
}

async fn assert_etag_read_scope(h: &Harness, query: &Value, intake: &Value) -> String {
    let full = h.get_response(User::Worker, PROJECT, query, None).await;
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    let tag = full.headers()["etag"].to_str().unwrap().to_owned();
    let body: Value = serde_json::from_slice(&full.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"]["rows"].as_array().unwrap().len(), 51);
    let conditional = h
        .get_response(User::Worker, PROJECT, query, Some(&tag))
        .await;
    assert_eq!(conditional.status(), reqwest::StatusCode::NOT_MODIFIED);
    let other_issuer = h
        .get_response(User::Owner, PROJECT, query, Some(&tag))
        .await;
    assert_eq!(other_issuer.status(), reqwest::StatusCode::OK);
    assert_ne!(other_issuer.headers()["etag"], tag);
    let partial = h
        .get_response(
            User::Worker,
            PROJECT,
            &json!({"intake_id":intake["id"]}),
            Some(&tag),
        )
        .await;
    assert_eq!(partial.status(), reqwest::StatusCode::OK);
    assert!(partial.headers().get("etag").is_none());

    tag
}

async fn assert_winning_records(
    h: &Harness,
    round_id: &str,
    captured: &Value,
    outcomes: (Result<Value, String>, Result<Value, String>),
    publish_first: bool,
) {
    let (revised, result) = outcomes;
    let head = h
        .get(User::Worker, PROJECT, &json!({"intake_id":captured["id"]}))
        .await
        .unwrap();
    let manifests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE round_id=$1 AND family='media_round_manifest'",
    ).bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
    if publish_first {
        assert_eq!(revised.unwrap_err(), "MEDIA_ROUND_NOT_DRAFT");
        assert_eq!(result.unwrap()["data"]["state"], "open");
        assert_eq!(head["plan_id"], captured["plan_id"]);
        assert_eq!(manifests, 1);
    } else {
        assert_eq!(head["plan_id"], revised.unwrap()["plan_id"]);
        assert_ne!(head["plan_id"], captured["plan_id"]);
        assert_eq!(result.unwrap_err(), "MEDIA_PLAN_REQUIRED");
        assert_eq!(manifests, 0);
    }
}

fn check_mixed_rows(first: &Value, last: &Value, a: &Value, b: &Value) -> (Value, usize) {
    let mut pages = Vec::new();
    for page in [first, last] {
        let [row] = page["items"].as_array().unwrap().as_slice() else {
            panic!("expected one preview row per page");
        };
        pages.push(row);
    }
    assert!(pages[0]["item_id"].as_str().unwrap() < pages[1]["item_id"].as_str().unwrap());
    let ready: Vec<_> = pages
        .iter()
        .filter(|row| row["publication_ready"] == true)
        .collect();
    assert_eq!(ready.len(), 1);
    let row = ready[0];
    assert_eq!(row["item_id"], a["id"]);
    assert_eq!(row["expected_revision"], a["revision"]);
    assert_eq!(row["target_id"], a["draft_target"]["id"]);
    assert_eq!(
        row["review_basis_signature"],
        a["draft_target"]["review_basis_signature"]
    );
    assert!(
        pages
            .iter()
            .any(|row| row["publication_ready"] == false && row["item_id"] == b["id"])
    );

    ((**row).clone(), ready.len())
}
