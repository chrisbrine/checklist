pub(crate) use checklist_difftest_support::identity as identity_fixture;

use axum::http::StatusCode;
use checklist_domain::identity::{Digest, Origin};
use identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use tokio::net::TcpListener;

const ROUTE: &str = "/v1/commands/review_prepare";

#[checklist_test_pg::pg_test]
async fn assembled_owner_review_prepare_preserves_exact_independent_target() {
    let fixture = Fixture::new().await;
    seed_review(&fixture.pool).await;
    let (url, server) = serve(&fixture).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let input = json!({"project_id":PROJECT,"task_id":"ticket","review_request_id":"request",
        "target_manifest_id":"manifest","gate":"review","provider":"codex","expected_revision":4});
    let (status, payload) = call(&client, &fixture, &url, &input).await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let data = &payload["data"];
    assert_eq!(data["review_request"]["revision"], 4);
    assert_eq!(data["review_contract"]["manifest_id"], "manifest");
    assert_eq!(data["mode"], "copy_instruction");
    for field in ["launch_available", "session_connected", "claim_acquired"] {
        assert_eq!(data[field], false);
    }
    let instruction = data["instruction"].as_str().unwrap();
    assert!(instruction.contains("independent non-contributor"));
    assert!(instruction.contains("\"target_manifest_id\":\"manifest\""));
    assert!(instruction.contains("\"review_request_id\":\"request\""));
    assert_task_context_open_requests(&client, &fixture, &url).await;
    assert_refusals(&client, &fixture, &url, input).await;
    let attempts: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.attempts")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(attempts, 0);
    server.abort();
}

async fn assert_task_context_open_requests(
    client: &reqwest::Client,
    fixture: &Fixture,
    url: &str,
) {
    let base = url.strip_suffix(ROUTE).unwrap();
    let response = client
        .get(format!(
            "{base}/v1/queries/task_context?project_id={PROJECT}&task_id=ticket"
        ))
        .bearer_auth(&fixture.owner.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let open = body["data"]["open_review_requests"].as_array().unwrap();
    assert_eq!(open.len(), 1, "{body}");
    assert_eq!(open[0]["id"], "request");
    assert_eq!(open[0]["review_request_id"], "request");
    assert_eq!(open[0]["manifest_id"], "manifest");
    assert_eq!(open[0]["target_manifest_id"], "manifest");
    assert_eq!(open[0]["gate"], "review");
    assert_eq!(open[0]["state"], "queued");
    assert_eq!(open[0]["revision"], 4);
}

async fn assert_refusals(client: &reqwest::Client, fixture: &Fixture, url: &str, input: Value) {
    for (field, value, code) in [
        ("project_id", json!(OTHER_PROJECT), "NOT_FOUND"),
        (
            "target_manifest_id",
            json!("old-manifest"),
            "REVIEW_TARGET_MISMATCH",
        ),
        ("expected_revision", json!(3), "REVISION_CONFLICT"),
        ("provider", json!("unapproved"), "POLICY_DENIED"),
    ] {
        let mut changed = input.clone();
        changed[field] = value;
        let (status, payload) = call(client, fixture, url, &changed).await;
        assert!(status.is_client_error(), "{status} {payload}");
        assert_eq!(payload["error"]["code"], code, "{payload}");
    }
    sqlx::query(
        "UPDATE checklist.review_requests SET state='active' WHERE project_id=$1 AND id='request'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, payload) = call(client, fixture, url, &input).await;
    assert!(status.is_client_error());
    assert_eq!(payload["error"]["code"], "REVIEW_ALREADY_ACTIVE");
}

async fn call(
    client: &reqwest::Client,
    fixture: &Fixture,
    url: &str,
    args: &Value,
) -> (StatusCode, Value) {
    let response = client
        .post(url)
        .bearer_auth(&fixture.owner.access_token)
        .header("content-type", "application/json")
        .body(args.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status();
    (
        status,
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap(),
    )
}

async fn serve(fixture: &Fixture) -> (String, tokio::task::JoinHandle<()>) {
    let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}{ROUTE}", listener.local_addr().unwrap());
    let job = tokio::spawn(async move {
        axum::serve(listener, registry.routers().ordinary)
            .await
            .unwrap();
    });
    (endpoint, job)
}

async fn seed_review(pool: &PgPool) {
    let mut db = pool.begin().await.unwrap();
    for statement in [
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'work','ID-E1',1,'Work')",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'review',1,'Review','review',1)",
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
         VALUES($1,'ticket','ID-1',1,'work','review','Prepared review','work','ready')",
    ] {
        sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
    }
    let decision = "Recorded implementation evidence";
    let evidence = json!({"kind":"decision","decision":{"text":decision,"sha256":Digest::hash(decision.as_bytes())},
        "artifact_refs":[],"acceptance_evidence":[]});
    let digest = Digest::canonical(&evidence).unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES($1,'manifest',1,'ticket',$2,1,now(),$3)",
    ).bind(PROJECT).bind(digest.as_bytes())
     .bind(json!({"evidence":evidence,"required_gates":["review"]}))
     .execute(&mut *db).await.unwrap();
    for statement in [
        "UPDATE checklist.tickets SET current_manifest_id='manifest' WHERE project_id=$1 AND id='ticket'",
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,closed_at)
         VALUES($1,'old-request',1,'ticket','manifest','review','superseded',now()-interval '1 minute',now())",
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,'request',4,'ticket','manifest','review','queued',now())",
    ] {
        sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
    }
    db.commit().await.unwrap();
}
