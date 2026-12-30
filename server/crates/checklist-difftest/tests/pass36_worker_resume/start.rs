//! Startup with only the project reference, one-call Ready ticket creation, a claim taken
//! straight from one `my_work` read, and a structured checkpoint (CL-663 steps a to c).

use crate::suite_pass36_worker_resume::agent::Agent;
use crate::suite_pass36_worker_resume::identity_fixture::PROJECT;
use serde_json::{Value, json};

/// What the test (not the worker) keeps to check later phases.
pub(crate) struct Ticket {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) first_attempt: String,
}

/// Find the object whose `key` is `key` anywhere in a reply.
fn find_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    if value["key"] == key {
        return Some(value);
    }
    let children: Box<dyn Iterator<Item = &Value>> = match value {
        Value::Array(items) => Box::new(items.iter()),
        Value::Object(map) => Box::new(map.values()),
        _ => return None,
    };
    children.into_iter().find_map(|child| find_key(child, key))
}

/// Step a: one scoped read tells an idle worker it has nothing to resume.
pub(crate) async fn idle_startup(worker: &mut Agent) {
    worker.phase("a startup");
    let view = worker
        .ok(
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    assert_eq!(worker.reads(), 1, "startup is exactly one scoped read");
    assert_eq!(view["scope"]["explicit_scope"], true, "{view}");
    assert_eq!(view["recommended_next_step"]["kind"], "idle", "{view}");
    assert_eq!(view["recommended_next_step"]["next_action"], Value::Null);
    assert_eq!(view["counts"]["active_claims"], 0, "{view}");
    assert_eq!(view["counts"]["urgent_attention"], 0, "{view}");
    worker.decide(
        "recommended_next_step=idle; 0 claims, 0 attention, 0 suggestions",
        "Nothing to resume: create the Ready ticket the brief describes",
    );
}

/// Step b: one `task_create` call makes a fully specified, pickup-eligible Ready ticket.
pub(crate) async fn create_ready(worker: &mut Agent) -> (String, String) {
    worker.phase("b create");
    let epics = worker.ok("epic_list", json!({"project_id": PROJECT})).await;
    let epic = find_key(&epics, "W36-E1").expect("seeded Epic")["id"].clone();
    worker.decide("Epic W36-E1", "File the ticket under the daily-work Epic");
    let created = worker
        .ok(
            "task_create",
            json!({"project_id": PROJECT, "title": "Resume interrupted flows",
                "brief": "Let an interrupted flow continue from its last checkpoint.",
                "readiness": "ready", "epic_id": epic,
                "acceptance": ["Flows continue from the last checkpoint",
                    "A resumed flow reports what changed while it was stopped"]}),
        )
        .await;
    let ticket = &created["data"];
    assert_eq!(ticket["readiness"], "ready", "{created}");
    assert_eq!(ticket["epic_id"], epic, "{created}");
    assert_eq!(
        ticket["acceptance"].as_array().map(Vec::len),
        Some(2),
        "{created}"
    );
    let (id, key) = (
        ticket["id"].as_str().unwrap(),
        ticket["key"].as_str().unwrap(),
    );
    worker.decide(
        &format!("{key} Ready in one call"),
        "Start the next turn from my_work",
    );
    (id.to_owned(), key.to_owned())
}

/// Step c: the next turn's single `my_work` read names the claim; the worker claims the
/// ticket (ticket-only here; no host workspace proof), then records a structured checkpoint
/// whose handoff refuses credentials.
pub(crate) async fn claim_from_my_work(
    worker: &mut Agent,
    (id, key): (String, String),
) -> (Ticket, String) {
    worker.phase("c claim");
    let before = worker.reads();
    let view = worker
        .ok(
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    let next = &view["recommended_next_step"];
    assert_eq!(
        (&next["kind"], &next["task_id"]),
        (&json!("unclaimed_suggestion"), &json!(id)),
        "{view}"
    );
    assert_eq!(next["next_action"]["tool"], "work_claim", "{view}");
    assert_eq!(
        view["eligible_suggestions"]["items"][0]["key"],
        key.as_str(),
        "{view}"
    );
    worker.decide(
        &format!("next_action work_claim on {key}"),
        "Claim with exactly the given arguments (ticket-only: no host workspace proof here)",
    );
    let claim_args = next["next_action"]["arguments"].clone();
    let claim = worker.ok("work_claim", claim_args).await;
    assert_eq!(
        worker.reads() - before,
        1,
        "one scoped read between turn start and claim"
    );
    let data = &claim["data"];
    assert_eq!(
        (&data["state"], &data["phase"]),
        (&json!("active"), &json!("implementation"))
    );
    assert_eq!(data["file_scopes"], json!([]), "{claim}");
    let (attempt, token) = (
        data["id"].as_str().unwrap(),
        data["claim_token"].as_str().unwrap(),
    );
    worker.decide("active implementation attempt", "Checkpoint before editing");
    checkpoint_plan(worker, (attempt, token)).await;
    let ticket = Ticket {
        id,
        key,
        first_attempt: attempt.to_owned(),
    };
    (ticket, token.to_owned())
}

async fn checkpoint_plan(worker: &mut Agent, (attempt, token): (&str, &str)) {
    let leak = json!({"project_id": PROJECT, "attempt_id": attempt, "claim_token": token,
        "progress": "Plan", "handoff": {"summary": format!("Continue with token {token}")}});
    let refused = worker.refused("work_checkpoint", leak).await;
    assert_eq!(refused["code"], "INVALID_INPUT", "{refused}");
    assert_eq!(
        refused["details"]["reason"],
        "credentials_not_allowed_in_handoff"
    );
    worker.decide(
        "INVALID_INPUT credentials_not_allowed_in_handoff",
        "Keep the token out of the handoff",
    );
    let saved = worker
        .ok(
            "work_checkpoint",
            json!({"project_id": PROJECT, "attempt_id": attempt, "claim_token": token,
                "progress": "Read the flow runner; checkpoint store chosen.",
                "next_step": "Ask the owner which resume strategy to ship",
                "next_responsible_role": "implementer",
                "remaining_steps": ["Get the owner's strategy decision",
                    "Implement the chosen strategy", "Attach proof and submit"],
                "open_issues": [{"summary": "Strategy needs an owner decision", "severity": "blocking"}],
                "waits": [],
                "handoff": {"summary": "Runner read; strategy open",
                    "touched_paths": ["/src/resume/flow.rs"]}}),
        )
        .await;
    let data = &saved["data"];
    assert_eq!(data["next_responsible_role"], "implementer", "{saved}");
    assert!(
        !saved.to_string().contains(token),
        "no token in a checkpoint reply"
    );
    worker.decide(
        "checkpoint saved, next_step recorded",
        "Ask the owner before implementing",
    );
}
