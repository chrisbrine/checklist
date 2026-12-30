//! Complete context loss twice: the same session reconnects with nothing in memory, then a
//! brand-new session continues. Each recovers from one `work_resume` read (CL-663 step e).

use crate::suite_pass36_worker_resume::agent::Agent;
use crate::suite_pass36_worker_resume::board::Board;
use crate::suite_pass36_worker_resume::identity_fixture::PROJECT;
use crate::suite_pass36_worker_resume::question::STRATEGY;
use crate::suite_pass36_worker_resume::start::Ticket;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

/// Oracle facts the test checks against. The resuming worker never receives them.
pub(crate) struct Expected<'a> {
    pub(crate) ticket: &'a Ticket,
    pub(crate) request: &'a str,
    pub(crate) direction: &'a str,
    pub(crate) lost_token: &'a str,
}

/// The claim a resumed worker holds after its takeover.
pub(crate) struct Recovered {
    pub(crate) attempt: String,
    pub(crate) token: String,
}

/// The one read a resuming worker makes, by ticket key only.
async fn resume_once(worker: &mut Agent, key: &str) -> Value {
    let resume = worker
        .ok(
            "work_resume",
            json!({"project_id": PROJECT, "task_id": key}),
        )
        .await;
    assert_eq!(worker.reads(), 1, "resume is exactly one scoped read");
    assert_eq!(resume["read_only"], true, "{resume}");
    resume
}

/// What both resumes must show: the checkpoint plan, the owner answer and the open change.
fn assert_recovery_facts(resume: &Value, expected: &Expected<'_>) {
    let checkpoint = &resume["last_checkpoint"];
    assert_eq!(
        checkpoint["next_responsible_role"], "implementer",
        "{resume}"
    );
    assert!(
        checkpoint["remaining_steps"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{resume}"
    );
    let answered = resume["answered_requests"].as_array().unwrap();
    assert!(
        answered
            .iter()
            .any(|r| r["request_id"] == expected.request && r.to_string().contains("replay")),
        "{resume}"
    );
    assert_eq!(
        resume["pending_requests"],
        json!([]),
        "answer leaves nothing pending: {resume}"
    );
    assert!(
        !resume.to_string().contains(expected.lost_token),
        "no credential in a resume"
    );
}

/// Scopes the prior holder reserved, as `work_takeover` file scopes.
fn held_scopes(resume: &Value) -> Value {
    let held = resume["scope"]["file_scopes"].as_array().unwrap();
    let scopes: Vec<Value> = held
        .iter()
        .map(|s| json!({"path": s["declared_path"], "access": s["access"]}))
        .collect();
    Value::Array(scopes)
}

/// Same session, fresh context: one read, recover the lost token, address the change.
pub(crate) async fn same_session(board: &Board, caller: &Credentials, expected: &Expected<'_>) {
    let mut worker = board.connect("worker (context lost)", caller);
    worker.phase("e same-session resume");
    let resume = resume_once(&mut worker, &expected.ticket.key).await;
    assert_eq!(resume["resume_state"], "valid_continuation", "{resume}");
    assert_eq!(resume["holder"]["current"]["is_caller"], true, "{resume}");
    assert_eq!(
        resume["holder"]["current"]["attempt_id"],
        expected.ticket.first_attempt.as_str()
    );
    assert_eq!(
        resume["next_permitted_action"]["requires_claim_token"], true,
        "{resume}"
    );
    assert_eq!(resume["changed_inputs"]["has_changes"], true, "{resume}");
    assert_recovery_facts(&resume, expected);
    let directions = resume["new_directions"].as_array().unwrap();
    let direction = directions.iter().find(|d| d["id"] == expected.direction);
    let direction_id = direction.expect("the owner direction is new")["id"].clone();
    let actions = resume["recovery_actions"].as_array().unwrap();
    let recover = actions
        .iter()
        .find(|a| a["tool"] == "work_takeover")
        .expect("token recovery");
    let ack = actions
        .iter()
        .find(|a| a["tool"] == "message_ack")
        .expect("missed direction");
    worker.decide(
        "valid_continuation; owner answered; new direction; checkpoint needs the lost token",
        "Recover the token with the listed work_takeover; keep the held scopes (none)",
    );
    let mut args = recover["arguments"].clone();
    args["file_scopes"] = held_scopes(&resume);
    let took = worker.ok("work_takeover", args).await;
    let recovered = claim_of(&took);
    worker.decide(
        "fresh claim token, scopes unchanged",
        "Address the owner direction",
    );
    address_change(&mut worker, (ack, &direction_id), &recovered).await;
    confirm_inbox(&mut worker, expected.request).await;
}

fn claim_of(took: &Value) -> Recovered {
    let data = &took["data"];
    assert_eq!(data["state"], "active", "{took}");
    assert_eq!(
        data["file_scopes"],
        json!([]),
        "ticket-only claim kept: {took}"
    );
    Recovered {
        attempt: data["id"].as_str().unwrap().to_owned(),
        token: data["claim_token"].as_str().unwrap().to_owned(),
    }
}

/// Checkpoint the new plan citing the owner direction, then mark its delivery addressed
/// with that checkpoint as the evidence.
async fn address_change(worker: &mut Agent, (ack, direction): (&Value, &Value), claim: &Recovered) {
    let checkpoint = json!({"project_id": PROJECT, "attempt_id": claim.attempt,
        "claim_token": claim.token, "progress": format!("Owner chose: {STRATEGY}"),
        "direction_ids": [direction],
        "next_step": "Implement replay with stop-time reporting",
        "next_responsible_role": "implementer",
        "remaining_steps": ["Implement replay with stop-time reporting", "Attach proof and submit"],
        "open_issues": [], "waits": [],
        "handoff": {"summary": "Replay chosen by the owner; report stop time per the direction"}});
    let saved = worker.ok("work_checkpoint", checkpoint).await;
    let changes = &saved["data"]["changes_since_prior"];
    assert_eq!(changes["has_changes"], true, "{saved}");
    let checkpoint_id = saved["data"]["checkpoint_id"].clone();
    worker.decide(
        "checkpoint cites the direction; changes_since_prior has_changes",
        "Mark the direction addressed with this checkpoint as evidence",
    );
    let mut missing_ref = ack["arguments"].clone();
    missing_ref["stage"] = json!("addressed");
    let refused = worker.refused("message_ack", missing_ref).await;
    assert_eq!(refused["code"], "DIRECTION_EVIDENCE_REQUIRED", "{refused}");
    worker.decide(
        "refused DIRECTION_EVIDENCE_REQUIRED without checkpoint evidence",
        "Retry addressed ack citing the checkpoint as evidence",
    );
    let mut ack_args = ack["arguments"].clone();
    ack_args["stage"] = json!("addressed");
    ack_args["response_ref"] = json!({"kind": "checkpoint", "id": checkpoint_id});
    let acked = worker.ok("message_ack", ack_args).await;
    assert_eq!(acked["data"]["state"], "addressed", "{acked}");
    worker.decide("direction delivery addressed", "Context ends here");
}

/// The answer reached the requester's inbox with the owner's verbatim selection.
async fn confirm_inbox(worker: &mut Agent, request: &str) {
    let inbox = worker
        .ok("session_inbox", json!({"project_id": PROJECT}))
        .await;
    let text = inbox.to_string();
    assert!(text.contains(request) && text.contains(STRATEGY), "{inbox}");
    assert!(text.contains("human_request_answer"), "{inbox}");
    worker.decide(
        "answer note with the owner's selection in the inbox",
        "No action beyond replay",
    );
}

/// A brand-new session: one read shows the other holder, the plan and the answer.
pub(crate) async fn fresh_session(
    board: &Board,
    expected: &Expected<'_>,
) -> (Agent, Credentials, Recovered) {
    let caller = board.session("w36-worker-fresh").await;
    let mut worker = board.connect("fresh worker", &caller);
    worker.phase("e fresh-session resume");
    let resume = resume_once(&mut worker, &expected.ticket.key).await;
    assert_eq!(resume["resume_state"], "different_holder", "{resume}");
    assert_eq!(resume["holder"]["current"]["is_caller"], false, "{resume}");
    let checkpoint = &resume["last_checkpoint"];
    assert_eq!(
        checkpoint["next_step"], "Implement replay with stop-time reporting",
        "{resume}"
    );
    assert!(
        checkpoint["handoff"]["summary"]
            .as_str()
            .is_some_and(|s| s.contains("Replay"))
    );
    assert_recovery_facts(&resume, expected);
    let next = &resume["next_permitted_action"];
    assert_eq!(next["tool"], "work_takeover", "{resume}");
    worker.decide(
        "different_holder; next_step and remaining_steps from the handoff; owner answered",
        "Take over with the listed arguments, a reason and the held scopes (none)",
    );
    let mut args = next["arguments"].clone();
    args["reason"] = json!("Prior conversation ended; continuing from its checkpoint");
    args["file_scopes"] = held_scopes(&resume);
    let took = worker.ok("work_takeover", args).await;
    let recovered = claim_of(&took);
    worker.decide(
        "active claim for the fresh session",
        "Implement, then attach proof",
    );
    (worker, caller, recovered)
}
