use super::batches::dispatch_review_batch;
use super::identity_fixture::PROJECT;
use super::scenarios::Case;
use checklist_domain::identity::{Audience, Origin};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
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
    let release = json!({
        "project_id":PROJECT,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["task"]["revision"],"reason":"Receipt fixture"
    });
    let (status, released) = command(&case, 0, &client, &base, "work_release", release).await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(case.status(&task).await, "queued");
    print_sample("work-authority-operation", &released);

    let args = ready_batch(&case).await;
    hold_operation_jobs(&case).await;
    let (status, accepted) = command(&case, 1, &client, &base, "batch_review_record", args).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(accepted["operation_id"], accepted["data"]["id"]);
    assert_eq!(accepted["data"]["state"], "queued");
    print_sample("batch-review-operation", &accepted);
    server.abort();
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

fn print_sample(contract: &str, data: &Value) {
    println!(
        "CHECKLIST_SCHEMA_SAMPLE {}",
        json!({"contract":contract,"data":data})
    );
}
