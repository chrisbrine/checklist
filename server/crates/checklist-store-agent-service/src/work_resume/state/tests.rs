use super::*;
use serde_json::json;

fn sample_attempt(
    session: &str,
    generation: i64,
    state: &str,
    inc: uuid::Uuid,
) -> AttemptSnapshot {
    AttemptSnapshot {
        id: "att-1".into(),
        revision: 2,
        phase: "implementation".into(),
        state: state.into(),
        session_id: Some(session.into()),
        principal: Some(session.into()),
        handler_display: Some("Worker".into()),
        generation: Some(generation),
        incarnation: Some(inc),
        authority_epoch: Some(1),
        policy_revision: Some(9),
        started_at: Some("2026-12-17T00:00:00Z".into()),
        ended_at: None,
        details: json!({}),
    }
}

#[test]
fn distinguishes_all_ticket_resume_states() {
    let inc = uuid::Uuid::nil();
    let active = sample_attempt("s1", 1, "active", inc);
    let base = TicketStateInput {
        project_id: "p1", task_id: "t1", task_key: "CL-1", task_revision: 4,
        status_category: "active", readiness: "ready", archived: false, trashed: false,
        assigned_owner: false, superseded: false, policy_revision: 9,
        prereqs_satisfied: true, open_findings: 0, caller_session: "s1", caller_generation: 1,
        caller_epoch: 1, incarnation: inc, active: Some(&active), requested: None,
        previous: None, missed_notes: &[],
    };
    let valid = classify_ticket(&base);
    assert_eq!(valid.resume_state, "valid_continuation");
    assert_eq!(valid.recovery_actions[0]["tool"], "work_takeover");
    assert!(valid.recovery_actions[0]["arguments"].get("phase").is_none());
    let mut returned_active = active.clone();
    returned_active.details = json!({"returned_from_review_id": "rev-1"});
    let ret_act = classify_ticket(&TicketStateInput { active: Some(&returned_active), ..base });
    assert_eq!(ret_act.resume_state, "returned_claim");
    assert_eq!(ret_act.next_permitted_action["tool"], "work_claim");
    assert_eq!(classify_ticket(&TicketStateInput { caller_generation: 2, ..base }).resume_state, "changed_generation");
    assert_eq!(classify_ticket(&TicketStateInput { caller_session: "s2", ..base }).resume_state, "different_holder");
    assert_eq!(classify_ticket(&TicketStateInput { caller_epoch: 2, ..base }).resume_state, "expired_attempt");
    let done = classify_ticket(&TicketStateInput { status_category: "done", ..base });
    assert_eq!(done.resume_state, "completed");
    assert!(done.next_permitted_action.is_null());
    let released = sample_attempt("s1", 1, "released", inc);
    assert_eq!(classify_ticket(&TicketStateInput { active: None, previous: Some(&released), status_category: "queued", ..base }).resume_state, "returned_claim");
    let human = classify_ticket(&TicketStateInput { active: None, status_category: "queued", assigned_owner: true, ..base });
    assert_eq!(human.next_permitted_action["tool"], "task_context");
}

#[test]
fn distinguishes_triage_resume_state_without_credentials() {
    let triage = TriageStateInput {
        project_id: "p1", triage_id: "g1", triage_revision: 5, archived: false,
        open_members: 2, total_members: 3, caller_session: "s1", caller_generation: 2,
        active_session: Some("s1"), active_generation: Some(1), active_state: Some("active"),
        connection_current: false, had_previous: false, missed_notes: &[],
    };
    let res = classify_triage(&triage);
    assert_eq!(res.resume_state, "orchestrator_resume_required");
    assert_eq!(res.next_permitted_action["arguments"]["action"], "resume");
    assert!(res.next_permitted_action["arguments"]["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert!(!res.next_permitted_action.to_string().contains("claim_token"));
}
