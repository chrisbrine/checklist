use super::{
    linked_round,
    review_evidence::independent_pass_input,
    tickets::{queued_ticket, seed_project},
    upload,
    work_support::{CAPS, claim_args, claim_authority, data, status, wire, worker_intent},
};
use crate::{
    assembly::{Assembly, binding, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled review, inspected-byte attachment and completion hooks"
)]
async fn passing_independent_review_is_bound_to_the_exact_inspected_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "bytes-implementer", CAPS),
        )
        .await;
    let reviewer = server
        .enroll(&machine, &key, &binding("reviewer", "bytes-reviewer", CAPS))
        .await;
    let ticket = queued_ticket(&server, "Exact reviewed artifact").await;
    let round = linked_round::linked_draft(&server, &ticket).await;
    let expected_candidate = b"Synthetic, exact review target.";
    let candidate = upload::upload(
        &server,
        Some(&ticket),
        "candidate.txt",
        "attachment",
        expected_candidate,
    )
    .await;
    let artifact = candidate["object_series_id"]
        .as_str()
        .expect("managed candidate");
    let attempt = data(
        worker_intent(&server, &worker, "work_claim", &claim_args(&ticket, 1)).await,
        "claim real source ticket",
    )
    .await;
    let mut proposal = claim_authority(&attempt);
    proposal["acceptance_revision"] = json!(1);
    proposal["evidence_manifest"] = json!({"kind":"artifact","artifact_refs":[{
        "artifact_id":artifact,"sha256":checklist_domain::identity::Digest::hash(expected_candidate),
    }]});
    let submitted = data(
        worker_intent(&server, &worker, "work_submit", &proposal).await,
        "submit the managed candidate",
    )
    .await;
    let verdict = record_independent_pass(&server, &reviewer, &ticket, &submitted).await;
    assert_eq!(verdict["completion"]["completed"], true);
    assert_eq!(status(&server, &ticket).await, "done");
    tokio::time::timeout(
        Duration::from_secs(15),
        poll_round_archived(&server, &round),
    )
    .await
    .expect("the terminal media worker archives the draft after the review completes the ticket");
}

async fn poll_round_archived(server: &Assembly, round: &Value) {
    while linked_round::round_state(server, round).await != "archived" {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn record_independent_pass(
    server: &Assembly,
    reviewer: &Credentials,
    ticket: &str,
    submitted: &Value,
) -> Value {
    let manifest = submitted["manifest_id"]
        .as_str()
        .expect("pinned submitted manifest");
    let review_request: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests
        WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='review' AND state='queued'",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(manifest)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let claim = data(
        worker_intent(
            server,
            reviewer,
            "work_claim",
            &json!({
                "task_id":ticket,"expected_revision":submitted["task"]["revision"],"phase":"review",
                "review_request_id":review_request,"target_manifest_id":manifest,"gate":"review",
            }),
        )
        .await,
        "independent review claim",
    )
    .await;
    let verdict =
        independent_pass_input(server, reviewer, ticket, &review_request, manifest, &claim).await;
    data(
        worker_intent(server, reviewer, "review_record", &verdict).await,
        "publish the exact independent verdict",
    )
    .await
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the signed owner review hook with an inspected attachment"
)]
async fn signed_owner_approval_and_decline_bind_exact_managed_target_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut caps = CAPS.to_vec();
    caps.push("human_request_create");
    let (key, machine) = server.machine(&caps).await;
    let author = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "owner-gate-author", &caps),
        )
        .await;
    let reviewer = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "owner-gate-reviewer", CAPS),
        )
        .await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details, '{policy}', $2)
        WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(json!({"required_gates":["review","human_approval"]}))
    .execute(&server.db.pool)
    .await
    .unwrap();

    for decision in ["approved", "declined"] {
        check_owner_decision(&server, &author, &reviewer, decision).await;
    }
}

async fn check_owner_decision(
    server: &Assembly,
    author: &Credentials,
    reviewer: &Credentials,
    decision: &str,
) {
    let ticket = queued_ticket(server, "Owner verifies exact attachment").await;
    let (artifact, digest) = inspect_candidate_attachment(server, &ticket, decision).await;
    let submission =
        submit_candidate_for_owner(server, author, reviewer, &ticket, &artifact, &digest).await;
    let manifest = submission["manifest_id"].as_str().expect("pinned manifest");
    let request = request_exact_approval(server, author, &ticket, &artifact, manifest).await;
    record_signed_decision(server, &ticket, &request, &digest, decision).await;
}

async fn inspect_candidate_attachment(
    server: &Assembly,
    ticket: &str,
    decision: &str,
) -> (String, String) {
    let bytes = format!("Exact candidate content for {decision}");
    let upload = upload::upload(
        server,
        Some(ticket),
        "candidate.txt",
        "attachment",
        bytes.as_bytes(),
    )
    .await;
    let artifact = upload["object_series_id"]
        .as_str()
        .expect("candidate attachment");
    let digest = checklist_domain::identity::Digest::hash(bytes.as_bytes()).to_string();
    let lease = data(
        server
            .owner_command(
                "attachment_read",
                Some(PROJECT),
                &json!({
                    "attachment_id":artifact,"representation":"original",
                }),
            )
            .await,
        "inspect exact candidate bytes",
    )
    .await;
    let read = send(server.transfer(reqwest::Method::GET, &lease["transfer"])).await;
    assert!(read.status().is_success());
    assert_eq!(read.bytes().await.unwrap().as_ref(), bytes.as_bytes());
    (artifact.to_owned(), digest)
}

async fn submit_candidate_for_owner(
    server: &Assembly,
    author: &Credentials,
    reviewer: &Credentials,
    ticket: &str,
    artifact: &str,
    digest: &str,
) -> Value {
    let attempt = data(
        worker_intent(server, author, "work_claim", &claim_args(ticket, 1)).await,
        "claim approval ticket",
    )
    .await;
    let mut submit = claim_authority(&attempt);
    submit["acceptance_revision"] = json!(1);
    submit["evidence_manifest"] = json!({"kind":"artifact","artifact_refs":[{
        "artifact_id":artifact,"sha256":digest,
    }]});
    let submission = data(
        worker_intent(server, author, "work_submit", &submit).await,
        "submit exact owner target",
    )
    .await;
    let first_gate = record_independent_pass(server, reviewer, ticket, &submission).await;
    assert_eq!(first_gate["completion"]["completed"], false);
    assert_eq!(
        first_gate["completion"]["waiting_for"],
        "DEPENDENCY_UNSATISFIED"
    );
    assert_eq!(status(server, ticket).await, "review");
    submission
}

async fn request_exact_approval(
    server: &Assembly,
    author: &Credentials,
    ticket: &str,
    artifact: &str,
    manifest: &str,
) -> Value {
    let human_gate: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests
        WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='human_approval'",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(manifest)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let request = data(worker_intent(server, author, "human_request_create", &json!({
        "task_id":ticket,"title":format!("Inspect candidate {artifact}"),"blocking":true,
        "target_attachment_id":artifact,"target_manifest_id":manifest,"review_request_id":human_gate,
        "questions":[{"id":"approve","type":"approval","prompt":format!("Approve the exact original of {artifact}?")}],
    })).await, "request signed approval for the exact artifact").await;
    let path = format!("/v1/projects/{PROJECT}/review-requests/{human_gate}/context");
    let review = || server.get(&path, &server.db.owner);
    let (_, observed) = json_response(review(), StatusCode::OK).await;
    let (_, unchanged) = json_response(review(), StatusCode::OK).await;
    assert_eq!(observed["data"]["target_manifest"]["id"], manifest);
    assert!(observed["data"]["direction_cursor"].is_string());
    assert_eq!(
        observed["data"]["direction_cursor"],
        unchanged["data"]["direction_cursor"]
    );
    request
}

async fn record_signed_decision(
    server: &Assembly,
    ticket: &str,
    request: &Value,
    digest: &str,
    decision: &str,
) {
    let owner = &server.db.owner;
    let answer = json!({"request_id":request["id"],"expected_revision":request["revision"],
        "response":"answered","target_sha256":digest,
        "answers":[{"question_id":"approve","result":decision}]});
    refuse_wrong_candidate_digest(server, ticket, &answer).await;

    let outcome = data(
        server
            .owner_command("human_request_answer", Some(PROJECT), &answer)
            .await,
        "publish signed exact owner verdict and notice",
    )
    .await;
    let proof = &outcome["responses"][0];
    assert_eq!(proof["origin"], "human_ui");
    assert_eq!(proof["target_sha256"], digest);
    assert_eq!(proof["answers"][0]["result"], decision);
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.request_responses
        WHERE project_id=$1 AND request_id=$2 AND proof_id IS NOT NULL",
    )
    .bind(PROJECT)
    .bind(request["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(receipts, 1);
    let status = status(server, ticket).await;
    if decision == "approved" {
        assert_eq!(status, "done");
    } else {
        assert_ne!(status, "done");
    }
    let owner_read = format!(
        "/v1/projects/{PROJECT}/requests/{}",
        request["id"].as_str().unwrap()
    );
    json_response(server.get(&owner_read, owner), StatusCode::OK).await;
}

async fn refuse_wrong_candidate_digest(server: &Assembly, ticket: &str, answer: &Value) {
    let mut wrong = answer.clone();
    wrong["target_sha256"] = json!("0".repeat(64));
    let (denial, refusal) = wire(
        server
            .owner_command("human_request_answer", Some(PROJECT), &wrong)
            .await,
    )
    .await;
    assert_eq!(denial, StatusCode::CONFLICT);
    assert_eq!(refusal["error"]["code"], "TARGET_CHANGED");
    assert_eq!(status(server, ticket).await, "review");
}
