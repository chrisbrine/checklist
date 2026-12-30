use super::add_unselected_item;
use crate::{
    commands::{capture, confirm},
    harness::{Harness, Signed, User},
    identity_fixture::{PROJECT, command_digest},
};
use checklist_store_media_authoring::{Method as Authoring, Record};
use checklist_store_media_intake::Method::*;
use checklist_store_runtime::base::fixture::admission;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) async fn large_round(count: usize, paged: bool) {
    let h = Harness::new(|_| None).await;
    let round = h.create_round("Publish more than 2,048 items").await;
    let round_id = round["id"].as_str().unwrap();
    capture_large_round(&h, round_id, count).await;
    let unselected = if paged {
        Some(add_unselected_item(&h, round_id).await)
    } else {
        None
    };
    let (last, staged, observed) = collect_selection(&h, &round, count, paged).await;
    let selection = if paged {
        json!({"staged":staged})
    } else {
        last["selection"].clone()
    };
    let mut publish = json!({"round_id":round_id,"expected_revision":last["round"]["revision"],
        "observed_context_token":last["round"]["observed_context_token"],"selection":selection});
    assert!(publish.to_string().len() < 512);

    if !paged {
        assert_bad_digest_rolls_back(&h, round_id, &mut publish).await;
    }
    let recovered = publish_large_round(&h, count, paged, &publish).await;
    assert_open_round(&h, round_id, &recovered, observed, unselected, paged).await;
}

async fn assert_paged_authoring_reads(
    h: &Harness,
    round: &str,
    manifest: &checklist_store_media_authoring::Record,
    member: &Value,
    draft: &Value,
) {
    use checklist_store_media_authoring::Method::{ItemPage, RoundGet};
    let query = json!({"round_id":round});
    assert_manifest_summary(h, &query, manifest).await;
    let worker = h.read_authoring(User::Worker, RoundGet, &query).await;
    assert_eq!(worker["manifest"]["digest"], manifest.body["digest"]);
    assert_eq!(worker["total"], 4098);
    assert_eq!(worker["has_more"], true);
    let next = h
        .read_authoring(
            User::Worker,
            RoundGet,
            &json!({"round_id":round,"cursor":worker["next_cursor"]}),
        )
        .await;
    assert_ne!(next["items"][0]["item_id"], worker["items"][0]["item_id"]);
    let owner_page = h.read_authoring(User::Owner, ItemPage, &query).await;
    assert_eq!(owner_page["total"], 4098);
    assert_eq!(owner_page["has_more"], true);

    assert_selected_and_draft_targets(h, round, member, draft).await;
    assert_worker_and_owner_draft_summary(h, round, &worker, member, draft).await;
    let rows = worker["items"].as_array().unwrap();
    assert_draft_in_worker_pages(h, round, rows, next, draft).await;
}

async fn assert_manifest_summary(h: &Harness, query: &Value, manifest: &Record) {
    let header = h
        .read_authoring(User::Owner, Authoring::RoundHeader, query)
        .await;
    assert_eq!(header["manifest"]["id"], manifest.id());
    assert_eq!(header["manifest"]["digest"], manifest.body["digest"]);
    assert_eq!(header["manifest"]["item_count"], 4097);
    assert_eq!(header["manifest"]["page_count"], 129);
    assert!(header["manifest"].get("items").is_none());
}

async fn capture_large_round(h: &Harness, round_id: &str, count: usize) {
    for start in (0..count).step_by(200) {
        let text = (start..(start + 200).min(count))
            .map(|index| format!("Captured line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let intake = h
            .command(
                User::Worker,
                Preview,
                &json!({"round_id":round_id,"text":text}),
            )
            .await
            .unwrap();
        let head = h
            .get(
                User::Worker,
                PROJECT,
                &json!({"intake_id":intake["id"],"limit":200}),
            )
            .await
            .unwrap();
        let confirmed = h
            .command(User::Worker, Confirm, &confirm(&intake))
            .await
            .unwrap();
        let captured = h
            .command(
                User::Worker,
                Capture,
                &capture(&confirmed, head["row_ids"].clone()),
            )
            .await
            .unwrap();
        assert_eq!(captured["state"], "captured");
    }
}

async fn stage_preview_selection(h: &Harness, round_id: &str, chosen: Vec<Value>, staged: Value) -> Value {
    let mut stage = json!({"round_id":round_id,"selection_items":chosen});
    if !staged.is_null() { stage["selection_cursor"] = staged; }
    let next = h.preview_args(User::Owner, &stage).await.unwrap()["selection"]["staged"].clone();
    assert!(next.is_string());
    next
}

async fn collect_selection(
    h: &Harness,
    round: &Value,
    count: usize,
    paged: bool,
) -> (Value, Value, BTreeSet<String>) {
    let round_id = round["id"].as_str().unwrap();
    let mut query = json!({"round_id":round_id,"limit":200});
    let mut observed = std::collections::BTreeSet::new();
    let mut staged = Value::Null;
    let last = loop {
        let page = h.preview_args(User::Owner, &query).await.unwrap();
        let items = page["items"].as_array().unwrap();
        assert!(items.len() <= 200);
        let header = &page["round"];
        assert_eq!(header["revision"], round["revision"]);
        let chosen = collect_ready_rows(items, paged, &mut observed);
        if paged && !chosen.is_empty() {
            staged = stage_preview_selection(h, round_id, chosen, staged).await;
        }
        if page["has_more"] == false {
            break page;
        }
        assert!(page["selection"].is_null());
        if !paged && query.get("cursor").is_none() {
            add_unselected_item(h, round_id).await;
        }
        query["cursor"] = page["next_cursor"].clone();
    };
    assert_eq!(observed.len(), count);
    assert_eq!(last["selection"]["item_count"], count);
    (last, staged, observed)
}

async fn assert_bad_digest_rolls_back(h: &Harness, round_id: &str, publish: &mut Value) {
    // A bad final digest fails after visiting the pages. The transaction restores
    // earlier Draft heads and leaves no manifest or provisional targets.
    let good_digest = publish["selection"]["digest"].clone();
    publish["selection"]["digest"] = json!("0".repeat(64));
    assert_eq!(
        h.command(User::Owner, Publish, publish).await.unwrap_err(),
        "MEDIA_BASIS_CHANGED"
    );
    let retained: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE family='media_round_manifest'),
                count(*) FILTER (WHERE family='media_item_target' AND details ? 'published_from_target_id')
         FROM checklist.media_records WHERE round_id=$1",
    ).bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(retained, (0, 0));
    publish["selection"]["digest"] = good_digest;
}

async fn reauthorize_staged_publication(
    h: &Harness,
    count: usize,
    publish: &Value,
    signed: &Signed,
    accepted: &Value,
) -> Value {
    let pinned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.query_snapshots
        WHERE NOT isfinite(expires_at)",
    )
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(pinned as usize, count.div_ceil(200));
    admission(&h.fixture.store)
        .restart_operations()
        .await
        .unwrap();
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.query_snapshots
         WHERE isfinite(expires_at) AND expires_at > clock_timestamp() + interval '29 days'",
    )
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(retained, pinned);
    let envelope = h
        .fixture
        .service
        .owner_challenge(
            &h.fixture.owner.access_token,
            Publish.name(),
            Some(PROJECT),
            accepted["command_id"].as_str().unwrap().parse().unwrap(),
            command_digest(Publish.name(), Some(PROJECT), publish),
        )
        .await
        .unwrap()
        .envelope;
    let fresh = checklist_store_identity::owner::OwnerHeaders {
        device_id: h.fixture.owner.issuer_id.clone(),
        challenge_id: envelope.challenge_id,
        signature: h.fixture.owner_key.sign(&envelope),
    };
    let resumed = h
        .send_with_owner_headers(User::Owner, Publish, publish, signed, Some(&fresh))
        .await
        .unwrap();
    assert_eq!(resumed["command_outcome"], "accepted");
    assert_eq!(resumed["operation_id"], accepted["operation_id"]);
    resumed
}

async fn publish_large_round(h: &Harness, count: usize, paged: bool, publish: &Value) -> Value {
    let signed = h.sign(User::Owner, Publish, publish).await;
    let accepted = h
        .send(User::Owner, Publish, publish, &signed)
        .await
        .unwrap();
    assert_eq!(accepted["command_outcome"], "accepted");
    let running = if paged {
        reauthorize_staged_publication(h, count, publish, &signed, &accepted).await
    } else {
        accepted.clone()
    };
    let pending = h.start(User::Owner, Publish, &running).await;
    h.finish(Publish, pending).await.unwrap();
    let recovered = h
        .send(User::Owner, Publish, publish, &signed)
        .await
        .unwrap();
    assert_eq!(recovered["operation_id"], accepted["operation_id"]);
    assert_eq!(recovered["data"]["state"], "open");
    assert_eq!(recovered["data"]["manifest"]["item_count"], count);
    if paged {
        let extended: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.query_snapshots WHERE expires_at > clock_timestamp()+interval '1 day'",
        ).fetch_one(&h.fixture.pool).await.unwrap();
        assert_eq!(extended, 0);
    }
    recovered
}

async fn assert_stored_manifest(
    h: &Harness,
    recovered: &Value,
    observed: BTreeSet<String>,
    paged: bool,
) -> (Record, Option<Value>) {
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let manifest = checklist_store_media_authoring::get_record(
        &mut db,
        PROJECT,
        "media_round_manifest",
        recovered["data"]["manifest_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let mut stored = std::collections::BTreeSet::new();
    let mut first_member = None;
    let mut ordinal = 0;
    while let Some(members) =
        checklist_store_media_intake::manifest_member_page(&mut db, &manifest, ordinal)
            .await
            .unwrap()
    {
        assert!((1..=32).contains(&members.len()));
        for item in members {
            assert!(stored.insert(item["item_id"].as_str().unwrap().to_owned()));
            first_member.get_or_insert(item);
        }
        ordinal += 1;
    }
    assert_eq!(
        manifest.body["page_count"].as_u64(),
        paged.then_some(ordinal)
    );
    assert_eq!(stored, observed);
    drop(db);
    (manifest, first_member)
}

async fn assert_selected_and_draft_targets(
    h: &Harness,
    round: &str,
    member: &Value,
    draft: &Value,
) {
    let target = |item: &Value| json!({"round_id":round,"item_id":item["item_id"]});
    let selected = h
        .read_authoring(User::Owner, Authoring::ItemGet, &target(member))
        .await;
    assert_eq!(selected["published"], true);
    assert_eq!(selected["target"]["id"], member["target_id"]);
    assert_eq!(selected["target"]["revision"], member["target_revision"]);
    assert_eq!(
        selected["target"]["review_basis_signature"],
        member["review_basis_signature"]
    );
    let unselected = h
        .read_authoring(
            User::Owner,
            Authoring::ItemGet,
            &json!({"round_id":round,"item_id":draft["id"]}),
        )
        .await;
    assert_eq!(unselected["published"], false);
    assert_eq!(unselected["target"]["id"], draft["draft_target_id"]);
}

async fn assert_draft_in_worker_pages(
    h: &Harness,
    round: &str,
    rows: &[Value],
    next: Value,
    draft: &Value,
) {
    for row in rows {
        if row["item_id"] == draft["id"] {
            assert_eq!(row["target_id"], draft["draft_target_id"]);
            return;
        }
    }
    let mut page = next;
    for _ in 1..4098_usize.div_ceil(100) {
        if let Some(row) = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["item_id"] == draft["id"])
        {
            assert_eq!(row["target_id"], draft["draft_target_id"]);
            return;
        }
        assert_eq!(
            page["has_more"], true,
            "unselected Draft missing from worker round"
        );
        page = h
            .read_authoring(
                User::Worker,
                Authoring::RoundGet,
                &json!({"round_id":round,"cursor":page["next_cursor"]}),
            )
            .await;
    }
    panic!("unselected Draft missing from worker round");
}

fn collect_ready_rows(items: &[Value], paged: bool, observed: &mut BTreeSet<String>) -> Vec<Value> {
    let mut chosen = Vec::new();
    for item in items {
        if !paged {
            assert_eq!(item["publication_ready"], true);
        }
        if item["publication_ready"] == true {
            assert!(observed.insert(item["item_id"].as_str().unwrap().to_owned()));
            chosen.push(json!({"item_id":item["item_id"],"target_id":item["target_id"],
                "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"]}));
        }
    }
    chosen
}

async fn assert_open_round(
    h: &Harness,
    round_id: &str,
    recovered: &Value,
    observed: BTreeSet<String>,
    unselected: Option<Value>,
    paged: bool,
) {
    let (manifest, first_member) = assert_stored_manifest(h, recovered, observed, paged).await;
    if let Some(unselected) = unselected {
        assert_paged_authoring_reads(h, round_id, &manifest, &first_member.unwrap(), &unselected)
            .await;
    }
    let open = h
        .preview_args(User::Owner, &json!({"round_id":round_id,"limit":1}))
        .await
        .unwrap();
    assert_eq!(open["round"]["state"], "open");
    assert_eq!(open["items"].as_array().unwrap().len(), 1);
    assert!(open["round"].get("manifest").is_none());
}

async fn assert_worker_and_owner_draft_summary(
    h: &Harness,
    round: &str,
    worker: &Value,
    member: &Value,
    draft: &Value,
) {
    let rows = worker["items"].as_array().unwrap();
    let selected = rows
        .iter()
        .find(|row| row["item_id"] == member["item_id"])
        .unwrap();
    assert_eq!(selected["target_id"], member["target_id"]);
    let sorted =
        json!({"round_id":round,"limit":1,"list":{"sort":[{"key":"title","order":"ascending"}]}});
    let sorted_owner = h
        .read_authoring(User::Owner, Authoring::ItemPage, &sorted)
        .await;
    assert_eq!(sorted_owner["rows"][0]["id"], draft["id"]);
    assert_eq!(
        sorted_owner["rows"][0]["target_id"],
        draft["draft_target_id"]
    );
}
