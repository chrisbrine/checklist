use super::*;
use db::Ticket;
use report::Scenario;

fn ticket(id: &str) -> Ticket {
    Ticket {
        id: id.into(),
        key: id.into(),
        revision: 1,
        epic_id: Some(format!("epic-{id}")),
        priority: "normal".into(),
        kind: "work".into(),
        status: "queued".into(),
        readiness: "ready".into(),
        held: false,
        human: false,
        reviewing: false,
        requests: json!([]),
    }
}

fn scenario(policy: &Value) -> Scenario<'_> {
    let mut requirements = graph::Requirements::new();
    let edge = json!({"task_id":"root","required":true,"state":"active","resolved":true,"satisfied":false});
    requirements.insert("child".into(), vec![edge]);
    Scenario {
        selected: Ids::from(["root".into()]),
        possible: Ids::from(["root".into()]),
        requirements,
        policy,
        capacity: true,
        provider: Some("codex".into()),
        reservations: BTreeMap::from([("child".into(), "confirmed_safe".into())]),
        waiting: Ids::new(),
    }
}

#[test]
fn restricted_selection() {
    let members = ["A", "B"];
    assert!(inputs(&json!(["A"]), &members).is_ok());
    for bad in [
        json!(["outside"]),
        json!([]),
        json!(["B", "B"]),
        json!([true]),
        json!("A"),
    ] {
        assert!(inputs(&bad, &members).is_err());
    }
}

#[test]
fn eligibility_is_narrower_than_dependency_clear() {
    let policy = json!({});
    let mut view = scenario(&policy);
    let rows = [ticket("root"), ticket("child")];
    view.waiting.insert("child".into());
    let allowed = view.render(&rows);
    assert_eq!(allowed["pickup_candidate_count"], 1);
    assert_eq!(allowed["direct"][0]["advisory_wait"], true);
    assert_eq!(allowed["direct"][0]["epic_id"], "epic-child");
    for state in ["conflicting", "unknown_scope", "unrecognized"] {
        view.reservations.insert("child".into(), state.into());
        let forecast = view.render(&rows);
        assert_eq!(forecast["dependency_clear_count"], 1);
        assert_eq!(forecast["pickup_candidate_count"], 0);
    }
    view.reservations.clear();
    assert_eq!(view.render(&rows)["pickup_candidate_count"], 0);
    view.reservations
        .insert("child".into(), "confirmed_safe".into());
    view.capacity = false;
    assert_eq!(view.render(&rows)["pickup_candidate_count"], 0);
    view.capacity = true;
    view.provider = None;
    assert_eq!(view.render(&rows)["pickup_candidate_count"], 0);
    let denied = json!({"allowed_providers":["claude"]});
    assert_eq!(scenario(&denied).render(&rows)["pickup_candidate_count"], 0);
}

#[test]
fn each_owner_hold_is_independent_of_completion() {
    let policy = json!({});
    let view = scenario(&policy);
    let mut root = ticket("root");
    root.reviewing = true;
    root.requests = json!([
        {"blocking":true,"id":"first","revision":1,"snoozed":true,"text":"private"},
        {"blocking":true,"id":"second","revision":2},{"blocking":false}]);
    let mut child = ticket("child");
    child.requests = root.requests.clone();
    let result = view.render(&[root, child]);
    let input = &result["inputs"][0];
    assert_eq!(input["pending_decisions"].as_array().unwrap().len(), 2);
    assert_eq!(input["informational_requests"], 1);
    let first = &input["pending_decisions"][0];
    assert_eq!(first["other_holds"], 1);
    assert_eq!(first["review_still_open"], true);
    assert_eq!(first["completes_ticket"], false);
    assert!(!result.to_string().contains("private"));
    assert_eq!(result["pickup_candidate_count"], 0);
}

#[test]
fn no_silent_fifty_row_cutoff() {
    let policy = json!({});
    let mut view = scenario(&policy);
    let mut rows = vec![ticket("root")];
    for i in 0..75 {
        let id = format!("child-{i}");
        view.requirements
            .insert(id.clone(), view.requirements["child"].clone());
        rows.push(ticket(&id));
    }
    let result = view.render(&rows);
    assert_eq!(result["dependency_clear_count"], 75);
    assert_eq!(result["pickup_candidate_count"], 0);
}

#[test]
fn non_dependency_blocks_are_never_omitted() {
    let policy = json!({});
    let view = scenario(&policy);
    let mut t = ticket("child");
    t.human = true;
    t.reviewing = true;
    t.held = true;
    t.readiness = "draft".into();
    t.status = "active".into();
    let report = view.render(&[ticket("root"), t]);
    assert_eq!(report["pickup_candidate_count"], 0);
    assert_eq!(
        report["direct"][0]["blockers"],
        json!([
            "not_queued",
            "not_ready",
            "already_claimed",
            "owner_assignment",
            "open_review"
        ])
    );
}

#[test]
fn invalid_and_truncated_results_omit_counts() {
    for reason in [
        "dependent_limit",
        "edge_limit",
        "selected_ticket_unavailable",
    ] {
        let report = incomplete(reason);
        assert_eq!(report["complete"], false);
        assert_eq!(report["grants_authority"], false);
        assert!(report.get("dependency_clear_count").is_none());
    }
}
