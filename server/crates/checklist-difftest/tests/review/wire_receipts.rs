#[path = "batch_hydration.rs"]
mod batch_hydration;

use super::batches::dispatch_review_batch;
use super::identity_fixture::PROJECT;
use super::scenarios::{Case, auth};
use checklist_domain::identity::{Audience, Origin};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn actual_work_authority_and_batch_review_wire_receipts() {
    let case = Case::new().await;
    let origin = Origin::parse("https://checklist.example").unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = case.fixture.registry(origin).routers().ordinary;
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();

    let task = case.task("Wire release").await;
    let claim = case.claim(&task, 0).await;
    let mut checkpoint = auth(&claim);
    checkpoint["project_id"] = json!(PROJECT);
    checkpoint["progress"] = json!("Receipt fixture checkpoint");
    let (status, checkpointed) =
        command(&case, 0, &client, &base, "work_checkpoint", checkpoint).await;
    assert_inline_work_authority(status, &checkpointed);
    let release = json!({
        "project_id":PROJECT,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["task"]["revision"],"reason":"Receipt fixture"
    });
    let (status, released) = command(&case, 0, &client, &base, "work_release", release).await;
    assert_inline_work_authority(status, &released);
    assert_eq!(case.status(&task).await, "queued");

    let args = ready_batch(&case).await;
    hold_operation_jobs(&case).await;
    let (status, accepted) = command(&case, 1, &client, &base, "batch_review_record", args).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(accepted["operation_id"], accepted["data"]["id"]);
    assert_eq!(accepted["data"]["state"], "queued");
    assert_sample("batch-review-operation", BATCH_REVIEW_CONTRACT, &accepted);
    // The Rust accepted envelope is not a work-authority receipt: no fallback hides it.
    assert!(!validator(WORK_AUTHORITY_CONTRACT).is_valid(&accepted));
    server.abort();
}

const WORK_AUTHORITY_CONTRACT: &str =
    include_str!("../../../../../contracts/work-authority-operation.schema.json");
const BATCH_REVIEW_CONTRACT: &str =
    include_str!("../../../../../contracts/batch-review-operation.schema.json");

/// The Rust server runs work authority inline: a succeeded reply with no operation ID.
fn assert_inline_work_authority(status: StatusCode, reply: &Value) {
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["command_outcome"], "succeeded", "{reply}");
    assert!(reply.get("operation_id").is_none(), "{reply}");
    assert_sample("work-authority-operation", WORK_AUTHORITY_CONTRACT, reply);
    let mut with_operation = reply.clone();
    with_operation["operation_id"] = reply["command_id"].clone();
    assert!(!validator(WORK_AUTHORITY_CONTRACT).is_valid(&with_operation));
}

fn validator(contract: &str) -> jsonschema::Validator {
    let schema: Value = serde_json::from_str(contract).unwrap();
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&schema)
        .unwrap()
}

/// Validate a real wire reply against its contract, then print it for
/// scripts/validate-wire-contracts.py.
fn assert_sample(name: &str, contract: &str, data: &Value) {
    if let Err(error) = validator(contract).validate(data) {
        panic!("{name} reply breaks its contract: {error}: {data}");
    }
    println!(
        "CHECKLIST_SCHEMA_SAMPLE {}",
        json!({"contract":name,"data":data})
    );
}

async fn command(
    case: &Case,
    agent: usize,
    client: &Client,
    base: &str,
    method: &str,
    args: Value,
) -> (StatusCode, Value) {
    let token = &case.agents[agent].access_token;
    let admission = case
        .fixture
        .service
        .mint(token, Audience::Agent)
        .await
        .unwrap();
    let response = client
        .post(format!("{base}/v1/commands/{method}"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", admission.proof())
        .body(args.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    (
        status,
        serde_json::from_str(&body).expect("wire receipt JSON"),
    )
}

async fn ready_batch(case: &Case) -> Value {
    let first = case.task("First wire batch member").await;
    let second = case.task("Second wire batch member").await;
    case.submit(&first, 0).await;
    case.submit(&second, 0).await;
    let (batch, dispatched) = dispatch_review_batch(case, &first, &second).await;
    let mut members = Vec::new();
    for claim in dispatched["claims"].as_array().unwrap() {
        members.push(case.pass_input(claim, 1).await);
    }
    json!({"project_id":PROJECT,"batch_id":batch["id"],"expected_revision":1,"members":members})
}

async fn hold_operation_jobs(case: &Case) {
    // Keep the disposable fixture's job queued so the real initial receipt is observable.
    sqlx::raw_sql("CREATE FUNCTION checklist.delay_wire_test_job() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN NEW.available_at := statement_timestamp() + interval '1 hour'; RETURN NEW; END; $$;
        CREATE TRIGGER delay_wire_test_job BEFORE INSERT ON checklist.worker_jobs
        FOR EACH ROW WHEN (NEW.kind = 'operation') EXECUTE FUNCTION checklist.delay_wire_test_job();")
        .execute(&case.fixture.pool).await.unwrap();
}
