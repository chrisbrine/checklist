//! Explicit continuation of the exact reservation across an HTTP reconnect.
#[path = "grant.rs"]
mod grant;
pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "quota.rs"]
mod quota;

use axum::{Json, http::StatusCode, response::IntoResponse, routing::head};
use checklist_api_registry::registry::{
    Access, Config, ObjectServices, Registry, deployment_routes,
};
use checklist_domain::identity::{Audience, Digest, Origin, Permission};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use checklist_store_identity::Credentials;
use checklist_store_runtime::media_intake::MediaObjects;
use identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_ID, PROJECT, RECOVERY_TEST_KEY, machine_approval,
    native_binding, sign_command,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

const ROUTE: &str = "/v1/projects/{project_id}/uploads/{upload_id}/reissue";

#[checklist_test_pg::pg_test]
fn upload_reissue_is_a_client_post_in_the_deployment_manifest() {
    let matches = deployment_routes()
        .unwrap()
        .into_iter()
        .filter(|route| route.path == ROUTE)
        .collect::<Vec<_>>();
    assert_eq!(matches.len(), 1);
    assert_eq!(
        (matches[0].method, matches[0].access),
        ("POST", Access::Client)
    );
}

#[tokio::test]
async fn upload_reissue_uses_original_reservation_and_rejects_foreign_scope() {
    let h = Harness::start().await;
    let first = h.reserve_owner().await;
    let original = first.upload();
    let replacement = succeed(
        h.reissue(PROJECT, original, &first.selector, &h.fixture.owner)
            .await,
    );
    assert_eq!(
        replacement["reservation_command_id"],
        first.selector["reservation_command_id"]
    );
    for field in [
        "upload_id",
        "object_id",
        "object_version",
        "size",
        "sha256",
        "expires_at",
    ] {
        assert!(replacement["data"][field] == first.data[field], "{field}");
    }
    assert!(replacement["data"]["transfer"]["url"].is_string());
    assert!(replacement["data"]["transfer"]["url"] != first.data["transfer"]["url"]);
    assert_eq!(h.grants(original).await, 2);
    assert_eq!(h.reservations().await, 1);
    assert!(!h.journal_has_handle(&first).await);

    refused(
        h.reissue(OTHER_PROJECT, original, &first.selector, &h.fixture.owner)
            .await,
        StatusCode::NOT_FOUND,
    );
    let second = h.reserve_owner().await;
    refused(
        h.reissue(PROJECT, second.upload(), &first.selector, &h.fixture.owner)
            .await,
        StatusCode::NOT_FOUND,
    );
    let foreign = h.agent().await;
    refused(
        h.reissue(PROJECT, original, &first.selector, &foreign)
            .await,
        StatusCode::NOT_FOUND,
    );
    assert_eq!(h.grants(original).await, 2);
    assert_eq!(h.grants(second.upload()).await, 1);
}

#[checklist_test_pg::pg_test]
async fn upload_reissue_refuses_changed_or_used_reservations() {
    let h = Harness::start().await;
    let first = h.reserve_owner().await;
    let upload = first.upload();
    for (field, incorrect) in [
        ("object_version", json!(2)),
        ("sha256", json!(Digest::hash(b"changed bytes"))),
    ] {
        let mut changed = first.selector.clone();
        changed[field] = incorrect;
        refused(
            h.reissue(PROJECT, upload, &changed, &h.fixture.owner).await,
            StatusCode::PRECONDITION_FAILED,
        );
    }
    h.note_admitted_put(upload).await;
    refused(
        h.reissue(PROJECT, upload, &first.selector, &h.fixture.owner)
            .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(upload).await, 1);

    let changed = h.reserve_owner().await;
    h.change_original_digest(changed.upload()).await;
    refused(
        h.reissue(
            PROJECT,
            changed.upload(),
            &changed.selector,
            &h.fixture.owner,
        )
        .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(changed.upload()).await, 1);

    let unchanged = h.reserve_owner().await;
    h.fence_original_grant().await;
    refused(
        h.reissue(
            PROJECT,
            unchanged.upload(),
            &unchanged.selector,
            &h.fixture.owner,
        )
        .await,
        StatusCode::CONFLICT,
    );
    assert_eq!(h.grants(unchanged.upload()).await, 1);
}

#[checklist_test_pg::pg_test]
async fn upload_reissue_refuses_changed_or_trashed_ticket_reservations() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let mut input = reserve_args();
    input["task_id"] = json!("upload-ticket");
    let reservation = h.reserve_owner_with(&input).await;
    let reply = h
        .reissue(
            PROJECT,
            reservation.upload(),
            &reservation.selector,
            &h.fixture.owner,
        )
        .await;
    assert!(succeed(reply)["data"]["transfer"]["url"].is_string());
    assert_eq!(h.grants(reservation.upload()).await, 2);

    h.edit_ticket(false).await;
    h.refused_without_new_grant(&reservation, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
    h.edit_ticket(true).await;
    h.refused_without_new_grant(&reservation, StatusCode::NOT_FOUND, "NOT_FOUND")
        .await;
}

#[checklist_test_pg::pg_test]
async fn enrolled_worker_reissues_only_its_own_exact_reservation() {
    let h = Harness::start().await;
    let agent = h.agent().await;
    let admission = h
        .fixture
        .service
        .mint(&agent.access_token, Audience::Agent)
        .await
        .unwrap();
    let command = admission.command_id.to_string();
    let request = h
        .request("uploads", PROJECT, &agent)
        .header("checklist-command-id", &command)
        .header("checklist-command-admission", admission.proof());
    let first = Reservation::read(&command, send(request, &reserve_args()).await);
    let exact = succeed(
        h.reissue(PROJECT, first.upload(), &first.selector, &agent)
            .await,
    );
    assert!(exact["data"]["transfer"]["url"] != first.data["transfer"]["url"]);
    assert_eq!(exact["data"]["object_id"], first.data["object_id"]);
    assert_eq!(h.grants(first.upload()).await, 2);
}

#[checklist_test_pg::pg_test]
async fn interrupted_capture_replaces_only_the_proven_missing_reservation_when_quota_is_full() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (input, abandoned) = h.fill_capture_quota().await;
    h.note_admitted_put(abandoned.upload()).await;
    h.assert_capture_at_quota(&input).await;
    h.note_ended_put(abandoned.upload()).await;
    quota::age(&h, &[abandoned.upload()], 10).await;
    h.assert_capture_at_quota(&input).await;
    assert_eq!(h.reservations().await, 4);
    quota::age(&h, &[abandoned.upload()], 120).await;
    let replacement = h.reserve_owner_with(&input).await;
    assert_ne!(replacement.upload(), abandoned.upload());
    assert_ne!(replacement.data["object_id"], abandoned.data["object_id"]);
    assert_ne!(
        replacement.data["object_series_id"],
        abandoned.data["object_series_id"]
    );
    assert_eq!(h.reservations().await, 5);
    h.refused_without_new_grant(&abandoned, StatusCode::CONFLICT, "UPLOAD_REISSUE_REFUSED")
        .await;
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.uploads WHERE id=$1")
        .bind(abandoned.upload())
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap();
    assert_eq!(state, "expired");
}

#[checklist_test_pg::pg_test]
async fn interrupted_capture_recovers_staged_bytes_at_quota_before_commit_admission() {
    let h = Harness::start().await;
    h.seed_ticket().await;
    let (input, abandoned) = h.fill_capture_quota().await;
    h.note_admitted_put(abandoned.upload()).await;
    h.staging_present.store(true, Ordering::Relaxed);
    h.assert_capture_at_quota(&input).await;
    h.note_ended_put(abandoned.upload()).await;
    quota::age(&h, &[abandoned.upload()], 10).await;

    let mut changed = input.clone();
    changed["sha256"] = json!(Digest::hash(b"different capture"));
    h.assert_capture_at_quota(&changed).await;
    let (_, reply) = h.owner_reservation(&input).await;
    let fresh = succeed(reply)["data"].clone();
    assert_eq!(fresh["upload_id"], json!(abandoned.upload()));
    assert_eq!(fresh["object_id"], abandoned.data["object_id"]);
    assert_eq!(fresh["staged_recovery"], true);
    assert!(fresh.get("transfer").is_none());
    assert_eq!(h.grants(abandoned.upload()).await, 1);
    assert_eq!(h.reservations().await, 4);

    h.edit_ticket(false).await;
    h.assert_capture_at_quota(&input).await;
}

struct Reservation {
    data: Value,
    selector: Value,
}

impl Reservation {
    fn read(command: &str, reply: (StatusCode, Value)) -> Self {
        let data = succeed(reply)["data"].clone();
        assert!(data["transfer"]["url"].is_string());
        let selector = json!({"reservation_command_id":command,
            "object_version":data["object_version"],"sha256":data["sha256"]});
        Self { data, selector }
    }

    fn upload(&self) -> Uuid {
        self.data["upload_id"].as_str().unwrap().parse().unwrap()
    }
}

fn reserve_args() -> Value {
    let bytes = b"fixture media upload";
    json!({"kind":"media","name":"clip.txt","size":bytes.len(),"sha256":Digest::hash(bytes)})
}

struct Harness {
    fixture: Fixture,
    endpoint: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
    staging_present: Arc<AtomicBool>,
}

fn staging_head(observed: &AtomicBool) -> StatusCode {
    match observed.load(Ordering::Relaxed) {
        true => StatusCode::OK,
        false => StatusCode::NOT_FOUND,
    }
}

impl Harness {
    async fn start() -> Self {
        let fixture = Fixture::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let staging_present = Arc::new(AtomicBool::new(false));
        let observed = staging_present.clone();
        let app = assembled_router(&fixture, &endpoint)
            .route("/managed-fixture", head(|| async { StatusCode::OK }))
            .route("/managed-fixture/", head(|| async { StatusCode::OK }))
            .route(
                "/managed-fixture/{*key}",
                head(move || async move { staging_head(&observed) }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = checklist_difftest_support::https::loopback_client();
        Self { fixture, endpoint, client, server, staging_present }
    }
}

#[path = "harness.rs"]
mod harness;
use harness::{assembled_router, refused, send, succeed};
