//! CL-591, CL-592, and CL-1032: unified owner-derived browser project visibility
//! (zero separate browser_reader project_grants), the 2,048 live-project bound,
//! and live parity with projects created before or after pairing.

use super::fixtures::{Fixture, PROJECT, sign_command};
use super::net::{self, Http, body};
use super::reader;
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability, encode_secret};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

async fn seed_project(db: &mut PgConnection, id: &str) {
    for sql in [
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,$1,'PP','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *db).await.unwrap();
    }
}

async fn seed_projects(f: &Fixture, prefix: &str, count: usize) -> Vec<String> {
    let ids: Vec<String> = (0..count).map(|n| format!("{prefix}-{n:04}")).collect();
    super::many::seed_projects(f, &ids, &ids).await;
    ids
}

/// The reader's visible grants as (project, capabilities).
async fn visible(f: &Fixture, reader: &reader::Reader) -> Vec<(String, Vec<BrowserCapability>)> {
    let (_tx, read) = f
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    read.grants()
        .iter()
        .map(|grant| (grant.project_id.clone(), grant.capabilities.clone()))
        .collect()
}

/// When the installation holds more than 2,048 active projects, the web reads
/// its newest 2,048 with full owner capabilities and zero separate browser rows.
#[tokio::test]
async fn reader_with_more_live_projects_than_the_bound_still_reads() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let _ids = seed_projects(&f, "bound-project", BROWSER_PROJECT_LIMIT + 1).await;
    let grants = visible(&f, &reader).await;
    assert_eq!(grants.len(), BROWSER_PROJECT_LIMIT);
    assert!(
        grants
            .iter()
            .all(|(_, caps)| caps == &BrowserCapability::ALL)
    );
}

/// A project inserted directly or concurrently becomes visible to an already
/// paired reader as soon as its transaction commits, with zero browser_reader
/// rows in `checklist.project_grants`.
#[tokio::test]
async fn newly_committed_project_is_immediately_visible_without_separate_grant() {
    let f = Fixture::new().await;
    let reader = reader::enroll_all(&f).await;
    let mut tx = f.pool.begin().await.unwrap();
    seed_project(&mut tx, "racing-project").await;
    tx.commit().await.unwrap();

    let grants = visible(&f, &reader).await;
    assert!(
        grants
            .iter()
            .any(|(id, caps)| id == "racing-project" && caps == &BrowserCapability::ALL)
    );
    let separate_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(separate_rows, 0);
}

/// The owner's signed project_create, sent to the native command route.
async fn owner_create(f: &Fixture, name: &str) -> String {
    let args = json!({"name":name,"key_prefix":"OWP"});
    let signed = sign_command(f, "project_create", None, &args).await;
    let admission = signed.mutation();
    let bytes = checklist_api_registry::registry::BOUNDED_RAW_BYTES;
    let routes = net::fixture_registry(f, None).routers();
    let router = routes
        .ordinary
        .layer(axum::Extension(Arc::new(Semaphore::new(bytes))));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/commands/project_create",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let signature = encode_secret(signed.headers.signature.as_bytes());
    let challenge = signed.headers.challenge_id.to_string();
    let proof = String::from(admission.admission.unwrap());
    let request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(url)
        .bearer_auth(&f.owner.access_token)
        .header("checklist-device-id", &signed.headers.device_id)
        .header("checklist-challenge-id", challenge)
        .header("checklist-signature", signature)
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", proof)
        .header("content-type", "application/json");
    let raw = request
        .body(args.to_string())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&raw).unwrap();
    server.abort();
    reply["data"]["id"]
        .as_str()
        .expect("owner project_create")
        .to_owned()
}

/// A project the owner creates appears in an earlier reader's GET /v1/projects
/// and matches /v1/owner/web/v1/projects identically.
#[tokio::test]
async fn owner_created_project_appears_in_the_readers_project_list() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let (http, _running) = Http::start(&f).await;
    let project = owner_create(&f, "Owner web parity").await;
    let request = http.browser_request(&http.gateway, Method::GET, "/v1/projects", &reader);
    let listed = body(request).await;
    let owner_listed = body(
        http.native
            .get(format!("{}/v1/owner/web/v1/projects", http.url))
            .bearer_auth(&f.owner.access_token),
    )
    .await;
    let ids = |doc: &Value| -> Vec<String> {
        doc["data"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|project| project["id"].as_str().map(str::to_owned))
            .collect()
    };
    let web_ids = ids(&listed);
    assert!(
        web_ids.iter().any(|id| id == &project) && web_ids.iter().any(|id| id == PROJECT),
        "{listed}"
    );
    assert_eq!(web_ids, ids(&owner_listed));
}
