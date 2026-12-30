//! CL-827: an accepted suggestion for an item with one candidate needs no winner, and a refusal
//! names the wrong field. The owner's decision always names its winner.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::{PROJECT, sign_command};
use crate::round_fixture::{RoundFixture, fault, success};
use crate::round_worker::send;
use crate::suggestions::{decisions, publish, read};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn an_accepted_suggestion_for_an_only_candidate_needs_no_winner() {
    let worker = Deletions::new(SLICE).await;
    let h = &worker.h;
    let round = json!({"type_id":"fixture-text","title":"Suggested takes"});
    let round = &h.author(A::RoundCreate, &round).await["id"];
    let one = item(h, round, &["Only"]).await;
    let two = item(h, round, &["First", "Second"]).await;

    let suggested = success(suggest(h, round, &one, None).await).unwrap();
    let suggestion = &suggested["decisions"][0];
    assert_eq!(suggestion["disposition"], "accepted");
    assert_eq!(suggestion["winner_id"], one["candidate_ids"][0]);

    let details = json!({"field":"winner_id","reason":"required","item_id":two["item_id"],
        "candidate_ids":two["candidate_ids"]});
    let unnamed = suggest(h, round, &two, None).await;
    assert_eq!(refusal(unnamed), ("INVALID_INPUT".into(), details));
    let second = &two["candidate_ids"][1];
    let suggested = success(suggest(h, round, &two, Some(second)).await).unwrap();
    assert_eq!(&suggested["decisions"][0]["winner_id"], second);

    publish(&worker, round).await;
    let item = read(h, round, &one["item_id"]).await;
    let refused = decide(h, round, &item, None).await;
    assert_eq!(refused.unwrap_err(), "INVALID_INPUT");
    let only = &item["target"]["candidate_ids"][0];
    let decided = decide(h, round, &item, Some(only)).await.unwrap();
    assert_eq!(&decided["decisions"][0]["winner_id"], only);
}

/// Add an item with these takes, and give its row in the round that the agent reads.
async fn item(h: &RoundFixture, round: &Value, takes: &[&str]) -> Value {
    let take = |text: &&str| json!({"slots":[{"slot_id":"text","text":text}]});
    let candidates: Vec<Value> = takes.iter().map(take).collect();
    let args = json!({"round_id":round,"title":"Take","candidates":candidates});
    let id = &h.author(A::ItemCreate, &args).await["id"];
    let read = h.header(round, true).await;
    let rows = read["items"].as_array().unwrap();
    rows.iter()
        .find(|row| row["item_id"] == *id)
        .unwrap()
        .clone()
}

async fn suggest(h: &RoundFixture, round: &Value, item: &Value, winner: Option<&Value>) -> Receipt {
    let read = h.header(round, true).await;
    let mut entry = json!({"item_id":item["item_id"],"expected_revision":item["expected_revision"],
        "target_id":item["target_id"],"review_basis_signature":item["review_basis_signature"]});
    if let Some(winner) = winner {
        entry["winner_id"] = winner.clone();
    }
    let args = json!({"round_id":round,"expected_revision":read["revision"],
        "observed_context_token":read["observed_context_token"],
        "disposition":"accepted","items":[entry]});
    send(h, &decisions(h), M::Suggest, &args).await
}

pub(crate) fn refusal(receipt: Receipt) -> (String, Value) {
    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    }) = receipt.outcome
    else {
        panic!("a refusal with details");
    };
    (code, details)
}

async fn decide(
    h: &RoundFixture,
    round: &Value,
    item: &Value,
    winner: Option<&Value>,
) -> Result<Value, String> {
    let (header, target) = (h.header(round, false).await, &item["target"]);
    let mut entry = json!({"item_id":item["id"],"expected_revision":item["revision"],
        "target_id":target["id"],"review_basis_signature":target["review_basis_signature"]});
    if let Some(winner) = winner {
        entry["winner_id"] = winner.clone();
    }
    let args = json!({"round_id":round,"expected_revision":header["revision"],
        "observed_context_token":header["observed_context_token"],
        "manifest_id":header["manifest"]["id"],"manifest_digest":header["manifest"]["digest"],
        "disposition":"accepted","items":[entry]});
    let signed = sign_command(&h.fixture, M::Decide.name(), Some(PROJECT), &args).await;
    let (access, decisions) = (&h.fixture.owner.access_token, decisions(h));
    let receipt = decisions.write(access, M::Decide, PROJECT, &args, signed.mutation());
    success(receipt.await.map_err(fault)?)
}
