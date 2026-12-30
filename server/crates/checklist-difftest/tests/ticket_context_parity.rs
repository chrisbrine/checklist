//! Owner full ticket context through the assembled HTTP routes.

#[path = "ticket_context_parity/context_versions.rs"]
mod context_versions;
#[path = "ticket_context_parity/eligibility.rs"]
mod eligibility;
#[path = "ticket_context_parity/eligibility_guards.rs"]
mod eligibility_guards;
#[path = "ticket_context_parity/eligibility_harness.rs"]
mod eligibility_harness;
#[path = "ticket_context_parity/eligibility_mcp.rs"]
mod eligibility_mcp;
#[path = "ticket_context_parity/eligibility_membership.rs"]
mod eligibility_membership;
#[path = "ticket_context_parity/eligibility_rework.rs"]
mod eligibility_rework;
#[path = "ticket_context_parity/eligibility_rework_evidence.rs"]
mod eligibility_rework_evidence;
#[path = "ticket_context_parity/eligibility_rework_guards.rs"]
mod eligibility_rework_guards;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "object_support/offline.rs"]
mod offline_objects;
#[path = "ticket_context_parity/retained_inspection.rs"]
mod retained_inspection;
#[path = "ticket_context_parity/worker.rs"]
mod worker;

use axum::{Json, http::Extensions, response::IntoResponse};
use checklist_api_registry::registry::{Access, Config, Registry, deployment_routes};
use checklist_domain::identity::Origin;
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};

const TASK: &str = "context-ticket";

#[checklist_test_pg::pg_test]
fn owner_full_ticket_context_uses_existing_deployment_routes() {
    let routes = deployment_routes().unwrap();
    for path in [
        "/v1/projects/{project_id}/tickets/{task_id}/context",
        "/v1/queries/task_context",
    ] {
        assert!(routes.iter().any(|route| {
            route.method == "GET" && route.path == path && route.access == Access::Client
        }));
    }
}

#[tokio::test]
async fn owner_request_response_links_require_unique_exact_retained_notes() {
    let fixture = Fixture::new().await;
    seed_ticket(&fixture, PROJECT).await;
    seed_ticket(&fixture, OTHER_PROJECT).await;
    sqlx::raw_sql(include_str!("ticket_context_parity/responses.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let read = |project| {
        client
            .get(
                url.join(&format!("v1/projects/{project}/requests/request"))
                    .unwrap(),
            )
            .bearer_auth(owner)
    };
    let response = read(PROJECT).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let result = &response["data"];
    let request = if result["request"].is_object() {
        &result["request"]
    } else {
        result
    };
    let responses = request["responses"].as_array().unwrap();
    assert_eq!(responses[0]["continuation_message_id"], "legacy-note");
    assert!(responses[1]["continuation_message_id"].is_null());
    assert!(request["continuation_message_id"].is_null());
    assert_eq!(
        read(OTHER_PROJECT).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        read(PROJECT).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    server.abort();
}

#[checklist_test_pg::pg_test]
async fn owner_full_ticket_context_pages_and_fences_exact_records() {
    let fixture = Fixture::new().await;
    seed(&fixture).await;
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let first = page(&client, &url, owner, PROJECT, TASK, None).await;
    assert_eq!(
        first["collections"]["attempts"].as_array().unwrap().len(),
        49
    );
    assert_eq!(
        first["collections"]["checkpoints"][0]["attempt_id"],
        "attempt-50"
    );
    assert!(
        !first["collections"]["attempts"]
            .to_string()
            .contains("internal-field")
    );
    let cursor = first["next_history_cursor"].as_str().unwrap();
    let last = page(&client, &url, owner, PROJECT, TASK, Some(cursor)).await;
    assert_eq!(
        last["collections"]["human_requests"][0]["latest_response_id"],
        "response"
    );
    assert_eq!(last["collections"]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(last["collections"]["manifests"][0]["id"], "target");
    assert_eq!(
        last["collections"]["reviews"][0]["final_report"],
        "Fixture report"
    );
    assert_eq!(last["collections"]["findings"][0]["state"], "waived");
    assert_eq!(
        last["collections"]["finding_resolutions"][0]["finding_id"],
        "finding"
    );
    assert_eq!(
        last["collections"]["source_executions"][0]["id"],
        "undated-source"
    );
    assert!(last["collections"]["source_executions"][0]["created_at"].is_null());
    assert_eq!(last["has_more_records"], false);
    assert!(last["next_history_cursor"].is_null());
    let other = page(&client, &url, owner, OTHER_PROJECT, TASK, None).await;
    assert_eq!(other["collections"]["attempts"][0]["id"], "foreign-attempt");
    refused(
        &client,
        &url,
        owner,
        OTHER_PROJECT,
        cursor,
        StatusCode::CONFLICT,
    )
    .await;
    check_fences(&fixture, &client, &url, cursor).await;
    server.abort();
}

async fn check_fences(fixture: &Fixture, client: &Client, url: &Url, cursor: &str) {
    let owner = &fixture.owner.access_token;
    sqlx::query(
        "UPDATE checklist.attempts SET revision=revision+1 WHERE project_id=$1 AND id='attempt-50'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    refused(client, url, owner, PROJECT, cursor, StatusCode::CONFLICT).await;
    let fresh = page(client, url, owner, PROJECT, TASK, None).await;
    let cursor = fresh["next_history_cursor"].as_str().unwrap();
    sqlx::query("UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&fixture.pool)
        .await
        .unwrap();
    refused(client, url, owner, PROJECT, cursor, StatusCode::CONFLICT).await;
    let refreshed = page(client, url, owner, PROJECT, TASK, None).await;
    let cursor = refreshed["next_history_cursor"].as_str().unwrap();
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    refused(client, url, owner, PROJECT, cursor, StatusCode::CONFLICT).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    refused(client, url, owner, PROJECT, cursor, StatusCode::FORBIDDEN).await;
}

#[checklist_test_pg::pg_test]
async fn owner_review_history_keeps_only_exact_retained_report_objects() {
    let fixture = Fixture::new().await;
    seed(&fixture).await;
    sqlx::raw_sql(include_str!("ticket_context_parity/review_report.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let owner = &fixture.owner.access_token;
    let first = page(&client, &url, owner, PROJECT, TASK, None).await;
    let cursor = first["next_history_cursor"].as_str().unwrap();
    let last = page(&client, &url, owner, PROJECT, TASK, Some(cursor)).await;
    let reports = last["collections"]["reviews"][0]["evidence_refs"]
        .as_array()
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["artifact_id"], "review-report");
    assert_eq!(reports[0]["object_version"], 1);
    assert_eq!(reports[0]["size"], 10);
    assert_eq!(reports[0]["name"], "Exact retained report");
    refused(
        &client,
        &url,
        owner,
        OTHER_PROJECT,
        cursor,
        StatusCode::CONFLICT,
    )
    .await;
    sqlx::query("UPDATE checklist.attachments SET details=details||'{\"author_session_id\":\"different-reviewer\"}' WHERE project_id=$1 AND id='review-report'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    refused(&client, &url, owner, PROJECT, cursor, StatusCode::CONFLICT).await;
    let fresh = page(&client, &url, owner, PROJECT, TASK, None).await;
    let later = fresh["next_history_cursor"].as_str().unwrap();
    let last = page(&client, &url, owner, PROJECT, TASK, Some(later)).await;
    assert_eq!(
        last["collections"]["reviews"][0]["evidence_refs"],
        json!([])
    );
    server.abort();
}

async fn serve(fixture: &Fixture) -> (Client, Url, tokio::task::JoinHandle<()>) {
    let (_, wakes) = tokio::sync::watch::channel(());
    let config = Config {
        pool: fixture.pool.clone(),
        store: fixture.store.clone(),
        identity: fixture.service.clone(),
        verifier: [42; 32],
        cursor_key: [31; 32],
        key_version: 1,
        origin: Origin::parse("https://identity.example").unwrap(),
        transfer_origin: None,
        objects: None,
    };
    let registry = Registry::new(
        config,
        wakes,
        |_, v| Json(v.clone()).into_response(),
        |_, v| v.to_owned().into_response(),
        reserve_unused,
    );
    serve_router(registry.routers().ordinary).await
}

async fn serve_router(router: axum::Router) -> (Client, Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (Client::builder().no_proxy().build().unwrap(), url, server)
}

fn reserve_unused(_: &Extensions, _: usize) -> Option<tokio::sync::OwnedSemaphorePermit> {
    None
}

fn request(
    client: &Client,
    url: &Url,
    owner: &str,
    project: &str,
    task: &str,
    cursor: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut url = url
        .join(&format!("v1/projects/{project}/tickets/{task}/context"))
        .unwrap();
    url.query_pairs_mut().append_pair("detail_level", "full");
    if let Some(cursor) = cursor {
        url.query_pairs_mut().append_pair("history_cursor", cursor);
    }
    client.get(url).bearer_auth(owner)
}

async fn page(
    client: &Client,
    url: &Url,
    owner: &str,
    project: &str,
    task: &str,
    cursor: Option<&str>,
) -> Value {
    let response = request(client, url, owner, project, task, cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    body["data"].clone()
}

async fn refused(
    client: &Client,
    url: &Url,
    owner: &str,
    project: &str,
    cursor: &str,
    expected: StatusCode,
) {
    let response = request(client, url, owner, project, TASK, Some(cursor))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    if expected == StatusCode::CONFLICT {
        assert!(response.text().await.unwrap().contains("CURSOR_RESET"));
    }
}

async fn seed(fixture: &Fixture) {
    for project in [PROJECT, OTHER_PROJECT] {
        seed_ticket(fixture, project).await;
    }
    sqlx::raw_sql(include_str!("ticket_context_parity/records.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
}

async fn seed_ticket(fixture: &Fixture, project: &str) {
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Fixture')")
        .bind(project).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) VALUES($1,'queued',1,'Queued','queued',1)")
        .bind(project).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
        VALUES($1,$2,'ID-1',1,'epic','queued','Fixture ticket','work','ready')")
        .bind(project).bind(TASK).execute(&fixture.pool).await.unwrap();
}
