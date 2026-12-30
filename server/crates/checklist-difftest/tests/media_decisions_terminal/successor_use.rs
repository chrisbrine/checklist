//! CL-889: a successor keeps the candidates of its predecessor, and everyone can use it: the agent
//! and the owner read it, the owner publishes and decides it.

use crate::deletions::Deletions;
use crate::identity_fixture::{OTHER_PROJECT, PROJECT, sign_command};
use crate::only_candidate::refusal;
use crate::round_fixture::{RoundFixture, fault, success};
use crate::round_states::{arguments, command};
use crate::round_worker::send;
use crate::successor_state::{self, worker};
use crate::suggestions::{publish, read};
use checklist_store_admission::ReceiptOutcome;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};
use uuid::Uuid;

fn takes(texts: &[&str]) -> Value {
    let take = |text: &&str| json!({"slots":[{"slot_id":"text","text":text}]});
    texts.iter().map(take).collect()
}

/// A published round with one item of these takes.
pub(crate) async fn published(worker: &Deletions, texts: &[&str]) -> (Value, Value) {
    let round = json!({"type_id":"fixture-text","title":"First round"});
    let round = worker.h.author(A::RoundCreate, &round).await["id"].clone();
    let item = json!({"round_id":round,"title":"Take","candidates":takes(texts)});
    let item = worker.h.author(A::ItemCreate, &item).await["id"].clone();
    publish(worker, &round).await;
    (round, item)
}

/// The agent creates the successor. The new round and its item.
pub(crate) async fn succeed(
    worker: &Deletions,
    (round, item): (&Value, &Value),
    carry: Option<&Value>,
) -> (Value, Value) {
    let mut args = successor_state::arguments(worker, round, item).await;
    if let Some(decision) = carry {
        args["items"][0]["carry_decision_id"] = decision.clone();
    }
    let decisions = &worker.services.decisions;
    let receipt = send(&worker.h, decisions, M::RoundSuccessor, &args).await;
    let ReceiptOutcome::Operation(operation) = receipt.outcome else {
        panic!("a successor is accepted as an operation");
    };
    let ended = worker.finish(operation.id).await;
    assert_eq!(ended, ("succeeded".into(), None));
    let made = "SELECT c.result::jsonb FROM checklist.operations o JOIN checklist.commands c
        ON (c.principal,c.command_id)=(o.principal,o.command_id) WHERE o.id=$1";
    let made = sqlx::query_scalar(made).bind(operation.id);
    let made: Value = made.fetch_one(worker.pool()).await.unwrap();
    let carried = &made["successor"]["items"][0];
    assert_eq!(carried["carried"], carry.is_some(), "{made}");
    (made["id"].clone(), carried["item_id"].clone())
}

pub(crate) async fn decide(h: &RoundFixture, round: &Value, item: &Value) -> Value {
    let args = arguments(h, M::Decide, round, item).await;
    let decided = success(command(h, M::Decide, &args).await).unwrap();
    decided["decisions"][0]["id"].clone()
}

pub(crate) async fn finish(h: &RoundFixture, round: &Value, item: &Value) {
    let mut args = arguments(h, M::Decide, round, item).await;
    let fields = args.as_object_mut().unwrap();
    fields.retain(|field, _| field != "items" && field != "disposition");
    let closed = success(command(h, M::RoundFinish, &args).await).unwrap();
    assert_eq!(closed["state"], "closed");
}

/// The takes as the owner reads them, after the agent has read the same ones.
async fn shown(h: &RoundFixture, round: &Value, item: &Value) -> Vec<String> {
    let seen = read(h, round, item).await;
    let agent = h.header(round, true).await;
    let row = &agent["items"][0];
    assert_eq!(&row["item_id"], item);
    let target = [&seen["target"], &seen["draft_target"]];
    let target = target.into_iter().find(|target| target.is_object());
    assert_eq!(row["candidate_ids"], target.unwrap()["candidate_ids"]);
    let candidates = seen["candidates"].as_array().unwrap();
    let text = |take: &Value| take["slots"][0]["text"].as_str().unwrap().to_owned();
    let mut texts: Vec<String> = candidates.iter().map(text).collect();
    texts.sort();
    texts
}

/// From the successor to a finished round, with a decision that was carried or not.
async fn use_successor(worker: &Deletions, first: (&Value, &Value), carry: Option<&Value>) {
    let h = &worker.h;
    let (round, item) = succeed(worker, first, carry).await;
    let all = ["Left", "Middle", "Right"];
    assert_eq!(shown(h, &round, &item).await, all);
    publish(worker, &round).await;
    assert_eq!(shown(h, &round, &item).await, all);
    let carried = read(h, &round, &item).await["disposition"].clone();
    let expected = if carry.is_some() {
        "accepted"
    } else {
        "pending"
    };
    assert_eq!(carried, expected);
    decide(h, &round, &item).await;
    assert_eq!(read(h, &round, &item).await["disposition"], "accepted");
    finish(h, &round, &item).await;
}

#[checklist_test_pg::pg_test]
async fn a_successor_is_read_published_decided_and_finished() {
    let worker = worker().await;
    let h = &worker.h;
    let (round, item) = published(&worker, &["Left", "Middle", "Right"]).await;
    use_successor(&worker, (&round, &item), None).await;
    let decision = decide(h, &round, &item).await;
    use_successor(&worker, (&round, &item), Some(&decision)).await;
    finish(h, &round, &item).await;
    use_successor(&worker, (&round, &item), None).await;
    use_successor(&worker, (&round, &item), Some(&decision)).await;
}

/// CL-883: a refusal on a closed round names the successor, and this step leads to a usable round.
/// A Draft with a carried decision asks to publish it before the decision can be withdrawn.
#[checklist_test_pg::pg_test]
async fn the_steps_of_the_refusals_lead_to_a_usable_round() {
    let worker = worker().await;
    let h = &worker.h;
    let (round, item) = published(&worker, &["Left", "Middle", "Right"]).await;
    let decision = decide(h, &round, &item).await;
    finish(h, &round, &item).await;
    let again = arguments(h, M::Decide, &round, &item).await;
    let (_, details) = refusal(command(h, M::Decide, &again).await);
    let step = details["next_step"].as_str().unwrap();
    assert!(step.contains("media_round_successor"), "{step}");
    use_successor(&worker, (&round, &item), None).await;

    let (draft, copy) = succeed(&worker, (&round, &item), Some(&decision)).await;
    let early = withdrawal(h, &draft, &copy).await;
    let (code, details) = refusal(command(h, M::Withdraw, &early).await);
    assert_eq!(code, "MEDIA_ROUND_CLOSED");
    let step = details["next_step"].as_str().unwrap();
    assert!(step.contains("media_round_publish"), "{step}");
    publish(&worker, &draft).await;
    let now = withdrawal(h, &draft, &copy).await;
    success(command(h, M::Withdraw, &now).await).unwrap();
    assert_eq!(read(h, &draft, &copy).await["disposition"], "pending");
}

async fn withdrawal(h: &RoundFixture, round: &Value, item: &Value) -> Value {
    let mut args = arguments(h, M::Decide, round, item).await;
    args.as_object_mut().unwrap().remove("disposition");
    let last = read(h, round, item).await["last_decision_id"].clone();
    let revision = args["items"][0]["expected_revision"].clone();
    args["items"] = json!([{"item_id":item,"expected_revision":revision,"decision_id":last}]);
    args
}

/// The owner's edit of an item. Its code when it is refused.
pub(crate) async fn update(h: &RoundFixture, item: &Value, change: Value) -> Result<Value, String> {
    let mut args = json!({"item_id":item["id"],"expected_revision":item["revision"]});
    let more = change.as_object().unwrap().clone();
    args.as_object_mut().unwrap().extend(more);
    let method = A::ItemUpdate;
    let signed = sign_command(&h.fixture, method.name(), Some(PROJECT), &args).await;
    let (service, access) = (&h.fixture.service, &h.fixture.owner.access_token);
    let receipt = service.write_media(access, method, PROJECT, &args, signed.mutation());
    success(receipt.await.map_err(fault)?)
}

/// The owner keeps a borrowed take in the second round and adds one. The third round then shows
/// takes of both earlier rounds.
#[checklist_test_pg::pg_test]
async fn a_successor_of_a_successor_shows_the_takes_of_each_round() {
    let worker = worker().await;
    let h = &worker.h;
    let (first, first_item) = published(&worker, &["First", "Dropped"]).await;
    let (second, item) = succeed(&worker, (&first, &first_item), None).await;
    let seen = read(h, &second, &item).await;
    let takes_seen = seen["candidates"].as_array().unwrap();
    let kept = takes_seen.iter().find(|c| c["slots"][0]["text"] == "First");
    let kept = json!({"candidate_id":kept.unwrap()["id"]});
    let new = takes(&["Second"])[0].clone();
    update(h, &seen, json!({"candidates":[kept,new]}))
        .await
        .unwrap();
    assert_eq!(shown(h, &second, &item).await, ["First", "Second"]);
    publish(&worker, &second).await;

    let (third, item) = succeed(&worker, (&second, &item), None).await;
    let retitled = read(h, &third, &item).await;
    update(h, &retitled, json!({"title":"Third"}))
        .await
        .unwrap();
    assert_eq!(shown(h, &third, &item).await, ["First", "Second"]);
    publish(&worker, &third).await;
    decide(h, &third, &item).await;
    finish(h, &third, &item).await;
    assert_eq!(shown(h, &first, &first_item).await, ["Dropped", "First"]);
}

/// Change kept evidence, which the store itself never does.
pub(crate) async fn rewrite(worker: &Deletions, id: &Value, details: &str, value: Value) {
    let mut db = worker.pool().begin().await.unwrap();
    let guard = |word: &str| {
        format!("ALTER TABLE checklist.media_records {word} TRIGGER keep_media_evidence")
    };
    let change = format!(
        "UPDATE checklist.media_records SET details={details} WHERE project_id=$1 AND id=$2"
    );
    let off = sqlx::AssertSqlSafe(guard("DISABLE"));
    sqlx::query(off).execute(&mut *db).await.unwrap();
    let change = sqlx::query(sqlx::AssertSqlSafe(change)).bind(PROJECT);
    let changed = change.bind(id.as_str()).bind(value).execute(&mut *db).await;
    assert_eq!(changed.unwrap().rows_affected(), 1);
    let on = sqlx::AssertSqlSafe(guard("ENABLE"));
    sqlx::query(on).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}

/// Reading stays limited to the takes that the predecessor has shown.
#[checklist_test_pg::pg_test]
async fn a_foreign_take_is_refused() {
    let worker = worker().await;
    let h = &worker.h;
    let (first, item) = published(&worker, &["Shown"]).await;
    let (other, other_item) = published(&worker, &["Foreign"]).await;
    let foreign = &read(h, &other, &other_item).await["candidates"][0]["id"].clone();
    let (second, item) = succeed(&worker, (&first, &item), None).await;
    let seen = read(h, &second, &item).await;
    let chosen = json!({"candidates":[{"candidate_id":foreign}]});
    assert_eq!(update(h, &seen, chosen).await.unwrap_err(), "FORBIDDEN");

    let elsewhere = Uuid::new_v4().to_string();
    let copy = "INSERT INTO checklist.media_records(id,project_id,revision,family,details)
        VALUES($1,$2,1,'media_candidate','{\"slots\":[],\"created_at\":\"2026-12-25T00:00:00Z\"}')";
    let copy = sqlx::query(copy).bind(&elsewhere).bind(OTHER_PROJECT);
    copy.execute(worker.pool()).await.unwrap();
    for id in [foreign.as_str().unwrap(), &elsewhere] {
        let forged = "jsonb_set(details,'{candidate_ids}',$3::jsonb)";
        rewrite(&worker, &seen["draft_target_id"], forged, json!([id])).await;
        let args = json!({"round_id":second,"item_id":item});
        let (service, access) = (&h.fixture.service, &h.fixture.owner.access_token);
        let refused = service.read_media(access, A::ItemGet, PROJECT, &args).await;
        assert_eq!(fault(refused.err().expect("a refusal")), "NOT_FOUND");
    }
}

async fn assert_item_not_found(h: &RoundFixture, round: &Value, item: &Value) {
    let args = json!({"round_id":round,"item_id":item});
    let (service, access) = (&h.fixture.service, &h.fixture.owner.access_token);
    let refused = service.read_media(access, A::ItemGet, PROJECT, &args).await;
    assert_eq!(fault(refused.err().expect("a refusal")), "NOT_FOUND");
}

async fn trigger(db: &mut sqlx::PgConnection, word: &str) {
    let guard = format!("ALTER TABLE checklist.media_records {word} TRIGGER keep_media_evidence");
    sqlx::query(sqlx::AssertSqlSafe(guard))
        .execute(&mut *db)
        .await
        .unwrap();
}

async fn rewrite_round(worker: &Deletions, id: &Value, round: &Value) {
    let mut db = worker.pool().begin().await.unwrap();
    trigger(&mut db, "DISABLE").await;
    let sql = "UPDATE checklist.media_records
        SET round_id=$3, details=jsonb_set(details,'{round_id}',to_jsonb($3::text))
        WHERE project_id=$1 AND id=$2";
    let changed = sqlx::query(sql)
        .bind(PROJECT)
        .bind(id.as_str())
        .bind(round.as_str())
        .execute(&mut *db)
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    trigger(&mut db, "ENABLE").await;
    db.commit().await.unwrap();
}

async fn check_forged_round(
    worker: &Deletions,
    rounds: (&Value, &Value),
    items: (&Value, &Value),
    record: &Value,
    swap: (bool, bool),
) {
    let (first, second) = rounds;
    let (forge_to_first, check_first) = swap;
    let (forged, original) = if forge_to_first {
        (first, second)
    } else {
        (second, first)
    };
    rewrite_round(worker, record, forged).await;
    if check_first {
        assert_item_not_found(&worker.h, first, items.0).await;
    }
    assert_item_not_found(&worker.h, second, items.1).await;
    rewrite_round(worker, record, original).await;
}

/// Forged round_id mismatches on a target, candidate, or predecessor kept target are refused.
#[checklist_test_pg::pg_test]
async fn forged_round_id_in_target_or_candidate_is_refused() {
    let worker = worker().await;
    let h = &worker.h;
    let (first, first_item) = published(&worker, &["Take"]).await;
    let (second, second_item) = succeed(&worker, (&first, &first_item), None).await;
    let first_seen = read(h, &first, &first_item).await;
    let second_seen = read(h, &second, &second_item).await;
    let (rounds, items) = ((&first, &second), (&first_item, &second_item));

    let draft = &second_seen["draft_target_id"];
    check_forged_round(&worker, rounds, items, draft, (true, false)).await;
    let kept = &first_seen["target"]["id"];
    check_forged_round(&worker, rounds, items, kept, (false, false)).await;
    let take = &first_seen["candidates"][0]["id"];
    check_forged_round(&worker, rounds, items, take, (false, true)).await;
    assert_eq!(shown(h, &second, &second_item).await, ["Take"]);
}
