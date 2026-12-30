//! CL-883: the step that each media command names in each state of its round, or none when nothing
//! is left to do. An unwanted step would make an agent create an unwanted round.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::{PROJECT, RECOVERY_TEST_KEY, sign_command};
use crate::opened_files;
use crate::round_fixture::{RoundFixture, fault, success};
use crate::round_states::{arguments, command, written};
use crate::successor_state::{change, draft_round, open_round};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::{Fault, Method as M};
use checklist_store_media_intake::Method as P;
use checklist_store_runtime::media_intake::MediaIntake;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
enum Call {
    Decision(M),
    Author(A),
    Intake(P),
}

#[derive(Clone, Copy)]
enum Step {
    /// The command works in this state.
    Works,
    Nothing,
    Names(&'static str),
}

use Step::{Names, Nothing, Works};

const PUBLISH: Step = Names("Publish this Draft with media_round_publish.");
const SUCCESSOR: Step =
    Names("To go on with these items, create a Draft successor with media_round_successor.");
const NEW_ROUND: Step = Names(
    "To go on with these items, create a new round with media_round_create and add its files with media intake.",
);
const TICKET: Step =
    Names("If the change is still needed, create an ordinary ticket with task_create.");
const REPORT: Step =
    Names("Read the decisions with media_decision_list and report them in an ordinary note.");

const EPIC: &str = "round-steps-epic";
const STATES: [&str; 4] = ["draft", "closed", "canceled", "archived"];

/// The step of each command on a Draft, a closed, a canceled and an archived round.
const STEPS: [(Call, [Step; 4]); 19] = [
    (
        Call::Decision(M::Decide),
        [PUBLISH, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Decision(M::AdoptSuggestion),
        [PUBLISH, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Decision(M::BulkPrepare),
        [PUBLISH, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Decision(M::Suggest),
        [Works, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Decision(M::Withdraw),
        [PUBLISH, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Decision(M::DismissSuggestion),
        [Works, Nothing, Nothing, Nothing],
    ),
    (
        Call::Decision(M::ReworkPreview),
        [PUBLISH, TICKET, TICKET, TICKET],
    ),
    (
        Call::Decision(M::ReworkCreate),
        [PUBLISH, TICKET, TICKET, TICKET],
    ),
    (
        Call::Decision(M::FollowUp),
        [PUBLISH, Nothing, Nothing, Nothing],
    ),
    (
        Call::Decision(M::RoundFinish),
        [PUBLISH, Nothing, Nothing, Nothing],
    ),
    (
        Call::Decision(M::RoundSendResult),
        [Works, REPORT, REPORT, REPORT],
    ),
    (
        Call::Author(A::RoundCancel),
        [Works, Nothing, Nothing, Nothing],
    ),
    (
        Call::Author(A::RoundLinkTask),
        [Works, Nothing, Nothing, Nothing],
    ),
    (
        Call::Author(A::ItemLinkTask),
        [Works, Nothing, Nothing, Nothing],
    ),
    (
        Call::Author(A::ItemCreate),
        [Works, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Author(A::ItemUpdate),
        [Works, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Intake(P::Preview),
        [Works, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    (
        Call::Intake(P::Publish),
        [Works, SUCCESSOR, NEW_ROUND, NEW_ROUND],
    ),
    // The successor of a closed round is allowed. `successor_state.rs` sends it in each state.
    (
        Call::Decision(M::RoundSuccessor),
        [PUBLISH, Works, NEW_ROUND, NEW_ROUND],
    ),
];

fn allowed(call: Call) -> Value {
    match call {
        Call::Decision(M::RoundSuccessor) => json!(["open", "closed"]),
        Call::Decision(M::Suggest | M::DismissSuggestion | M::RoundSendResult)
        | Call::Author(_)
        | Call::Intake(_) => json!(["draft", "open"]),
        Call::Decision(_) => json!(["open"]),
    }
}

/// The code and details of the refusal, also when the command runs as an operation.
async fn refusal(worker: &Deletions, receipt: Receipt) -> (String, Value) {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Failure {
            code,
            body: Some(ReceiptBody::Inline(details)),
        }) => (code, details),
        ReceiptOutcome::Operation(operation) => {
            let (_, code) = worker.finish(operation.id).await;
            let details = opened_files::refusal(worker, operation.id).await;
            (code.expect("a refusal"), details.expect("details"))
        }
        outcome => panic!("not refused: {outcome:?}"),
    }
}

/// Exact arguments, cut or extended to the fields of the command.
async fn decision(h: &RoundFixture, method: M, round: &Value, item: &Value) -> Value {
    // The context token belongs to the caller.
    let reader = if method.owner() {
        M::Decide
    } else {
        M::Suggest
    };
    let mut args = arguments(h, reader, round, item).await;
    let (revision, any) = (
        args["items"][0]["expected_revision"].clone(),
        Uuid::new_v4(),
    );
    let exact = json!([{"item_id":item,"expected_revision":revision,"decision_id":any}]);
    let kept: &[&str] = match method {
        M::Decide | M::BulkPrepare | M::Suggest => return args,
        M::AdoptSuggestion => return arguments(h, method, round, item).await,
        M::DismissSuggestion | M::ReworkPreview => &["round_id"],
        M::RoundSendResult => &["round_id", "expected_revision"],
        _ => &[
            "round_id",
            "expected_revision",
            "observed_context_token",
            "manifest_id",
            "manifest_digest",
        ],
    };
    args.as_object_mut()
        .unwrap()
        .retain(|field, _| kept.contains(&field.as_str()));
    let more = match method {
        M::Withdraw => json!({"items":exact}),
        M::DismissSuggestion => json!({"suggestion_id":any}),
        M::ReworkPreview => json!({"items":[{"item_id":item}],"epic_id":EPIC}),
        M::ReworkCreate => json!({"items":exact,"epic_id":EPIC,"preview_digest":"0"}),
        M::FollowUp => json!({"items":exact,"reason":"Fixture"}),
        M::RoundSuccessor => {
            args["source_round_id"] = args.as_object_mut().unwrap().remove("round_id").unwrap();
            json!({"title":"Successor","items":[{"item_id":item}]})
        }
        _ => json!({}),
    };
    let more = more.as_object().unwrap().clone();
    args.as_object_mut().unwrap().extend(more);
    args
}

fn authoring(method: A, exact: &Value, item: &Value) -> Value {
    let (round, revision) = (&exact["round_id"], &exact["expected_revision"]);
    let item_revision = &exact["items"][0]["expected_revision"];
    match method {
        A::RoundCancel => json!({"round_id":round,"expected_revision":revision,"reason":"Fixture"}),
        A::RoundLinkTask => json!({"round_id":round,"expected_revision":revision,"task_id":null}),
        A::ItemLinkTask => json!({"round_id":round,"item_id":item,
            "expected_revision":item_revision,"task_id":null}),
        A::ItemCreate => json!({"round_id":round,"title":"Late",
            "candidates":[{"slots":[{"slot_id":"text","text":"Late"}]}]}),
        A::ItemUpdate => json!({"item_id":item,"expected_revision":item_revision,"title":"Late"}),
        method => panic!("no arguments for {method:?}"),
    }
}

async fn send(worker: &Deletions, call: Call, round: &Value, item: &Value) -> (String, Value) {
    let (h, access) = (&worker.h, &worker.h.fixture.owner.access_token);
    let receipt = match call {
        Call::Decision(M::ReworkPreview) => {
            let args = decision(h, M::ReworkPreview, round, item).await;
            let read = &worker.services.decisions;
            let refused = read.read(access, M::ReworkPreview, PROJECT, &args).await;
            let Err(Fault::Rule(code, details)) = refused else {
                panic!("not refused");
            };
            return (code.into(), details);
        }
        Call::Decision(method) => {
            let args = decision(h, method, round, item).await;
            command(h, method, &args).await
        }
        Call::Author(method) => {
            let args = authoring(method, &arguments(h, M::Decide, round, item).await, item);
            let signed = sign_command(&h.fixture, method.name(), Some(PROJECT), &args).await;
            let service = &h.fixture.service;
            let receipt = service.write_media(access, method, PROJECT, &args, signed.mutation());
            receipt.await.map_err(fault).unwrap()
        }
        Call::Intake(method) => {
            let exact = arguments(h, M::Decide, round, item).await;
            let args = if method == P::Publish {
                let entry = &exact["items"][0];
                json!({"round_id":round,"expected_revision":exact["expected_revision"],
                    "observed_context_token":exact["observed_context_token"],
                    "items":[{"item_id":item,"expected_revision":entry["expected_revision"],
                        "target_id":entry["target_id"],
                        "review_basis_signature":entry["review_basis_signature"]}]})
            } else {
                json!({"round_id":round,"text":"Late"})
            };
            let (store, identity) = (h.fixture.store.clone(), h.fixture.service.clone());
            let intake = MediaIntake::new(identity, store, RECOVERY_TEST_KEY, 1, None);
            let signed = sign_command(&h.fixture, method.name(), Some(PROJECT), &args).await;
            let receipt = intake.write(access, method, PROJECT, &args, signed.mutation());
            receipt.await.map_err(fault).unwrap()
        }
    };
    refusal(worker, receipt).await
}

/// Send every command that this state refuses. Give all that differs from the table.
async fn differences(worker: &Deletions, round: &Value, item: &Value, state: &str) -> Vec<String> {
    let column = STATES.iter().position(|name| *name == state).unwrap();
    let mut wrong = Vec::new();
    for (call, steps) in STEPS {
        let step = match steps[column] {
            Works => continue,
            Nothing => Value::Null,
            Names(step) => json!(step),
        };
        let expected_code = match call {
            Call::Decision(M::RoundSuccessor) => "MEDIA_ROUND_NO_SUCCESSOR",
            _ => "MEDIA_ROUND_CLOSED",
        };
        // Only an operation names its round. See `media_round_refusal::details`.
        let runs = matches!(call, Call::Intake(_) | Call::Decision(M::RoundSuccessor));
        let named = if runs { round } else { &Value::Null };
        let before = written(&worker.h).await;
        let (code, details) = send(worker, call, round, item).await;
        let same = code == expected_code
            && details["state"] == state
            && details["round_id"] == *named
            && details["allowed_states"] == allowed(call)
            && details.get("next_step") == Some(&step)
            && written(&worker.h).await == before;
        if !same {
            wrong.push(format!("{call:?} on {state}: {code} {details}"));
        }
    }
    wrong
}

#[checklist_test_pg::pg_test]
async fn each_command_names_the_step_that_is_right_in_each_state() {
    let worker = Deletions::new(SLICE).await;
    let h = &worker.h;
    let epic = "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,$2,'ID-STEPS',1,'Round steps')";
    let epic = sqlx::query(epic).bind(PROJECT).bind(EPIC);
    epic.execute(worker.pool()).await.unwrap();
    let (round, item) = draft_round(&worker, "Draft").await;
    let mut wrong = differences(&worker, &round, &item, "draft").await;

    let (round, item) = open_round(&worker, "Canceled, then archived").await;
    change(&worker, A::RoundCancel, &round).await;
    wrong.extend(differences(&worker, &round, &item, "canceled").await);
    change(&worker, A::RoundArchive, &round).await;
    wrong.extend(differences(&worker, &round, &item, "archived").await);

    let (round, item) = open_round(&worker, "Finished").await;
    let decide = arguments(h, M::Decide, &round, &item).await;
    success(command(h, M::Decide, &decide).await).unwrap();
    let finish = decision(h, M::RoundFinish, &round, &item).await;
    success(command(h, M::RoundFinish, &finish).await).unwrap();
    wrong.extend(differences(&worker, &round, &item, "closed").await);
    assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n"));
}
