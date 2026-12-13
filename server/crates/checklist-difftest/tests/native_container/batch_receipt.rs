//! CL-610: a settled batch_review_record operation reads back through every
//! receipt route (HTTP and MCP) with its result or a documented refusal.
use super::{Case, Credentials, PROJECT, work};
use checklist_api::base::receipt::{BATCH_RECEIPT_BYTES, batch_read_with};
use checklist_domain::identity::{Audience, Digest};
use checklist_store_admission::Admission;
use reqwest::StatusCode;
use serde_json::{Value, json};

const REPORT: &[u8] = b"Fixture reviewer report.";

struct Batch {
    reviewer: Credentials,
    admission: Admission,
    args: Value,
    reply: Value,
}

/// Every applicable pinned decision enters each member's review contract.
async fn pin_decisions(case: &Case, decisions: usize) {
    let pins: Vec<String> = (0..decisions)
        .map(|n| format!("{n}:{}", "d".repeat(60_000)))
        .collect();
    sqlx::query("UPDATE checklist.projects SET details=details||jsonb_build_object('pinned_decisions',$2::jsonb)
                 WHERE id=$1")
        .bind(PROJECT).bind(json!(pins)).execute(&case.fixture.pool).await.unwrap();
}

async fn submitted_tickets(case: &Case, tickets: &[String]) -> String {
    let triage = case
        .http
        .call(
            &case.fixture,
            &case.root,
            "triage_orchestrate",
            json!({"project_id":PROJECT,"action":"start","name":"Batch receipt"}),
        )
        .await;
    let evidence = json!([{"item":0,"limitation":"Synthetic fixture item."}]);
    for ticket in tickets {
        work::seed_ticket(case, PROJECT, ticket, "queued").await;
        sqlx::query(
            "UPDATE checklist.tickets SET details=details||'{\"acceptance\":[\"Decided.\"]}'
                     WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(ticket)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
        let claim = case
            .http
            .call(
                &case.fixture,
                &case.root,
                "work_claim",
                json!({"project_id":PROJECT,"task_id":ticket,"expected_revision":1}),
            )
            .await;
        case.http.call(&case.fixture, &case.root, "work_submit", json!({
            "project_id":PROJECT,"task_id":ticket,"expected_revision":claim["task"]["revision"],
            "attempt_id":claim["id"],"claim_token":claim["claim_token"],"acceptance_revision":1,
            "acceptance_evidence":evidence,
            "evidence_manifest":{"kind":"decision","decision":{"text":"Synthetic exact decision"}}
        })).await;
    }
    triage["id"].as_str().unwrap().to_owned()
}

async fn selections(case: &Case, tickets: &[String]) -> Vec<Value> {
    let mut rows = Vec::new();
    for ticket in tickets {
        rows.push(sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object(
            'task_id',t.id,'expected_revision',t.revision,'review_request_id',q.id,
            'target_manifest_id',q.manifest_id,'gate',q.gate) FROM checklist.tickets t
            JOIN checklist.review_requests q ON q.project_id=t.project_id AND q.task_id=t.id
              AND q.manifest_id=t.current_manifest_id WHERE t.project_id=$1 AND t.id=$2 AND q.gate='review'")
            .bind(PROJECT).bind(ticket).fetch_one(&case.fixture.pool).await.unwrap());
    }
    rows
}

async fn triage_revision(case: &Case, triage: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

/// Seed one available managed reviewer report owned by this review claim.
async fn reviewer_report(case: &Case, reviewer: &Credentials, claim: &Value) -> Value {
    let object = uuid::Uuid::new_v4();
    let sha = Digest::hash(REPORT).to_string();
    sqlx::query(
        "WITH object AS (INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,
            revision,object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
          VALUES($3,$3,$1,$2,'attachment',1,1,'fixture',$3::text,'report.txt',$5,decode($4,'hex'),
            'available',now(),now())),
         link AS (INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,
            project_id,ticket_id,active) VALUES($3,'attachment',$3::text,'original',$1,$2,true))
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,
            availability,sha256,size,details)
         VALUES($1,$3::text,1,$2,$3::text,'report.txt','managed','available',decode($4,'hex'),$5,
            jsonb_build_object('author',$6::text,'author_session_id',$6::text,'origin','reviewer',
              'evidence_class','reviewer_report','review_object_id',$3::text,
              'review_attempt_id',$7::text,'target_manifest_id',$8::text))",
    )
    .bind(PROJECT).bind(claim["task_id"].as_str().unwrap()).bind(object).bind(&sha)
    .bind(REPORT.len() as i64).bind(&reviewer.issuer_id)
    .bind(claim["id"].as_str().unwrap()).bind(claim["manifest_id"].as_str().unwrap())
    .execute(&case.fixture.pool).await.unwrap();
    json!({"artifact_id":object.to_string(),"sha256":sha})
}

async fn pass_verdict(case: &Case, reviewer: &Credentials, claim: &Value) -> Value {
    let evidence = reviewer_report(case, reviewer, claim).await;
    let path = format!(
        "/v1/projects/{PROJECT}/review-requests/{}/context?task_id={}&target_manifest_id={}&gate=review",
        claim["review_request_id"].as_str().unwrap(),
        claim["task_id"].as_str().unwrap(),
        claim["manifest_id"].as_str().unwrap()
    );
    let (status, context) = case.http.get(reviewer, &path).await;
    assert_eq!(status, StatusCode::OK, "{context}");
    let contract = &context["data"]["review_contract"];
    let task = format!(
        "/v1/queries/task_context?project_id={PROJECT}&task_id={}",
        claim["task_id"].as_str().unwrap()
    );
    let (status, task) = case.http.get(reviewer, &task).await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let rows = |family: &str| -> Vec<Value> {
        contract[family]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                json!({"requirement_id":row["id"],
            "result":"pass","rationale":"Inspected.","evidence_refs":[evidence]})
            })
            .collect()
    };
    json!({"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "review_request_id":claim["review_request_id"],"target_manifest_id":claim["manifest_id"],
        "gate":"review","verdict":"pass","checks":[],"direction_cursor":task["data"]["direction_cursor"],
        "review_assessment":{"contract_sha256":contract["sha256"],"target_manifest_id":claim["manifest_id"],
            "acceptance":rows("acceptance"),"project_requirements":rows("project_requirements"),
            "evidence_refs":[evidence],"instruction_coverage":contract["project_instruction_refs"],
            "all_applicable_project_requirements_assessed":true,"additional_requirements":[]}})
}

/// Publish one passing verdict per member; `decisions` sizes each contract.
async fn publish(case: &Case, count: usize, decisions: usize) -> Batch {
    let tickets: Vec<String> = (0..count).map(|n| format!("batch-receipt-{n}")).collect();
    let triage = submitted_tickets(case, &tickets).await;
    pin_decisions(case, decisions).await;
    let reviewer = case.independent_reviewer().await;
    let batch = case.http.call(&case.fixture, &reviewer, "batch_prepare", json!({
        "project_id":PROJECT,"triage_id":triage,"expected_revision":triage_revision(case, &triage).await,
        "phase":"review","tasks":selections(case, &tickets).await,
    })).await;
    let claimed = case
        .http
        .call(
            &case.fixture,
            &reviewer,
            "batch_claim",
            json!({
                "project_id":PROJECT,"batch_id":batch["id"],"expected_revision":batch["revision"],
                "policy_revision":batch["policy_revision"],
            }),
        )
        .await;
    let mut members = Vec::new();
    for claim in claimed["claims"].as_array().unwrap() {
        members.push(pass_verdict(case, &reviewer, claim).await);
    }
    let args = json!({"project_id":PROJECT,"batch_id":batch["id"],
        "expected_revision":batch["revision"],"members":members});
    let admission = case
        .fixture
        .service
        .mint(&reviewer.access_token, Audience::Agent)
        .await
        .unwrap();
    let (status, reply) = record(case, &reviewer, &args, &admission).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    Batch {
        reviewer,
        admission,
        args,
        reply,
    }
}

async fn record(
    case: &Case,
    reviewer: &Credentials,
    args: &Value,
    admission: &Admission,
) -> (StatusCode, Value) {
    let path = "/v1/commands/batch_review_record";
    case.http
        .admitted_post(reviewer, path, args, admission)
        .await
}

/// Read the settled operation back through every receipt route.
async fn read_back(case: &Case, batch: &Batch) -> Vec<(&'static str, Value)> {
    let operation = batch.reply["operation_id"].as_str().expect("operation id");
    let command = batch.reply["command_id"].as_str().unwrap();
    let mut replies = vec![("command reply", batch.reply.clone())];
    let path = format!("/v1/operations/{operation}?project_id={PROJECT}");
    let (status, reply) = case.http.get(&batch.reviewer, &path).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    replies.push(("HTTP operation", reply));
    let (status, reply) = record(case, &batch.reviewer, &batch.args, &batch.admission).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    replies.push(("HTTP replay", reply));
    for (tool, args) in [
        (
            "operation_get",
            json!({"project_id":PROJECT,"operation_id":operation}),
        ),
        (
            "operation_wait",
            json!({"project_id":PROJECT,"operation_id":operation,"timeout_seconds":0}),
        ),
        (
            "command_status",
            json!({"project_id":PROJECT,"command_id":command}),
        ),
    ] {
        replies.push((
            tool,
            case.http.mcp(&batch.reviewer, tool, &args, json!({})).await,
        ));
    }
    let mut replay = batch.args.clone();
    replay["command_id"] = json!(command);
    let meta = json!({"checklist/command-admission":batch.admission.proof()});
    let reply = case
        .http
        .mcp(&batch.reviewer, "batch_review_record", &replay, meta)
        .await;
    replies.push(("MCP replay", reply));
    replies
}

fn assert_settled<'a>(label: &str, reply: &'a Value, count: usize) -> &'a Vec<Value> {
    assert!(reply.get("error").is_none(), "{label}: {}", trim(reply));
    assert_eq!(
        reply["command_outcome"],
        "succeeded",
        "{label}: {}",
        trim(reply)
    );
    let results = reply["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), count, "{label}");
    for row in results {
        assert_eq!(row["verdict"], "pass", "{label}");
        assert_eq!(row["completion"]["completed"], true, "{label}");
        assert!(
            row["task_id"].is_string() && row["id"].is_string(),
            "{label}"
        );
    }
    results
}

fn trim(value: &Value) -> String {
    value.to_string().chars().take(600).collect()
}

pub(super) async fn small_batch_receipt_returns_the_full_result() {
    let case = Case::new("codex", false, false).await;
    let batch = publish(&case, 2, 1).await;
    for (label, reply) in read_back(&case, &batch).await {
        let results = assert_settled(label, &reply, 2);
        assert!(reply["data"].get("result_bounded").is_none(), "{label}");
        for row in results {
            assert!(row["review_assessment"]["contract"].is_object(), "{label}");
            assert!(row.get("omitted_fields").is_none(), "{label}");
        }
    }
}

pub(super) async fn large_batch_receipt_is_bounded_on_every_route() {
    let case = Case::new("codex", false, false).await;
    // Ten members, each embedding a 840 KB review contract: about 8.4 MB of
    // settled data. Its MCP reply (data plus quoted text) exceeds 16 MiB.
    let batch = publish(&case, 10, 14).await;
    for (label, reply) in read_back(&case, &batch).await {
        assert!(reply.to_string().len() <= BATCH_RECEIPT_BYTES, "{label}");
        let results = assert_settled(label, &reply, 10);
        for row in results {
            assert_eq!(row["omitted_fields"], json!(OMITTED), "{label}");
            assert!(
                OMITTED.iter().all(|field| row.get(field).is_none()),
                "{label}"
            );
        }
        let marker = &reply["data"]["result_bounded"];
        assert_eq!(marker["reason"], "result_too_large", "{label}");
        assert_eq!(marker["omitted_fields"], json!(OMITTED), "{label}");
        assert_eq!(marker["read_with"], batch_read_with(), "{label}");
    }
    assert_omitted_fields_read_back(&case, &batch).await;
}

/// The member fields a bounded batch_review_record receipt leaves out.
const OMITTED: [&str; 2] = ["review_assessment", "review_requirement_snapshot"];

/// The submitted assessment fields that the recorded verdict keeps verbatim.
const SUBMITTED: [&str; 8] = [
    "contract_sha256",
    "target_manifest_id",
    "acceptance",
    "project_requirements",
    "evidence_refs",
    "instruction_coverage",
    "additional_requirements",
    "all_applicable_project_requirements_assessed",
];

/// Each read named in `read_with` returns what the bounded reply omitted:
/// batch_get each member's outcome, and task_context (detail_level full)
/// each omitted field of that member's recorded verdict.
async fn assert_omitted_fields_read_back(case: &Case, batch: &Batch) {
    let args = json!({"project_id":PROJECT,"batch_id":batch.args["batch_id"]});
    let read = case
        .http
        .mcp(&batch.reviewer, "batch_get", &args, json!({}))
        .await;
    let outcomes = read["outcomes"].as_array().expect("member outcomes");
    let results = batch.reply["data"]["results"].as_array().unwrap();
    assert_eq!(outcomes.len(), results.len(), "{}", trim(&read));
    for row in results {
        let outcome = outcomes.iter().find(|o| o["task_id"] == row["task_id"]);
        let outcome = outcome.expect("outcome of every member");
        assert_eq!(outcome["accepted"], true, "{}", trim(outcome));
        assert_eq!(outcome["completed"], true, "{}", trim(outcome));
        assert_eq!(outcome["accepted_verdict_ids"], json!([row["id"]]));
        assert_recorded_verdict(case, batch, row).await;
    }
}

async fn assert_recorded_verdict(case: &Case, batch: &Batch, row: &Value) {
    let members = batch.args["members"].as_array().unwrap();
    let member = members
        .iter()
        .find(|m| m["review_request_id"] == row["review_request_id"])
        .expect("submitted member");
    let args = json!({"project_id":PROJECT,"task_id":row["task_id"],"detail_level":"full"});
    let read = case
        .http
        .mcp(&batch.reviewer, "task_context", &args, json!({}))
        .await;
    let records = read["records"].as_array().expect("recorded verdicts");
    let record = records.iter().find(|r| r["id"] == row["id"]);
    let record = record.expect("the member's recorded verdict");
    let assessment = &record["review_assessment"];
    for field in SUBMITTED {
        let submitted = &member["review_assessment"][field];
        assert_eq!(&assessment[field], submitted, "{}: {field}", row["task_id"]);
    }
    let contract = assessment["contract"].as_object().expect("full contract");
    assert!(contract.values().any(|v| v.to_string().len() > 512 * 1024));
    let snapshot = &record["review_requirement_snapshot"];
    assert_eq!(snapshot["project_id"], PROJECT);
    assert!(snapshot["sha256"].as_str().is_some_and(|s| s.len() == 64));
    assert!(!snapshot["requirement"].is_null());
}
