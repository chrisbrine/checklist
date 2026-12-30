//! The worker's blocking owner question: unanswered it blocks and stays visible, no agent can
//! answer it, a change arrives meanwhile, and only the signed owner route answers it (CL-663
//! steps d and acceptance item 2).

use crate::suite_pass36_worker_resume::agent::Agent;
use crate::suite_pass36_worker_resume::board::Board;
use crate::suite_pass36_worker_resume::identity_fixture::PROJECT;
use crate::suite_pass36_worker_resume::start::Ticket;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

pub(crate) const STRATEGY: &str = "Replay from the last checkpoint";
pub(crate) const OWNER_TEXT: &str = "Keep the old runner for one release.\n  Log every replay.";
pub(crate) const DIRECTION: &str = "Also report how long each flow was stopped.";

/// Step d: ask, wait on the answer and checkpoint the wait. Returns the request ID.
pub(crate) async fn ask(worker: &mut Agent, ticket: &Ticket, token: &str) -> String {
    worker.phase("d question");
    let asked = worker
        .ok(
            "human_request_create",
            json!({"project_id": PROJECT, "task_id": ticket.id, "blocking": true,
                "title": "Resume strategy for interrupted flows",
                "questions": [
                    {"id": "strategy", "type": "choice", "required": true,
                     "prompt": "Which resume strategy should ship?",
                     "options": [{"id": "replay", "label": STRATEGY},
                                 {"id": "restart", "label": "Restart the flow from the start"}]},
                    {"id": "notes", "type": "text", "required": false,
                     "prompt": "Anything the worker must keep?"}]}),
        )
        .await;
    let request = asked["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(asked["data"]["state"], "pending", "{asked}");
    worker.decide(
        "pending blocking request",
        "Record the wait on the claim and stop",
    );
    let wait = json!([{"kind": "human_request", "label": "Owner strategy decision",
        "reference_id": request}]);
    let args = json!({"project_id": PROJECT, "attempt_id": ticket.first_attempt,
        "claim_token": token, "progress": "Waiting for the owner's strategy decision",
        "next_step": "Implement the owner's chosen strategy", "waits": wait,
        "remaining_steps": ["Implement the chosen strategy", "Attach proof and submit"]});
    worker.ok("work_checkpoint", args).await;
    worker.decide("wait recorded", "Do not implement until the owner answers");
    request
}

/// While unanswered: every read shows it pending, preflight blocks on it, no agent answers it.
pub(crate) async fn unanswered(
    board: &Board,
    (worker, caller): (&mut Agent, &Credentials),
    ticket: &Ticket,
    request: &str,
) {
    worker.phase("d unanswered");
    reads_show_pending(worker, ticket, request).await;
    preflight_blocked(worker, ticket, request).await;
    let answer = owner_answer(request, 1);
    board
        .assert_agent_cannot_answer((worker, caller), &answer)
        .await;
    let read = worker
        .ok(
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": request}),
        )
        .await;
    assert_eq!(
        (&read["state"], &read["responses"]),
        (&json!("pending"), &json!([])),
        "{read}"
    );
    worker.decide("state pending, no responses", "Nothing assumed answered");
}

/// `my_work`, `task_context` and `work_resume` each show the request as unanswered.
async fn reads_show_pending(worker: &mut Agent, ticket: &Ticket, request: &str) {
    let view = worker.ok("my_work", json!({"project_id": PROJECT})).await;
    let waits = view["waits"].as_array().unwrap();
    assert!(
        waits
            .iter()
            .any(|w| w["kind"] == "human_request" && w["request_id"] == request),
        "{view}"
    );
    assert_eq!(view["counts"]["answered_requests"], 0, "{view}");
    worker.decide(
        "waits: human_request (owner); answered_requests 0",
        "Still waiting",
    );
    let context = worker
        .ok(
            "task_context",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    assert_eq!(context["counts"]["blocking_requests"], 1, "{context}");
    assert_eq!(context["pending_requests"][0]["id"], request, "{context}");
    worker.decide("blocking_requests 1, request pending", "Still waiting");
    let resume = worker
        .ok(
            "work_resume",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    let pending = &resume["pending_requests"][0];
    assert_eq!(
        (&pending["request_id"], &pending["blocking"]),
        (&json!(request), &json!(true))
    );
    assert_eq!(resume["answered_requests"], json!([]), "{resume}");
    worker.decide(
        "pending_requests [request], answered_requests []",
        "Still waiting",
    );
}

/// Preflight names the open request; nothing treats it as answered.
async fn preflight_blocked(worker: &mut Agent, ticket: &Ticket, request: &str) {
    let prepared = worker
        .ok(
            "work_submit_prepare",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    assert_eq!(prepared["ready_to_submit"], false, "{prepared}");
    let blocking = &prepared["blockers"]["blocking_requests"];
    assert_eq!(
        (&blocking[0]["request_id"], &blocking[0]["state"]),
        (&json!(request), &json!("pending"))
    );
    worker.decide(
        "ready_to_submit false; blockers.blocking_requests [pending]",
        "Do not submit",
    );
    let payload = prepared["draft_submission"].clone();
    let checked = worker
        .ok(
            "work_validate",
            json!({"project_id": PROJECT, "operation": "work_submit", "payload": payload}),
        )
        .await;
    assert_eq!(checked["mutates_state"], false, "{checked}");
    let issues = checked["issues"].as_array().cloned().unwrap_or_default();
    let warned = issues
        .iter()
        .any(|issue| issue["code"] == "BLOCKING_REQUEST_EXISTS");
    assert!(warned, "expected BLOCKING_REQUEST_EXISTS: {checked}");
    assert_eq!(checked["valid"], false, "{checked}");
    let seen = format!(
        "valid {}; BLOCKING_REQUEST_EXISTS warning {warned}",
        checked["valid"]
    );
    worker.decide(&seen, "Completion stays blocked until the owner answers");
}

/// The owner's complete answer to the strategy question at `revision`.
pub(crate) fn owner_answer(request: &str, revision: i64) -> Value {
    json!({"request_id": request, "expected_revision": revision, "response": "answered",
        "answers": [{"question_id": "strategy", "option_ids": ["replay"]},
                    {"question_id": "notes", "text": OWNER_TEXT}]})
}

/// A change while the ticket is in progress: a signed owner direction and a new acceptance
/// item from the coordinator. Returns the direction message ID.
pub(crate) async fn change(board: &Board, coordinator: &mut Agent, ticket: &Ticket) -> String {
    let direction = json!({"task_id": ticket.id, "body": DIRECTION, "requires_action": true});
    let sent = board.owner_command("message_send", direction).await;
    let id = sent["id"].as_str().expect("direction id").to_owned();
    board
        .trace
        .decide("owner_verified direction", "The handler must address it");
    coordinator.phase("d change");
    let current = coordinator
        .ok(
            "task_get",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    coordinator.decide(
        "2 acceptance items; ticket held by the worker",
        "Add the new item",
    );
    let mut acceptance = current["acceptance"].as_array().unwrap().clone();
    acceptance.push(json!("A resumed flow reports how long it was stopped"));
    let patch = json!({"acceptance": acceptance});
    let edit = json!({"project_id": PROJECT, "task_id": ticket.id,
        "expected_revision": current["revision"], "patch": patch});
    let edited = coordinator.ok("task_edit", edit).await;
    assert_eq!(
        edited["data"]["acceptance"].as_array().map(Vec::len),
        Some(3),
        "{edited}"
    );
    coordinator.decide(
        "acceptance revision bumped to 3 items",
        "Leave the claim with its holder",
    );
    id
}

/// The owner answers on the signed route; the answer is owner-verified and verbatim.
pub(crate) async fn answer(board: &Board, worker: &mut Agent, request: &str) {
    let answered = board
        .owner_command("human_request_answer", owner_answer(request, 1))
        .await;
    let body = answered["message"]["body"].as_str().unwrap_or_default();
    assert!(
        body.contains(&format!("Selected: {STRATEGY} (replay)")),
        "{answered}"
    );
    assert!(body.contains(OWNER_TEXT), "{answered}");
    board.trace.decide(
        "answered; continuation note carries the verbatim choice",
        "Unblocks the worker",
    );
    assert_eq!(
        board.fixture.count_responses().await,
        1,
        "the store holds one owner_verified response row"
    );
    worker.phase("d answered");
    let read = worker
        .ok(
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": request}),
        )
        .await;
    assert_eq!(read["state"], "answered", "{read}");
    let response = &read["responses"][0];
    // Agent reads label the trusted owner channel `human_ui`; the stored row is owner_verified.
    assert_eq!(response["origin"], "human_ui", "{read}");
    let picked = &response["answers"][0]["selected_options"];
    assert_eq!(
        picked,
        &json!([{"id": "replay", "label": STRATEGY}]),
        "{read}"
    );
    assert_eq!(response["answers"][1]["text"], OWNER_TEXT, "{read}");
    worker.decide(
        "answered; response origin human_ui (stored owner_verified); verbatim choice and text",
        "Proceed with replay",
    );
}
