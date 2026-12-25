//! CL-886 (f-2): request-driven resumable operations (`review_evidence_add` and
//! `batch_review_record`) return their stored interrupted receipt when overtaken by a removal,
//! never a bare `OPERATION_INTERRUPTED` classified as `definitive: true` ("did not apply").

use super::batch::submit_review_ticket;
use super::{
    Assembly, CAPS, Credentials, PROJECT, StatusCode, Value, binding, claim_authority, data, json,
    json_response, seed_project, send, start_triage, wire, worker_intent,
};

pub(super) async fn interrupted_report_and_batch_return_unknown_recoverable_receipts() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut caps = CAPS.to_vec();
    caps.extend(["batch_prepare", "batch_claim", "batch_review_record"]);
    let (key, machine) = server.machine(&caps).await;
    let mut lead_bind = binding("worker", "cl886-lead", &caps);
    lead_bind.roles.insert("orchestrator".into());
    let lead = server.enroll(&machine, &key, &lead_bind).await;
    let reviewer = server
        .enroll(&machine, &key, &binding("reviewer", "cl886-reviewer", &caps))
        .await;
    let triage = start_triage(&server, &lead, "CL-886 batch", "start batch triage").await;
    let triage_id = triage["id"].as_str().unwrap();
    let tickets = [
        submit_review_ticket(&server, &lead, "CL-886 report member").await,
        submit_review_ticket(&server, &lead, "CL-886 batch member").await,
    ];
    let (batch, claims) = prepare_and_claim_batch(&server, &reviewer, triage_id, &tickets).await;

    let evidence = verify_interrupted_review_evidence(&server, &reviewer, &claims[0]).await;
    verify_interrupted_batch_review(&server, &reviewer, &batch, &claims, &tickets, &evidence).await;
}

async fn prepare_and_claim_batch(
    server: &Assembly,
    reviewer: &Credentials,
    triage_id: &str,
    tickets: &[String; 2],
) -> (Value, Vec<Value>) {
    let mut selections = Vec::new();
    for ticket in tickets {
        selections.push(
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object('task_id',t.id,'expected_revision',t.revision,
                    'review_request_id',q.id,'target_manifest_id',q.manifest_id,'gate',q.gate)
                 FROM checklist.tickets t
                 JOIN checklist.review_requests q ON q.project_id=t.project_id AND q.task_id=t.id
                   AND q.manifest_id=t.current_manifest_id
                 WHERE t.project_id=$1 AND t.id=$2 AND q.gate='review'",
            )
            .bind(PROJECT)
            .bind(ticket)
            .fetch_one(&server.db.pool)
            .await
            .unwrap(),
        );
    }
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let batch = data(
        worker_intent(
            server,
            reviewer,
            "batch_prepare",
            &json!({"triage_id":triage_id,"expected_revision":rev,"phase":"review","tasks":selections}),
        )
        .await,
        "prepare batch",
    )
    .await;
    let claim_args = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],"policy_revision":batch["policy_revision"]});
    let claimed = data(
        worker_intent(server, reviewer, "batch_claim", &claim_args).await,
        "claim batch",
    )
    .await;
    (batch, claimed["claims"].as_array().unwrap().clone())
}

async fn verify_interrupted_review_evidence(
    server: &Assembly,
    reviewer: &Credentials,
    claim: &Value,
) -> Value {
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.bump_removal_on_report_upload() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             UPDATE checklist.project_removal_fences SET epoch = epoch + 1 WHERE project_id = 'project-identity';
             RETURN NEW;
         END; $$;
         CREATE TRIGGER bump_removal_on_report_upload AFTER INSERT ON checklist.uploads
         FOR EACH ROW WHEN (NEW.capability = 'review_evidence_add')
         EXECUTE FUNCTION checklist.bump_removal_on_report_upload();",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();

    const BODY: &str = "Report bytes staged before an overtaking removal.";
    let mut report = claim_authority(claim);
    report["title"] = json!("Interrupted report");
    report["body"] = json!(BODY);
    let admission = server.mint(reviewer).await;
    let (status, reply) = wire(
        send(server.command("review_evidence_add", Some(PROJECT), &report, reviewer, &admission))
            .await,
    )
    .await;
    assert_interrupted_unknown_receipt(status, &reply, &admission.id.to_string());
    let uploads: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.uploads WHERE capability='review_evidence_add'")
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert!(uploads >= 1, "early upload reservation must have committed");

    sqlx::raw_sql(
        "DROP TRIGGER bump_removal_on_report_upload ON checklist.uploads;
         DROP FUNCTION checklist.bump_removal_on_report_upload();",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();
    let recovered = data(
        send(server.command("review_evidence_add", Some(PROJECT), &report, reviewer, &admission))
            .await,
        "replay recovers interrupted report upload",
    )
    .await;
    let sha = checklist_domain::identity::Digest::hash(BODY.as_bytes()).to_string();
    assert_eq!(recovered["sha256"], sha);
    json!({"artifact_id": recovered["id"], "sha256": sha})
}

async fn verify_interrupted_batch_review(
    server: &Assembly,
    reviewer: &Credentials,
    batch: &Value,
    claims: &[Value],
    tickets: &[String; 2],
    evidence: &Value,
) {
    let mut second_report = claim_authority(&claims[1]);
    second_report["title"] = json!("Second member report");
    second_report["body"] = json!("Second member verified cleanly.");
    let second = data(
        worker_intent(server, reviewer, "review_evidence_add", &second_report).await,
        "attach second member report",
    )
    .await;
    let evidence2 = json!({"artifact_id": second["id"], "sha256": second["sha256"]});
    let members = vec![
        pass_member(server, reviewer, &claims[0], &tickets[0], evidence).await,
        pass_member(server, reviewer, &claims[1], &tickets[1], &evidence2).await,
    ];
    let verdicts = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],"members":members});
    sqlx::raw_sql(
        "CREATE FUNCTION checklist.bump_removal_on_batch_start() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             UPDATE checklist.project_removal_fences SET epoch = epoch + 1 WHERE project_id = NEW.project_id;
             RETURN NEW;
         END; $$;
         CREATE TRIGGER bump_removal_on_batch_start AFTER UPDATE OF state ON checklist.operations
         FOR EACH ROW WHEN (NEW.state = 'running' AND NEW.method = 'batch_review_record')
         EXECUTE FUNCTION checklist.bump_removal_on_batch_start();",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();

    let admission = server.mint(reviewer).await;
    let (status, reply) = wire(
        send(server.command("batch_review_record", Some(PROJECT), &verdicts, reviewer, &admission))
            .await,
    )
    .await;
    assert_interrupted_unknown_receipt(status, &reply, &admission.id.to_string());

    sqlx::raw_sql(
        "DROP TRIGGER bump_removal_on_batch_start ON checklist.operations;
         DROP FUNCTION checklist.bump_removal_on_batch_start();",
    )
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (status, recovered) = wire(
        send(server.command("batch_review_record", Some(PROJECT), &verdicts, reviewer, &admission))
            .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["command_outcome"], "succeeded", "{recovered}");
}

async fn pass_member(
    server: &Assembly,
    reviewer: &Credentials,
    claim: &Value,
    ticket: &str,
    evidence: &Value,
) -> Value {
    let req = claim["review_request_id"].as_str().unwrap();
    let manifest = claim["manifest_id"].as_str().unwrap();
    let ctx = format!("/v1/projects/{PROJECT}/review-requests/{req}/context");
    let (_, context) = json_response(
        server.get_query(
            &ctx,
            reviewer,
            &[("task_id", ticket), ("target_manifest_id", manifest), ("gate", "review")],
        ),
        StatusCode::OK,
    )
    .await;
    let contract = &context["data"]["review_contract"];
    let satisfied = |family| {
        contract[family]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| json!({"requirement_id":row["id"],"result":"pass","rationale":"Verified.","evidence_refs":[evidence]}))
            .collect::<Vec<_>>()
    };
    let mut member = claim_authority(claim);
    member["review_request_id"] = json!(req);
    member["target_manifest_id"] = json!(manifest);
    member["gate"] = json!("review");
    member["verdict"] = json!("pass");
    member["checks"] = json!([]);
    member["review_assessment"] = json!({
        "contract_sha256": contract["sha256"],
        "target_manifest_id": manifest,
        "acceptance": satisfied("acceptance"),
        "project_requirements": satisfied("project_requirements"),
        "evidence_refs": [evidence],
        "instruction_coverage": contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed": true,
        "additional_requirements": [],
    });
    member
}

fn assert_interrupted_unknown_receipt(status: StatusCode, reply: &Value, command_id: &str) {
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["command_id"], command_id, "{reply}");
    assert!(reply["operation_id"].is_string(), "{reply}");
    assert_eq!(reply["command_outcome"], "unknown", "{reply}");
    assert_eq!(reply["error"]["code"], "OPERATION_INTERRUPTED", "{reply}");
    assert_eq!(reply["error"]["details"]["recoverable"], true, "{reply}");
    assert_eq!(reply["reconciliation"]["outcome"], "uncertain", "{reply}");
    assert_eq!(reply["reconciliation"]["definitive"], false, "{reply}");
    assert_eq!(
        reply["reconciliation"]["next_read"]["tool"],
        "command_status",
        "{reply}"
    );
}
