//! Proof, preflight and submission by the resumed worker, then an independent review by a
//! session that never contributed, ending with the ticket Done (CL-663 step f).

use crate::suite_pass36_worker_resume::agent::Agent;
use crate::suite_pass36_worker_resume::board::{Board, ProofBytes};
use crate::suite_pass36_worker_resume::identity_fixture::PROJECT;
use crate::suite_pass36_worker_resume::resume::Recovered;
use crate::suite_pass36_worker_resume::start::Ticket;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

const REPORT: &[u8] = b"# Replay check\n\nInterrupted flows resume from the last checkpoint \
and report how long they were stopped. 14 replay cases passed.\n";

/// The submitted target an independent reviewer works on.
pub(crate) struct Submitted {
    manifest: String,
    request: String,
}

/// Attach managed proof, preflight it read-only and submit exactly what preflight assembled.
pub(crate) async fn submit(
    board: &Board,
    (worker, caller): (&mut Agent, &Credentials),
    ticket: &Ticket,
    claim: &Recovered,
) -> Submitted {
    worker.phase("f proof");
    let proof = ProofBytes {
        name: "replay-check.md",
        bytes: REPORT,
    };
    let (attachment, sha) = board.attach_proof(caller, worker, &ticket.id, proof).await;
    worker.decide(
        &format!("managed attachment sha256 {sha}"),
        "Assemble the submission",
    );
    let draft = prepare(worker, ticket, claim, (&attachment, &sha)).await;
    let mut draft = draft;
    let checked = worker
        .ok(
            "work_validate",
            json!({"project_id": PROJECT, "operation": "work_submit", "payload": draft}),
        )
        .await;
    let verdict = (&checked["valid"], &checked["mutates_state"]);
    assert_eq!(verdict, (&json!(true), &json!(false)), "{checked}");
    worker.decide(
        "valid true, mutates_state false",
        "Submit the validated draft",
    );
    draft["project_id"] = json!(PROJECT);
    let submitted = worker.ok("work_submit", draft).await;
    let data = &submitted["data"];
    let manifest = data["manifest_id"].as_str().unwrap().to_owned();
    let request = data["review_request_ids"][0].as_str().unwrap().to_owned();
    worker.decide(
        "manifest and review request created",
        "Hand off to an independent reviewer",
    );
    Submitted { manifest, request }
}

/// Preflight read-only: no blockers remain; the worker maps its proof to every acceptance
/// item that preflight could not map on its own, and adds its claim token.
async fn prepare(
    worker: &mut Agent,
    ticket: &Ticket,
    claim: &Recovered,
    (attachment, sha): (&str, &str),
) -> Value {
    let task = json!({"project_id": PROJECT, "task_id": ticket.id});
    let prepared = worker.ok("work_submit_prepare", task).await;
    assert_eq!(
        prepared["target"]["attempt_id"],
        claim.attempt.as_str(),
        "{prepared}"
    );
    let blockers = &prepared["blockers"];
    assert_eq!(
        blockers["blocking_requests"],
        json!([]),
        "answered request no longer blocks"
    );
    assert_eq!(
        blockers["unresolved_directions"],
        json!([]),
        "addressed direction"
    );
    let uncertain = prepared["uncertain_matches"].to_string();
    assert!(uncertain.contains(attachment), "{prepared}");
    let missing = prepared["missing_proof"].as_array().unwrap();
    assert_eq!(
        missing.len(),
        3,
        "every item, including the changed one: {prepared}"
    );
    worker.decide(
        "no blockers; proof found but item mapping ambiguous for 3 items",
        "Cite the replay report for each acceptance item, then validate",
    );
    let cited = json!([{"kind": "attachment", "attachment_id": attachment, "sha256": sha}]);
    let mut draft = prepared["draft_submission"].clone();
    for row in draft["acceptance_evidence"].as_array_mut().unwrap() {
        row["evidence_refs"] = cited.clone();
    }
    draft["claim_token"] = json!(claim.token);
    draft
}

/// A contributor cannot review; a never-involved session claims from one `my_work` read,
/// assesses every row with its own evidence and passes the ticket to Done.
pub(crate) async fn review(
    board: &Board,
    contributor: &mut Agent,
    ticket: &Ticket,
    target: &Submitted,
) {
    self_review_refused(contributor, ticket, target).await;
    let caller = board.session("w36-reviewer").await;
    let mut reviewer = board.connect("reviewer", &caller);
    reviewer.phase("f review");
    let view = reviewer
        .ok(
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": false}),
        )
        .await;
    let next = &view["recommended_next_step"]["next_action"];
    assert_eq!(
        next["arguments"]["review_request_id"],
        target.request.as_str(),
        "{view}"
    );
    reviewer.decide(
        "eligible review with exact claim arguments",
        "Claim the review",
    );
    let claim = reviewer.ok("work_claim", next["arguments"].clone()).await;
    assert_eq!(
        reviewer.reads(),
        1,
        "one scoped read before independent review claim"
    );
    assert_eq!(claim["data"]["phase"], "review", "{claim}");
    reviewer.decide("active review claim", "Attach its own review report");
    record_pass(&mut reviewer, ticket, &claim["data"]).await;
    let done = reviewer
        .ok(
            "task_get",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    assert_eq!(done["status_category"], "done", "{done}");
    reviewer.decide("status Done", "Finished");
}

/// The worker that submitted cannot claim its own review.
async fn self_review_refused(contributor: &mut Agent, ticket: &Ticket, target: &Submitted) {
    contributor.phase("f self-review");
    let task = json!({"project_id": PROJECT, "task_id": ticket.id});
    let current = contributor.ok("task_get", task).await;
    contributor.decide(
        "current revision",
        "Try to claim the review of its own submission",
    );
    let own = json!({"project_id": PROJECT, "task_id": ticket.id, "phase": "review",
        "review_request_id": target.request, "target_manifest_id": target.manifest,
        "gate": "review", "policy_revision": 1, "expected_revision": current["revision"]});
    let refused = contributor.refused("work_claim", own).await;
    assert_eq!(refused["code"], "REVIEW_INDEPENDENCE", "{refused}");
    contributor.decide(
        &format!("refused {}", refused["code"].as_str().unwrap_or_default()),
        "Leave the review to a non-contributor",
    );
}

/// Own evidence, the assessment template, a read-only preflight, then the pass verdict.
async fn record_pass(reviewer: &mut Agent, ticket: &Ticket, claim: &Value) {
    let token = &claim["claim_token"];
    let report = json!({"project_id": PROJECT, "attempt_id": claim["id"], "claim_token": token,
        "title": "Independent review of replay resume",
        "body": "Read the replay report and the manifest; each acceptance item holds."});
    let evidence = reviewer.ok("review_evidence_add", report).await;
    reviewer.decide("review report attached", "Fill the assessment template");
    let template = reviewer
        .ok(
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": ticket.id}),
        )
        .await;
    let rows = template["draft_review"]["review_assessment"]["acceptance"]
        .as_array()
        .map(Vec::len);
    assert_eq!(
        rows,
        Some(3),
        "the changed acceptance is assessed: {template}"
    );
    reviewer.decide(
        "template: 3 acceptance rows, no token",
        "Pass every row on the report",
    );
    let filled = assess(&template, token, &evidence["data"]);
    let preflight = json!({"project_id": PROJECT, "operation": "review_record", "payload": filled});
    let checked = reviewer.ok("work_validate", preflight).await;
    let verdict = (&checked["valid"], &checked["mutates_state"]);
    assert_eq!(verdict, (&json!(true), &json!(false)), "{checked}");
    reviewer.decide("verdict payload valid, nothing written", "Record the pass");
    let recorded = reviewer.ok("review_record", filled).await;
    assert_eq!(recorded["data"]["verdict"], "pass", "{recorded}");
    reviewer.decide("verdict pass", "Confirm the ticket is Done");
}

/// The template's draft review with every row passed on the reviewer's own evidence.
fn assess(template: &Value, token: &Value, evidence: &Value) -> Value {
    let cited = json!([{"artifact_id": evidence["id"], "sha256": evidence["sha256"]}]);
    let mut draft = template["draft_review"].clone();
    draft["claim_token"] = token.clone();
    draft["verdict"] = json!("pass");
    draft["final_report"] = json!("Independent review: every acceptance item holds.");
    draft["checks"] =
        json!([{"name": "replay_review", "result": "passed", "evidence_refs": cited}]);
    draft["findings"] = json!([]);
    draft["inspected_images"] = json!([]);
    let assessment = &mut draft["review_assessment"];
    assessment["evidence_refs"] = cited.clone();
    assessment["all_applicable_project_requirements_assessed"] = json!(true);
    assessment["additional_requirements"] = json!([{"requirement": "Resume never repeats a finished step",
        "source": "review", "result": "pass", "rationale": "Replay report shows no repeated step",
        "evidence_refs": cited}]);
    for section in ["acceptance", "project_requirements"] {
        let rows = assessment[section].as_array_mut().into_iter().flatten();
        for row in rows {
            row["result"] = json!("pass");
            row["rationale"] = json!("Checked against the attached replay report.");
            row["evidence_refs"] = cited.clone();
        }
    }
    draft
}
