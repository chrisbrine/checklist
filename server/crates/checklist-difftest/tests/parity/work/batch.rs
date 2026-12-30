use super::super::review_evidence::independent_pass_input;
use super::{
    CAPS, REVIEW, claim_args, claim_authority, data, membership, queued_ticket, seed_project,
    start_triage, status, ticket_revision, wire, worker_intent,
};
use crate::{
    assembly::{Assembly, binding, send},
    identity_fixture::PROJECT,
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn frozen_review_batch_claims_only_the_original_members() {
    let baseline = serde_json::from_str(REVIEW).expect("checked-in baseline fixture");
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut caps = CAPS.to_vec();
    caps.extend(["batch_prepare", "batch_claim", "batch_review_record"]);
    let (key, machine) = server.machine(&caps).await;
    let mut binding_lead = binding("worker", "frozen-batch-lead", &caps);
    binding_lead.roles.insert("orchestrator".into());
    let lead = server.enroll(&machine, &key, &binding_lead).await;
    let reviewer = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "frozen-batch-reviewer", &caps),
        )
        .await;
    let triage = start_triage(
        &server,
        &lead,
        "Frozen assembly batch",
        "start batch Triage",
    )
    .await;
    let triage_id = triage["id"].as_str().unwrap();
    let tickets = submit_batch_tickets(&server, &lead, triage_id).await;
    let [first, second, late] = &tickets[..] else {
        unreachable!()
    };
    let batch = freeze_batch(&server, &lead, &reviewer, triage_id, [first, second, late]).await;
    let replayed =
        claim_frozen_batch(&server, &lead, &reviewer, &batch, [first, second, late]).await;
    let (verdicts, blocked_claim) =
        review_batch_input(&server, &reviewer, &batch, &replayed, first, second).await;
    publish_batch(
        &server,
        &reviewer,
        &verdicts,
        &blocked_claim,
        [first, second, late],
        &baseline,
    )
    .await;
}

pub(super) async fn submit_review_ticket(
    server: &Assembly,
    lead: &Credentials,
    title: &str,
) -> String {
    let ticket = queued_ticket(server, title).await;
    let attempt = data(
        worker_intent(server, lead, "work_claim", &claim_args(&ticket, 1)).await,
        "claim a ticket for review",
    )
    .await;
    let mut submit = claim_authority(&attempt);
    submit["acceptance_revision"] = json!(1);
    submit["evidence_manifest"] = json!({"kind":"decision","decision":{"text":title}});
    data(
        worker_intent(server, lead, "work_submit", &submit).await,
        "submit a ticket for review",
    )
    .await;
    ticket
}

async fn submit_batch_tickets(
    server: &Assembly,
    lead: &Credentials,
    triage_id: &str,
) -> Vec<String> {
    let mut tickets = Vec::new();
    for title in [
        "First frozen member",
        "Second frozen member",
        "Later live member",
    ] {
        let ticket = submit_review_ticket(server, lead, title).await;
        assert_eq!(
            membership(server, &ticket).await.as_deref(),
            Some(triage_id)
        );
        tickets.push(ticket);
    }
    tickets
}

async fn edit_batch_members(
    server: &Assembly,
    lead: &Credentials,
    triage_id: &str,
    members: &[(&str, &str)],
) -> Value {
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let mut changes = Vec::new();
    for (ticket, action) in members {
        changes.push(json!({"task_id":ticket,"action":action,
            "expected_task_revision":ticket_revision(server, ticket).await}));
    }
    data(
        worker_intent(
            server,
            lead,
            "group_membership",
            &json!({
                "triage_id":triage_id,"expected_revision":revision,"changes":changes,
            }),
        )
        .await,
        "update live membership",
    )
    .await
}

async fn freeze_batch(
    server: &Assembly,
    lead: &Credentials,
    reviewer: &Credentials,
    triage_id: &str,
    tickets: [&str; 3],
) -> Value {
    let [first, second, late] = tickets;
    let mut selections = Vec::new();
    let members = edit_batch_members(server, lead, triage_id, &[(late, "remove")]).await;
    for ticket in [first, second] {
        selections.push(sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object(
            'task_id',t.id,'expected_revision',t.revision,'review_request_id',q.id,
            'target_manifest_id',q.manifest_id,'gate',q.gate) FROM checklist.tickets t
            JOIN checklist.review_requests q ON q.project_id=t.project_id AND q.task_id=t.id
              AND q.manifest_id=t.current_manifest_id WHERE t.project_id=$1 AND t.id=$2 AND q.gate='review'")
            .bind(PROJECT).bind(ticket).fetch_one(&server.db.pool).await.unwrap());
    }
    let batch = data(
        worker_intent(
            server,
            reviewer,
            "batch_prepare",
            &json!({
                "triage_id":triage_id,"expected_revision":members["revision"],"phase":"review",
                "tasks":selections,
            }),
        )
        .await,
        "freeze the original review member set",
    )
    .await;
    edit_batch_members(
        server,
        lead,
        triage_id,
        &[(second, "remove"), (late, "add")],
    )
    .await;
    batch
}

async fn claim_frozen_batch(
    server: &Assembly,
    lead: &Credentials,
    reviewer: &Credentials,
    batch: &Value,
    tickets: [&str; 3],
) -> Value {
    let [first, second, late] = tickets;
    let args = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],
        "policy_revision":batch["policy_revision"]});
    let denied = worker_intent(server, lead, "batch_claim", &args).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let admission = server.mint(reviewer).await;
    let claim = || send(server.command("batch_claim", Some(PROJECT), &args, reviewer, &admission));
    let dispatched = data(claim().await, "claim the frozen review batch").await;
    let replayed = data(claim().await, "replay the original batch admission").await;
    for original in dispatched["claims"].as_array().unwrap() {
        let renewed = replayed["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|attempt| attempt["id"] == original["id"])
            .unwrap();
        assert_eq!(renewed["task_id"], original["task_id"]);
        assert!(renewed["claim_token"].is_string());
        assert_ne!(renewed["claim_token"], original["claim_token"]);
    }
    let mut claimed: Vec<_> = dispatched["claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["task_id"].as_str().unwrap())
        .collect();
    claimed.sort_unstable();
    let mut expected = [first, second];
    expected.sort_unstable();
    assert_eq!(claimed, expected);
    let active_attempt: Option<String> = sqlx::query_scalar(
        "SELECT active_attempt_id::text FROM checklist.tickets
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(late)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(active_attempt.is_none());
    replayed
}

async fn review_batch_input(
    server: &Assembly,
    reviewer: &Credentials,
    batch: &Value,
    replayed: &Value,
    first: &str,
    second: &str,
) -> (Value, String) {
    let member = |rows: &Value, ticket: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == ticket)
            .unwrap()
            .clone()
    };
    let first_claim = member(&replayed["claims"], first);
    let second_claim = member(&replayed["claims"], second);
    let first_frozen = member(&batch["members"], first);
    let second_frozen = member(&batch["members"], second);
    let pass = independent_pass_input(
        server,
        reviewer,
        first,
        first_frozen["review_request_id"].as_str().unwrap(),
        first_frozen["target_manifest_id"].as_str().unwrap(),
        &first_claim,
    )
    .await;
    let mut reject = claim_authority(&second_claim);
    reject["review_request_id"] = second_frozen["review_request_id"].clone();
    reject["target_manifest_id"] = second_frozen["target_manifest_id"].clone();
    reject["gate"] = json!("review");
    reject["checks"] = json!([]);
    reject["verdict"] = json!("reject");
    let verdicts = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],
        "members":[pass,reject]});
    (verdicts, second_claim["id"].as_str().unwrap().to_owned())
}

async fn publish_batch(
    server: &Assembly,
    reviewer: &Credentials,
    verdicts: &Value,
    blocked_claim: &str,
    tickets: [&str; 3],
    baseline: &Value,
) {
    let [first, second, late] = tickets;
    let mut blocker = server.db.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM checklist.attempts WHERE project_id=$1 AND id=$2 FOR UPDATE")
        .bind(PROJECT)
        .bind(blocked_claim)
        .execute(&mut *blocker)
        .await
        .unwrap();
    let admission = server.mint(reviewer).await;
    let publish = || {
        send(server.command(
            "batch_review_record",
            Some(PROJECT),
            verdicts,
            reviewer,
            &admission,
        ))
    };
    let retry = check_batch_retry(server, publish().await, first, second).await;
    blocker.rollback().await.unwrap();
    let (code, published) = wire(publish().await).await;
    assert_eq!(code, StatusCode::OK, "{published}");
    assert_eq!(published["command_id"], retry["command_id"]);
    assert_eq!(published["operation_id"], retry["operation_id"]);
    check_batch_outcomes(server, [first, second, late], baseline).await;
}

async fn check_batch_retry(
    server: &Assembly,
    reply: reqwest::Response,
    first: &str,
    second: &str,
) -> Value {
    let (code, retry) = wire(reply).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(retry["error"]["code"], "BATCH_REVIEW_RETRY");
    assert_eq!(retry["command_outcome"], "not_committed");
    assert!(retry["operation_id"].is_string());
    assert_eq!(status(server, first).await, "review");
    assert_eq!(status(server, second).await, "review");
    retry
}

async fn check_batch_outcomes(server: &Assembly, tickets: [&str; 3], baseline: &Value) {
    for (ticket, expected) in
        tickets
            .into_iter()
            .zip(["passing_status", "failed_status", "late_status"])
    {
        assert_eq!(status(server, ticket).await, baseline["batches"][expected]);
    }
}
