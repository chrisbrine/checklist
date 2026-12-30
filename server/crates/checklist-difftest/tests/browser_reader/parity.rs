//! CL-591, CL-592, and CL-1032: unified owner-derived browser project visibility
//! (zero separate browser_reader project_grants), the 2,048 live-project bound,
//! and live parity with projects created before or after pairing.

use super::fixtures::{Fixture, Key, OTHER_PROJECT, PROJECT, pair, sign_command};
use super::net::{self, Http, body};
use super::reader;
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, EnrollmentPurpose, KeyPurpose,
    encode_secret,
};
use checklist_store_runtime::identity::Credentials;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

pub(super) async fn seed_project(db: &mut PgConnection, id: &str) {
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
#[checklist_test_pg::pg_test]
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
#[checklist_test_pg::pg_test]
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
pub(super) async fn owner_create(f: &Fixture, name: &str) -> String {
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
#[checklist_test_pg::pg_test]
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

pub(super) async fn approve_owner_device(
    f: &Fixture,
    issuer_id: &str,
) -> (Key, checklist_store_runtime::identity::ApprovedEnrollment) {
    let key = Key::new();
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let target = key.target(issuer_id, KeyPurpose::OwnerSigning);
    let args = json!({"purpose": purpose, "target": target, "machine": null});
    let signed = sign_command(f, "POST /v1/auth/owner/enrollments", None, &args).await;
    let (_, approval) = f
        .service
        .approve_enrollment(&f.owner.access_token, signed.mutation(), target, None, purpose)
        .await
        .unwrap();
    (key, approval.unwrap())
}

async fn enroll_owner_device(f: &Fixture, issuer_id: &str) -> Credentials {
    let (key, approved) = approve_owner_device(f, issuer_id).await;
    pair(&f.service, Audience::Owner, &approved, &key).await
}

async fn seed_pre_cutover_drift(f: &Fixture, second_id: &str, revoked_id: &str) {
    sqlx::query("DELETE FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT)
        .bind(second_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=now() WHERE id=$1")
        .bind(revoked_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.project_grants WHERE issuer_id=$1")
        .bind(revoked_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    seed_project(&mut tx, "revoked-grant-project").await;
    tx.commit().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities,revoked_at)
         VALUES ('revoked-grant-project',$1,1,'{}',now())",
    )
    .bind(second_id)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(super) async fn desktop_and_web_active_ids(
    f: &Fixture,
    second_token: &str,
    reader: &reader::Reader,
) -> [Vec<String>; 3] {
    let (_, a_read) = f.service.owner_web_snapshot(&f.owner.access_token).await.unwrap();
    let (_, b_read) = f.service.owner_web_snapshot(second_token).await.unwrap();
    let (_, w_read) = f
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    [&a_read, &b_read, &w_read].map(|read| {
        read.grants()
            .iter()
            .filter(|g| !g.project_archived)
            .map(|g| g.project_id.clone())
            .collect()
    })
}

/// CL-1032 AC1: reconciling an existing second live Desktop device missing a
/// historical project grant brings both Desktop devices and Web into exact parity,
/// without reviving a revoked Desktop issuer or an explicitly revoked grant.
#[checklist_test_pg::pg_test]
async fn two_desktop_devices_upgrade_reconciliation_matches_web() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let second = enroll_owner_device(&f, "second-desktop").await;
    let revoked = enroll_owner_device(&f, "revoked-desktop").await;
    let reader = reader::enroll_all(&f).await;
    seed_pre_cutover_drift(&f, &second.issuer_id, &revoked.issuer_id).await;

    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         SELECT p.id, i.id, 1, '{}'::jsonb
         FROM checklist.projects p
         CROSS JOIN checklist.issuer_bindings i
         JOIN checklist.identity_owner_state s ON s.principal = i.principal AND s.initialized
         WHERE i.kind = 'owner_device' AND i.revoked_at IS NULL
         ON CONFLICT (project_id, issuer_id) DO NOTHING",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let created = owner_create(&f, "Post-reconcile parity").await;

    let [a_ids, b_ids, w_ids] =
        desktop_and_web_active_ids(&f, &second.access_token, &reader).await;
    assert_eq!(a_ids, w_ids);
    assert!(b_ids.contains(&OTHER_PROJECT.to_owned()) && b_ids.contains(&created));
    let expected_b: Vec<String> =
        a_ids.into_iter().filter(|id| id != "revoked-grant-project").collect();
    assert_eq!(b_ids, expected_b, "reconciled desktop must match web minus explicit revocation");
    let revoked_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1 OR issuer_id=$2",
    )
    .bind(&revoked.issuer_id)
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(revoked_rows, 0, "revoked desktop and browser_reader must hold zero grant rows");
}
