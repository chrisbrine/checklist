//! CL-883: a decision, a suggestion or a group decision on a round that is not Open names the
//! state and the step that works. A changed manifest names the current one.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::{PROJECT, command_digest, sign_command};
use crate::only_candidate::refusal;
use crate::round_fixture::{RoundFixture, fault, success};
use crate::round_worker::send;
use crate::successor_state::{assert_manifest, change, draft_round, open_round, other_manifests};
use crate::suggestions::{decisions, read};
use checklist_store_admission::Receipt;
use checklist_store_identity::owner::OwnerHeaders;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use uuid::Uuid;

const COMMANDS: [M; 4] = [M::Decide, M::AdoptSuggestion, M::BulkPrepare, M::Suggest];

/// The exact arguments of the command for the round and its item as they are now.
async fn arguments(h: &RoundFixture, method: M, round: &Value, item: &Value) -> Value {
    let header = h.header(round, method == M::Suggest).await;
    let item = read(h, round, item).await;
    let target = [&item["target"], &item["draft_target"]];
    let target = target.into_iter().find(|target| target.is_object());
    let target = target.expect("a target");
    let manifest = &header["manifest"];
    let mut entry = json!({"item_id":item["id"],"expected_revision":item["revision"],
        "target_id":target["id"],"review_basis_signature":target["review_basis_signature"]});
    let mut args = json!({"round_id":round,"expected_revision":header["revision"],
        "observed_context_token":header["observed_context_token"],
        "manifest_id":manifest["id"].as_str().unwrap_or("none"),
        "manifest_digest":manifest["digest"].as_str().unwrap_or(&"0".repeat(64))});
    if method == M::AdoptSuggestion {
        args["suggestion_id"] = json!(Uuid::new_v4());
    } else {
        args["disposition"] = json!("accepted");
        entry["winner_id"] = target["candidate_ids"][0].clone();
    }
    args["items"] = json!([entry]);
    args
}

/// Send the command as the agent when it suggests, and as the owner otherwise.
async fn command(h: &RoundFixture, method: M, args: &Value) -> Receipt {
    let decisions = decisions(h);
    if method == M::Suggest {
        return send(h, &decisions, method, args).await;
    }
    let signed = sign_command(&h.fixture, method.name(), Some(PROJECT), args).await;
    let access = &h.fixture.owner.access_token;
    let receipt = decisions.write(access, method, PROJECT, args, signed.mutation());
    receipt.await.map_err(fault).unwrap()
}

/// Send one prepared chunk under the command ID that its operation reserved.
async fn apply_chunk(h: &RoundFixture, id: &str, args: &Value) -> Receipt {
    let (fixture, method) = (&h.fixture, M::BulkApply);
    let (access, command) = (&fixture.owner.access_token, id.parse::<Uuid>().unwrap());
    let digest = command_digest(method.name(), Some(PROJECT), args);
    let service = &fixture.service;
    let challenge = service.owner_challenge(access, method.name(), Some(PROJECT), command, digest);
    let envelope = challenge.await.unwrap().envelope;
    let headers = OwnerHeaders {
        device_id: fixture.owner.issuer_id.clone(),
        challenge_id: envelope.challenge_id,
        signature: fixture.owner_key.sign(&envelope),
    };
    let mutation = Mutation {
        command_id: id,
        admission: None,
        signature: Some(&headers),
    };
    let decisions = decisions(h);
    let receipt = decisions.write(access, method, PROJECT, args, mutation);
    receipt.await.map_err(fault).unwrap()
}

/// Everything that a media command can write: records and their revisions.
async fn written(h: &RoundFixture) -> (i64, i64) {
    let sum = "SELECT count(*),coalesce(sum(revision),0)::bigint FROM checklist.media_records
        WHERE project_id=$1";
    let sum = sqlx::query_as(sum).bind(PROJECT);
    sum.fetch_one(&h.fixture.pool).await.unwrap()
}

async fn refuses(h: &RoundFixture, round: &Value, item: &Value, state: &str, route: &str) {
    // The agent may suggest on a Draft, which has no manifest.
    let refused = |method: &M| state != "draft" || *method != M::Suggest;
    for method in COMMANDS.into_iter().filter(refused) {
        let name = method.name();
        let (args, before) = (arguments(h, method, round, item).await, written(h).await);
        let (code, details) = refusal(command(h, method, &args).await);
        assert_eq!(code, "MEDIA_ROUND_CLOSED", "{name} {state}: {details}");
        assert_eq!(details["state"], state, "{name}: {details}");
        assert_eq!(&details["round_id"], round);
        assert_eq!(details["allowed_states"], json!(["open"]));
        let step = details["next_step"].as_str().unwrap();
        assert!(step.contains(route), "{name} {state}: {step}");
        assert_eq!(written(h).await, before, "{name} {state} wrote");
    }
}

#[tokio::test]
async fn each_command_on_a_round_that_is_not_open_names_the_state_and_the_step() {
    let worker = Deletions::new(SLICE).await;
    let h = &worker.h;
    let (draft, item) = draft_round(&worker, "Draft").await;
    refuses(h, &draft, &item, "draft", "media_round_publish").await;

    let (round, item) = open_round(&worker, "Canceled, then archived").await;
    change(&worker, A::RoundCancel, &round).await;
    refuses(h, &round, &item, "canceled", "media_round_create").await;
    change(&worker, A::RoundArchive, &round).await;
    refuses(h, &round, &item, "archived", "media_round_create").await;

    let (round, item) = open_round(&worker, "Closed").await;
    let decide = arguments(h, M::Decide, &round, &item).await;
    success(command(h, M::Decide, &decide).await).unwrap();
    let mut finish = arguments(h, M::Decide, &round, &item).await;
    let fields = finish.as_object_mut().unwrap();
    fields.retain(|field, _| field != "items" && field != "disposition");
    success(command(h, M::RoundFinish, &finish).await).unwrap();
    refuses(h, &round, &item, "closed", "media_round_successor").await;
}

async fn refuses_other_manifests(h: &RoundFixture, method: M, round: &Value, item: &Value) {
    let exact = arguments(h, method, round, item).await;
    let before = written(h).await;
    for args in other_manifests(&exact) {
        let refused = refusal(command(h, method, &args).await);
        assert_manifest(refused, round, &exact);
    }
    assert_eq!(written(h).await, before, "{}", method.name());
}

#[tokio::test]
async fn a_changed_manifest_names_the_current_one_for_each_command() {
    let worker = Deletions::new(SLICE).await;
    let (round, item) = open_round(&worker, "Open").await;
    for method in COMMANDS {
        refuses_other_manifests(&worker.h, method, &round, &item).await;
    }
}

/// The owner prepares a group decision and the round ends before it is sent. The group stays
/// failed, so the owner can retry it, and is not left as unsent.
#[tokio::test]
async fn a_group_decision_that_meets_an_ended_round_is_recorded_as_failed() {
    let worker = Deletions::new(SLICE).await;
    let h = &worker.h;
    let (round, item) = open_round(&worker, "Ends before the group is sent").await;
    let args = arguments(h, M::BulkPrepare, &round, &item).await;
    let operation = success(command(h, M::BulkPrepare, &args).await).unwrap();
    // A command also changes the revision, which is refused first. Only the state counts here.
    let ended = "UPDATE checklist.media_records
        SET state='canceled',details=details || '{\"state\":\"canceled\"}'::jsonb
        WHERE project_id=$1 AND id=$2";
    let ended = sqlx::query(ended).bind(PROJECT).bind(round.as_str());
    ended.execute(&h.fixture.pool).await.unwrap();
    let chunk = &operation["chunks"][0];
    let apply = json!({"operation_id":operation["id"],"chunk_id":chunk["id"]});
    let sent = apply_chunk(h, chunk["command_id"].as_str().unwrap(), &apply).await;
    let sent = success(sent).unwrap();
    assert_eq!(sent["chunk"]["state"], "failed", "{sent}");
    assert_eq!(sent["chunk"]["error"]["code"], "MEDIA_ROUND_CLOSED");
    assert_eq!(sent["chunk"]["failed_item_ids"], json!([item]));
}
