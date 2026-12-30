//! CL-882: only an Open or closed round can have a successor, and a refusal says why.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::PROJECT;
use crate::opened_files::refusal;
use crate::round_worker::send;
use crate::suggestions::publish;
use checklist_store_admission::ReceiptOutcome;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};

/// A project whose agents may change rounds.
pub(crate) async fn worker() -> Deletions {
    let worker = Deletions::new(SLICE).await;
    let allowed = "UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1";
    let allowed = sqlx::query(allowed).bind(PROJECT);
    allowed.execute(worker.pool()).await.unwrap();
    worker
}

/// A published round with one item.
pub(crate) async fn open_round(worker: &Deletions, title: &str) -> (Value, Value) {
    let (round, item) = draft_round(worker, title).await;
    publish(worker, &round).await;
    (round, item)
}

pub(crate) async fn draft_round(worker: &Deletions, title: &str) -> (Value, Value) {
    let round = json!({"type_id":"fixture-text","title":title});
    let round = worker.h.author(A::RoundCreate, &round).await["id"].clone();
    let item = json!({"round_id":round,"title":"Take",
        "candidates":[{"slots":[{"slot_id":"text","text":"Only"}]}]});
    let item = worker.h.author(A::ItemCreate, &item).await["id"].clone();
    (round, item)
}

/// Close, cancel or archive the round as the agent does.
pub(crate) async fn change(worker: &Deletions, method: A, round: &Value) {
    let read = worker.h.header(round, false).await;
    let mut args = json!({"round_id":round,"expected_revision":read["revision"]});
    if method == A::RoundCancel {
        args["reason"] = json!("Fixture canceled");
    }
    worker.h.author(method, &args).await;
}

/// The agent's exact arguments for a successor of the round as it is now.
pub(crate) async fn arguments(worker: &Deletions, round: &Value, item: &Value) -> Value {
    let read = worker.h.header(round, true).await;
    let manifest = &read["manifest"];
    json!({"source_round_id":round,"expected_revision":read["revision"],
        "observed_context_token":read["observed_context_token"],
        "manifest_id":manifest["id"].as_str().unwrap_or("none"),
        "manifest_digest":manifest["digest"].as_str().unwrap_or(&"0".repeat(64)),
        "title":"Successor","items":[{"item_id":item}]})
}

/// Send the exact arguments with another manifest, once for its ID and once for its digest.
pub(crate) fn other_manifests(exact: &Value) -> [Value; 2] {
    let digest = "0".repeat(64);
    [
        ("manifest_id", "other"),
        ("manifest_digest", digest.as_str()),
    ]
    .map(|(field, other)| {
        let mut args = exact.clone();
        args[field] = json!(other);
        args
    })
}

/// The refusal names the manifest that the exact arguments hold.
pub(crate) fn assert_manifest((code, details): (String, Value), round: &Value, exact: &Value) {
    assert_eq!(code, "MEDIA_MANIFEST_CHANGED", "{details}");
    assert_eq!(&details["round_id"], round);
    assert_eq!(details["current_manifest_id"], exact["manifest_id"]);
    assert_eq!(details["current_manifest_digest"], exact["manifest_digest"]);
    assert!(details["next_step"].is_string(), "{details}");
}

/// Run the command to its end. Its code and details, or `None` when it succeeded.
async fn successor(worker: &Deletions, args: &Value) -> Option<(String, Value)> {
    let receipt = send(
        &worker.h,
        &worker.services.decisions,
        M::RoundSuccessor,
        args,
    )
    .await;
    let ReceiptOutcome::Operation(operation) = receipt.outcome else {
        panic!("a successor is accepted as an operation");
    };
    let (state, code) = worker.finish(operation.id).await;
    if state == "succeeded" {
        return None;
    }
    let details = refusal(worker, operation.id).await;
    Some((code.unwrap(), details.expect("a refusal has details")))
}

async fn rounds(worker: &Deletions) -> i64 {
    let count = "SELECT count(*) FROM checklist.media_records
        WHERE project_id=$1 AND family='media_round'";
    let count = sqlx::query_scalar(count).bind(PROJECT);
    count.fetch_one(worker.pool()).await.unwrap()
}

async fn refuses(worker: &Deletions, round: &Value, item: &Value, state: &str, route: &str) {
    let (args, before) = (arguments(worker, round, item).await, rounds(worker).await);
    let (code, details) = successor(worker, &args).await.expect("a refusal");
    assert_eq!(code, "MEDIA_ROUND_NO_SUCCESSOR", "{state}: {details}");
    assert_eq!(details["state"], state, "{details}");
    assert_eq!(&details["round_id"], round);
    assert_eq!(details["allowed_states"], json!(["open", "closed"]));
    let step = details["next_step"].as_str().unwrap();
    assert!(step.contains(route), "{state}: {step}");
    assert_eq!(rounds(worker).await, before, "{state} wrote a round");
}

#[checklist_test_pg::pg_test]
async fn a_round_that_is_not_open_or_closed_names_its_state_and_the_route() {
    let worker = worker().await;

    let (draft, item) = draft_round(&worker, "Draft").await;
    refuses(&worker, &draft, &item, "draft", "media_round_publish").await;

    let (round, item) = open_round(&worker, "Canceled, then archived").await;
    change(&worker, A::RoundCancel, &round).await;
    refuses(&worker, &round, &item, "canceled", "media_round_create").await;
    change(&worker, A::RoundArchive, &round).await;
    refuses(&worker, &round, &item, "archived", "media_round_create").await;

    let (round, item) = open_round(&worker, "Without a manifest").await;
    let lost = "UPDATE checklist.media_records SET details=details-'manifest_id'
        WHERE project_id=$1 AND id=$2";
    let lost = sqlx::query(lost).bind(PROJECT).bind(round.as_str());
    lost.execute(worker.pool()).await.unwrap();
    refuses(&worker, &round, &item, "open", "media_round_create").await;
}

#[checklist_test_pg::pg_test]
async fn a_changed_manifest_names_the_current_one() {
    let worker = worker().await;
    let (round, item) = open_round(&worker, "Open").await;
    let exact = arguments(&worker, &round, &item).await;
    let before = rounds(&worker).await;
    for args in other_manifests(&exact) {
        let refused = successor(&worker, &args).await.expect("a refusal");
        assert_manifest(refused, &round, &exact);
    }
    assert_eq!(rounds(&worker).await, before);
    assert_eq!(successor(&worker, &exact).await, None);
    assert_eq!(rounds(&worker).await, before + 1);
}
