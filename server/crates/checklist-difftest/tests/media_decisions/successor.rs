use crate::{
    harness::{Harness, success},
    identity_fixture::{PROJECT, Signed, sign_command},
    scenarios::publication,
};
use checklist_store_media_authoring::{self as authoring, Method as A, get_record};
use checklist_store_media_decisions::{Method as M, target_candidates};
use serde_json::{Value, json};

pub(crate) async fn run() {
    let h = Harness::new().await;
    h.seed_type().await;
    let (round, item, omitted, unrelated_item) = predecessor(&h).await;
    let (source_item, source_target, decision) = accept(&h, &round["id"], &item["id"]).await;
    let (req, atomic_refusal) =
        refuse_unpublished_source(&h, &round, &item, &omitted, &decision).await;
    let (worker_args, worker_gate) = assert_worker_gate(&h, &round, &item, &decision).await;
    let signed = sign_command(&h.fixture, M::RoundSuccessor.name(), Some(PROJECT), &req).await;
    let owner = write_owner_successor(&h, &req, &signed, true).await;
    let owner_decision = assert_carried_owner_candidate(
        &h,
        &owner["successor"]["items"][0],
        &source_target,
        &decision,
        &unrelated_item,
    )
    .await;
    let withdrawal = assert_linked_withdrawal(&h, &round, &item, &source_item, &decision).await;
    let worker_decision = allow_worker_successor(&h, &worker_args, &source_target, &decision).await;
    let same_id_replay = close_and_replay_owner_successor(&h, &round, &req, &signed, &owner).await;
    let changed_reason = assert_changed_basis(&h, &round, &item, &decision, &source_target).await;

    let trace = json!({"atomic_refusal":atomic_refusal,"worker_gate":worker_gate,
        "same_basis_carried":owner["successor"]["items"][0]["carried"],"same_id_replay":same_id_replay,
        "owner_origin":owner_decision["origin"],"worker_origin":worker_decision["origin"],
        "withdrawal":withdrawal,"changed_basis_reason":changed_reason});
    let expected: Value =
        serde_json::from_str(include_str!("../../fixtures/3Gc/successor.json")).unwrap();
    assert_eq!(trace, expected);
    println!("3Gc successor {trace}");
}

async fn predecessor(h: &Harness) -> (Value, Value, Value, Value) {
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Predecessor"}),
        )
        .await;
    let item = make_item(h, &round["id"], "Reviewed source").await;
    let omitted = h
        .author(
            A::ItemCreate,
            &json!({"round_id":round["id"],"title":"Unpublished source"}),
        )
        .await;
    let other_round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Unrelated round"}),
        )
        .await;
    let unrelated_item = make_item(h, &other_round["id"], "Unrelated source").await;
    let mut publish = publication(&h.preview(&round["id"]).await);
    publish["items"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["item_id"] == item["id"]);
    success(h.publish(&publish, false).await.0).unwrap();
    (round, item, omitted, unrelated_item)
}

async fn refuse_unpublished_source(
    h: &Harness,
    round: &Value,
    item: &Value,
    omitted: &Value,
    decision: &Value,
) -> (Value, String) {
    let req = successor_args(h, &round["id"], &item["id"], &decision["id"], false).await;
    let mut invalid = req.clone();
    invalid["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"item_id":omitted["id"]}));
    let atomic_refusal = h.decide(M::RoundSuccessor, &invalid).await.unwrap_err();
    assert_eq!(successor_count(h, &round["id"]).await, 0);

    (req, atomic_refusal)
}

async fn assert_carried_owner_candidate(
    h: &Harness,
    owner_result: &Value,
    source_target: &authoring::Record,
    decision: &Value,
    unrelated_item: &Value,
) -> Value {
    let carried = check_carried(h, owner_result, source_target, decision, None).await;
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let copied_item = get_record(
        &mut db,
        PROJECT,
        authoring::ITEM,
        owner_result["item_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let mut target = get_record(
        &mut db,
        PROJECT,
        authoring::TARGET,
        owner_result["target_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        target_candidates(&mut db, &copied_item, &target)
            .await
            .unwrap()[0]
            .id(),
        decision["winner_id"]
    );
    target.body["candidate_ids"] = unrelated_item["draft_target"]["candidate_ids"].clone();
    let unrelated = target_candidates(&mut db, &copied_item, &target)
        .await
        .err()
        .expect("unrelated candidate");
    assert_eq!(crate::harness::fault(unrelated), "NOT_FOUND");
    drop(db);
    carried
}

async fn allow_worker_successor(
    h: &Harness,
    worker_args: &Value,
    source_target: &authoring::Record,
    decision: &Value,
) -> Value {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let receipt = h
        .worker_command(M::RoundSuccessor, worker_args)
        .await
        .unwrap();
    let worker = success(h.settle_successor(receipt, true).await).unwrap();
    let worker_result = &worker["successor"]["items"][0];
    check_carried(
        h,
        worker_result,
        source_target,
        decision,
        Some(&h.worker.issuer_id),
    )
    .await
}

async fn assert_changed_basis(
    h: &Harness,
    round: &Value,
    item: &Value,
    decision: &Value,
    source_target: &authoring::Record,
) -> Value {
    h.decide(
        M::ContextApprove,
        &json!({"kind":"direction","type_id":"fixture-text",
        "body":"Change the context of future comparisons"}),
    )
    .await
    .unwrap();
    let req = successor_args(h, &round["id"], &item["id"], &decision["id"], false).await;
    let changed = h.decide(M::RoundSuccessor, &req).await.unwrap();
    let changed_item = &changed["items"][0];
    let changed_outcome = &changed["successor"]["items"][0];
    assert_eq!(changed_outcome["carried"], false);
    assert_eq!(
        changed_item["stale_predecessor_decision_id"],
        decision["id"]
    );
    assert!(changed_item.get("last_decision_id").is_none());
    assert_eq!(
        changed_item["draft_target"]["candidate_ids"],
        source_target.body["candidate_ids"]
    );
    assert_ne!(
        changed_item["draft_target"]["review_basis_signature"],
        source_target.body["review_basis_signature"]
    );
    assert_eq!(successor_count(h, &round["id"]).await, 3);

    changed_outcome["reason"].clone()
}

async fn make_item(h: &Harness, round: &Value, title: &str) -> Value {
    h.author(
        A::ItemCreate,
        &json!({"round_id":round,"title":title,"candidates":[
        {"slots":[{"slot_id":"text","text":title}]}]}),
    )
    .await
}

async fn observation(h: &Harness, id: &Value, worker: bool) -> Value {
    let round = h.header(id, worker).await;
    json!({"round_id":id,"expected_revision":round["revision"],
        "observed_context_token":round["observed_context_token"],
        "manifest_id":round["manifest"]["id"],"manifest_digest":round["manifest"]["digest"]})
}

async fn successor_args(
    h: &Harness,
    round: &Value,
    item: &Value,
    decision: &Value,
    worker: bool,
) -> Value {
    let mut args = observation(h, round, worker).await;
    args["source_round_id"] = args.as_object_mut().unwrap().remove("round_id").unwrap();
    args["title"] = json!("Successor");
    args["items"] = json!([{"item_id":item,"carry_decision_id":decision}]);
    args
}

async fn accept(
    h: &Harness,
    round: &Value,
    id: &Value,
) -> (authoring::Record, authoring::Record, Value) {
    let worker = h.header(round, true).await;
    let entry = worker["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["item_id"] == *id)
        .unwrap();
    let mut args = observation(h, round, false).await;
    args["disposition"] = json!("accepted");
    args["items"] = json!([{"item_id":id,"expected_revision":entry["revision"],"target_id":entry["target_id"],
        "review_basis_signature":entry["review_basis_signature"],"winner_id":entry["candidate_ids"][0]}]);
    let decision = h.decide(M::Decide, &args).await.unwrap()["decisions"][0].clone();
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let item = get_record(&mut db, PROJECT, authoring::ITEM, id.as_str().unwrap())
        .await
        .unwrap();
    let target = get_record(
        &mut db,
        PROJECT,
        authoring::TARGET,
        entry["target_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    (item, target, decision)
}

async fn check_carried(
    h: &Harness,
    outcome: &Value,
    source_target: &authoring::Record,
    source_decision: &Value,
    worker: Option<&str>,
) -> Value {
    assert_eq!(outcome["carried"], true);
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let target = get_record(
        &mut db,
        PROJECT,
        authoring::TARGET,
        outcome["target_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    assert_ne!(target.id(), source_target.id());
    assert_eq!(
        target.body["candidate_ids"],
        source_target.body["candidate_ids"]
    );
    assert_eq!(
        target.body["review_basis_signature"],
        source_target.body["review_basis_signature"]
    );
    let decision = get_record(
        &mut db,
        PROJECT,
        "media_owner_decision",
        outcome["decision_id"].as_str().unwrap(),
    )
    .await
    .unwrap()
    .body;
    assert_eq!(decision["carried_from_decision_id"], source_decision["id"]);
    assert_eq!(decision["winner_id"], source_decision["winner_id"]);
    assert_eq!(decision["author_session_id"], worker.unwrap_or("human"));
    let proof: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT owner_proof_id FROM checklist.media_records WHERE id=$1")
            .bind(decision["id"].as_str().unwrap())
            .fetch_one(&mut *db)
            .await
            .unwrap();
    assert_eq!(proof.is_none(), worker.is_some());
    decision
}

async fn successor_count(h: &Harness, source: &Value) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1
        AND family='media_round' AND details->>'predecessor_round_id'=$2",
    )
    .bind(PROJECT)
    .bind(source.as_str().unwrap())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap()
}

async fn assert_worker_gate(
    h: &Harness,
    round: &Value,
    item: &Value,
    decision: &Value,
) -> (Value, String) {
    let worker_args = successor_args(h, &round["id"], &item["id"], &decision["id"], true).await;
    let receipt = h
        .worker_command(M::RoundSuccessor, &worker_args)
        .await
        .unwrap();
    let worker_gate = success(h.settle_successor(receipt, true).await).unwrap_err();
    (worker_args, worker_gate)
}

async fn write_owner_successor(h: &Harness, req: &Value, signed: &Signed, settle: bool) -> Value {
    let receipt = {
        h.service.write(
            &h.fixture.owner.access_token,
            M::RoundSuccessor,
            PROJECT,
            req,
            signed.mutation(),
        )
    }
    .await
    .unwrap();
    if !settle {
        return success(receipt).unwrap();
    }
    let owner = success(h.settle_successor(receipt, false).await).unwrap();
    assert_eq!(owner["state"], "draft");
    assert_eq!(owner["predecessor_manifest_id"], req["manifest_id"]);
    assert_eq!(owner["successor"]["items"].as_array().unwrap().len(), 1);
    owner
}

async fn assert_linked_withdrawal(
    h: &Harness,
    round: &Value,
    item: &Value,
    source_item: &authoring::Record,
    decision: &Value,
) -> String {
    let mut withdraw = observation(h, &round["id"], false).await;
    withdraw["items"] = json!([{"item_id":item["id"], "expected_revision":source_item.body["revision"],
        "decision_id":decision["id"]}]);
    h.decide(M::Withdraw, &withdraw).await.unwrap_err()
}

async fn close_and_replay_owner_successor(
    h: &Harness,
    round: &Value,
    req: &Value,
    signed: &Signed,
    owner: &Value,
) -> bool {
    let finish = observation(h, &round["id"], false).await;
    assert_eq!(
        h.decide(M::RoundFinish, &finish).await.unwrap()["state"],
        "closed"
    );
    let same_id_replay = write_owner_successor(h, req, signed, false).await == *owner;
    assert_eq!(successor_count(h, &round["id"]).await, 2);

    same_id_replay
}
