//! CL-826: the answer that an agent suggests while it prepares a Draft round.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::{PROJECT, RECOVERY_TEST_KEY, sign_command};
use crate::round_fixture::{RoundFixture, fault, success};
use checklist_domain::identity::Audience;
use checklist_store_admission::{Receipt, ReceiptOutcome};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use checklist_store_media_intake::Method as P;
use checklist_store_runtime::identity::Mutation;
use checklist_store_runtime::{media_decisions::MediaDecisions, media_intake::MediaIntake};
use serde_json::{Value, json};

const SUGGESTED: [(&str, &str); 3] = [
    ("accepted", "The loop is clean."),
    ("changes_requested", "The arms jump at the start."),
    ("needs_look", "The hands may stop too high."),
];

/// After the publication each suggestion is still current and has decided nothing, and the owner
/// adopts exactly it. One for an item that changed before the publication is out of date.
#[tokio::test]
async fn a_draft_suggestion_is_adoptable_after_publication() {
    let worker = Deletions::new(SLICE).await;
    let h = &worker.h;
    let decisions = decisions(h);
    let round = json!({"type_id":"fixture-text","title":"Suggested answers"});
    let round = &h.author(A::RoundCreate, &round).await["id"];
    let mut suggestions = Vec::new();
    for (disposition, note) in SUGGESTED {
        let item = item(h, round, disposition).await;
        suggestions.push(suggest(h, &decisions, round, &item["id"], disposition, note).await);
    }
    let changed = item(h, round, "changed").await;
    let id = &changed["id"];
    let outdated = suggest(h, &decisions, round, id, "accepted", "The old take.").await;
    let change = json!({"item_id":id,"expected_revision":changed["revision"],
        "candidates":candidates("another take")});
    h.author(A::ItemUpdate, &change).await;
    publish(&worker, round).await;

    for (suggestion, (disposition, note)) in suggestions.iter().zip(SUGGESTED) {
        let item = read(h, round, &suggestion["item_id"]).await;
        let draft = &item["target"]["published_from_target_id"];
        assert_eq!(draft, &suggestion["target_id"]);
        assert_eq!(item["disposition"], "pending");
        let current = item["agent_suggestions"].as_array().unwrap();
        assert_eq!(current.len(), 1, "{item}");
        assert_eq!(current[0]["id"], suggestion["id"]);
        let decided = adopt(h, &decisions, round, &item, suggestion).await;
        let decision = &decided.unwrap()["decisions"][0];
        assert_eq!(decision["disposition"], disposition);
        assert_eq!(decision["note"], note);
        assert_eq!(decision["adopted_suggestion_id"], suggestion["id"]);
    }
    let item = read(h, round, id).await;
    assert_eq!(item["agent_suggestions"], json!([]));
    let refused = adopt(h, &decisions, round, &item, &outdated).await;
    assert_eq!(refused.unwrap_err(), "MEDIA_BASIS_CHANGED");
}

pub(crate) fn decisions(h: &RoundFixture) -> MediaDecisions {
    let (store, identity) = (h.fixture.store.clone(), h.fixture.service.clone());
    MediaDecisions::new(store, identity, RECOVERY_TEST_KEY, 1)
}

fn candidates(text: &str) -> Value {
    json!([{"slots":[{"slot_id":"text","text":text}]}])
}

async fn item(h: &RoundFixture, round: &Value, title: &str) -> Value {
    let args = json!({"round_id":round,"title":title,"candidates":candidates(title)});
    h.author(A::ItemCreate, &args).await
}

pub(crate) async fn read(h: &RoundFixture, round: &Value, item: &Value) -> Value {
    let (service, args) = (&h.fixture.service, json!({"round_id":round,"item_id":item}));
    let access = &h.fixture.owner.access_token;
    let item = service.read_media(access, A::ItemGet, PROJECT, &args).await;
    item.map_err(fault).unwrap().data
}

/// The agent reads the Draft item as it reads any round, and suggests for exactly that item.
async fn suggest(
    h: &RoundFixture,
    decisions: &MediaDecisions,
    round: &Value,
    item: &Value,
    disposition: &str,
    note: &str,
) -> Value {
    let read = h.header(round, true).await;
    let rows = read["items"].as_array().unwrap();
    let row = rows.iter().find(|row| row["item_id"] == *item).unwrap();
    let mut entry = json!({"item_id":item,"expected_revision":row["expected_revision"],
        "target_id":row["target_id"],"review_basis_signature":row["review_basis_signature"]});
    if disposition == "accepted" {
        entry["winner_id"] = row["candidate_ids"][0].clone();
    }
    let args = json!({"round_id":round,"expected_revision":read["revision"],
        "observed_context_token":read["observed_context_token"],
        "disposition":disposition,"note":note,"items":[entry]});
    let done = success(send_suggestion(h, decisions, &args).await).unwrap();
    assert_eq!(done["decisions"][0]["target_phase"], "draft");
    done["decisions"][0].clone()
}

pub(crate) async fn send_suggestion(
    h: &RoundFixture,
    decisions: &MediaDecisions,
    args: &Value,
) -> Receipt {
    let access = &h.worker.access_token;
    let admission = h.fixture.service.mint(access, Audience::Agent).await;
    let admission = admission.unwrap();
    let mutation = Mutation {
        command_id: &admission.command_id.to_string(),
        admission: Some(admission.proof()),
        signature: None,
    };
    let receipt = decisions.write(access, M::Suggest, PROJECT, args, mutation);
    receipt.await.map_err(fault).unwrap()
}

pub(crate) async fn publish(worker: &Deletions, round: &Value) {
    let fixture = &worker.h.fixture;
    let (store, identity) = (fixture.store.clone(), fixture.service.clone());
    let intake = MediaIntake::new(identity, store, RECOVERY_TEST_KEY, 1, None);
    let (access, args) = (&fixture.owner.access_token, json!({"round_id":round}));
    let ready = intake.read(access, P::PublicationPreview, PROJECT, &args);
    let ready = ready.await.map_err(fault).unwrap().data;
    let args = json!({"round_id":round,"expected_revision":ready["round"]["revision"],
        "observed_context_token":ready["round"]["observed_context_token"],
        "selection":ready["selection"]});
    let signed = sign_command(fixture, P::Publish.name(), Some(PROJECT), &args).await;
    let receipt = intake.write(access, P::Publish, PROJECT, &args, signed.mutation());
    let ReceiptOutcome::Operation(operation) = receipt.await.map_err(fault).unwrap().outcome else {
        panic!("a publication is accepted as an operation");
    };
    let ended = worker.finish(operation.id).await;
    assert_eq!(ended, ("succeeded".into(), None));
}

async fn adopt(
    h: &RoundFixture,
    decisions: &MediaDecisions,
    round: &Value,
    item: &Value,
    suggestion: &Value,
) -> Result<Value, String> {
    let (header, target) = (h.header(round, false).await, &item["target"]);
    let args = json!({"round_id":round,"expected_revision":header["revision"],
        "observed_context_token":header["observed_context_token"],
        "manifest_id":header["manifest"]["id"],"manifest_digest":header["manifest"]["digest"],
        "suggestion_id":suggestion["id"],
        "items":[{"item_id":item["id"],"expected_revision":item["revision"],"target_id":target["id"],
            "review_basis_signature":target["review_basis_signature"]}]});
    let method = M::AdoptSuggestion;
    let signed = sign_command(&h.fixture, method.name(), Some(PROJECT), &args).await;
    let access = &h.fixture.owner.access_token;
    let receipt = decisions.write(access, method, PROJECT, &args, signed.mutation());
    success(receipt.await.map_err(fault)?)
}
