//! CL-591: the web's live-project bound, and pairing that races project creation.

use super::fixtures::{Fixture, PROJECT, sign_command};
use super::net::{self, Http, body};
use super::reader;
use checklist_domain::identity::encode_secret;
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};
use checklist_store_core::Error;
use checklist_store_identity::browser::BrowserGrantChange;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{net::TcpListener, sync::Semaphore};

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

fn grants(ids: &[String], capabilities: &[BrowserCapability]) -> Vec<BrowserGrantChange> {
    ids.iter()
        .map(|id| BrowserGrantChange {
            project_id: id.clone(),
            capabilities: capabilities.to_vec(),
            expected_generation: None,
        })
        .collect()
}

async fn seed_projects(f: &Fixture, prefix: &str, count: usize) -> Vec<String> {
    let ids: Vec<String> = (0..count).map(|n| format!("{prefix}-{n:02}")).collect();
    for id in &ids {
        seed_project(&mut f.pool.acquire().await.unwrap(), id).await;
    }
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

/// One operator request names at most 32 projects, but a reader may hold more:
/// the web reads its newest 32 instead of refusing the reader.
#[tokio::test]
async fn reader_with_more_live_grants_than_the_bound_still_reads() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let ids = seed_projects(&f, "bound-project", BROWSER_PROJECT_LIMIT + 1).await;
    let mut scope = reader.set_scope(1);
    scope.projects = grants(&ids, &BrowserCapability::ALL);
    let refused = f.service.set_browser_reader_scope(&f.operator, scope).await;
    assert!(
        matches!(refused, Err(Error::InvalidInput)),
        "33 projects in one request"
    );
    let mut scope = reader.set_scope(1);
    scope.projects = grants(&ids[1..], &BrowserCapability::ALL);
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    assert_eq!(
        visible(&f, &reader).await.len(),
        BROWSER_PROJECT_LIMIT,
        "33 live grants, 32 read"
    );
}

/// Newer projects without `events_read` never push the reader's streamable
/// project out of the visible 32, so its event stream keeps its scope.
#[tokio::test]
async fn streamable_projects_stay_within_the_visible_bound() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let ids = seed_projects(&f, "newer-project", BROWSER_PROJECT_LIMIT).await;
    let mut scope = reader.set_scope(1);
    scope.projects = grants(&ids, &[BrowserCapability::ProjectsRead]);
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    let grants = visible(&f, &reader).await;
    assert_eq!(grants.len(), BROWSER_PROJECT_LIMIT);
    let kept = grants.iter().find(|(id, _)| id == PROJECT);
    assert!(kept.is_some_and(|(_, caps)| caps.contains(&BrowserCapability::EventsRead)));
}

/// Pairing takes the project creation lock, so it waits for a creation in
/// flight and then grants that project too.
#[tokio::test]
async fn pairing_waits_for_a_concurrent_project_creation() {
    let f = Fixture::new().await;
    let mut creation = f.pool.begin().await.unwrap();
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *creation)
        .await
        .unwrap();
    seed_project(&mut creation, "racing-project").await;
    let commit_later = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        creation.commit().await.unwrap();
        Instant::now()
    };
    let pair = async { (reader::enroll_all(&f).await, Instant::now()) };
    let (committed_at, (reader, paired_at)) = tokio::join!(commit_later, pair);
    assert!(
        paired_at >= committed_at,
        "pairing finished while the creation held the lock"
    );
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.project_grants WHERE issuer_id=$1 AND project_id='racing-project')",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(granted);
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

/// A project the owner creates appears in an earlier reader's GET /v1/projects.
#[tokio::test]
async fn owner_created_project_appears_in_the_readers_project_list() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let (http, _running) = Http::start(&f).await;
    let project = owner_create(&f, "Owner web parity").await;
    let request = http.browser_request(&http.gateway, Method::GET, "/v1/projects", &reader);
    let listed = body(request).await;
    let ids: Vec<&str> = listed["data"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|project| project["id"].as_str())
        .collect();
    assert!(
        ids.contains(&project.as_str()) && ids.contains(&PROJECT),
        "{listed}"
    );
}
