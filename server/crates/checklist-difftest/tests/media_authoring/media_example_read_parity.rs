//! Exact historical owner media evidence against the scoped HTTP routes.
pub(crate) use checklist_difftest_support::identity as identity_fixture;

use axum::{Router, extract::State, http::StatusCode, response::IntoResponse, routing::get};
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::media_authoring::sha256;
use checklist_object_operations::backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer};
use checklist_store_media_authoring::{self as media, Record};
use checklist_store_media_decisions::build_manifest;
use checklist_store_runtime::media_intake::{MediaIntake, MediaObjects};
use futures_util::FutureExt;
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT, RECOVERY_TEST_KEY};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Notify, task::JoinHandle};
use uuid::Uuid;

const LEASE: &str = "/v1/commands/media_example_read_lease";
const RELEASE: &str = "/v1/commands/media_example_read_release";
const ORIGIN: &str = "https://example-reader.test";
const BUCKET: &str = "fixture-managed";
const CONTENT: &[u8] = b"retained winning original";
const TARGET: &str = "published-target";
const DECISION: &str = "accepted-decision";

#[checklist_test_pg::pg_test]
fn media_readers_are_registered_once_as_client_posts() {
    let routes = deployment_routes().unwrap();
    for path in ["/v1/commands/media_original_read", LEASE, RELEASE] {
        let entries = routes
            .iter()
            .filter(|route| route.path == path)
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].method, entries[0].access),
            ("POST", Access::Client)
        );
    }
}

#[tokio::test]
async fn accepted_winner_lease_and_caller_bound_release() {
    let h = Harness::new().await;
    let mut losing = h.arguments();
    losing["reference_id"] = json!(h.loser);
    rejected(h.post(LEASE, losing).await, "ORIGINAL_CLEANED");
    let lease = granted(h.post(LEASE, h.arguments()).await);
    assert_eq!(lease["reference_id"], json!(h.winner));
    assert_eq!(lease["attachment"]["object_version"], 3);
    assert_eq!(lease["attachment"]["sha256"], sha256(CONTENT));
    assert!(
        lease["transfer"]["url"]
            .as_str()
            .unwrap()
            .starts_with(ORIGIN),
        "the handle must address the transfer edge"
    );
    let id = lease["lease_id"].as_str().unwrap();
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.storage_holds WHERE id=$1 AND object_id=$2",
    )
    .bind(id)
    .bind(h.winner)
    .fetch_one(&h.db.pool)
    .await
    .unwrap();
    assert_eq!(details["media_example"]["decision_id"], DECISION);
    assert_eq!(details["media_example"]["winner_id"], "winner");
    assert_eq!(details["media_example"]["target_id"], TARGET);
    assert_release(&h, id).await;
}

#[checklist_test_pg::pg_test]
async fn media_example_refuses_foreign_reversed_and_unverified_originals() {
    let h = Harness::new().await;
    let mut foreign = h.arguments();
    foreign["project_id"] = json!(OTHER_PROJECT);
    rejected(h.post(LEASE, foreign).await, "NOT_FOUND");

    h.content.return_bad_bytes.notify_one();
    rejected(h.post(LEASE, h.arguments()).await, "ORIGINAL_CLEANED");
    reverse(&h.db.pool).await;
    rejected(h.post(LEASE, h.arguments()).await, "MEDIA_BASIS_CHANGED");
    assert_no_hold(&h.db.pool).await;
}

#[checklist_test_pg::pg_test]
async fn media_example_rechecks_decision_after_reading_exact_bytes() {
    let h = Harness::new().await;
    assert_change_during_read(&h, reverse(&h.db.pool)).await;
}

#[checklist_test_pg::pg_test]
async fn media_example_rechecks_type_adoption_after_reading_exact_bytes() {
    let h = Harness::new().await;
    let adopt = async {
        let mut db = h.db.pool.begin().await.unwrap();
        checklist_store_core::lock_project_work(&mut db, PROJECT)
            .await
            .unwrap();
        let mut media_type = media::get_record(&mut db, PROJECT, media::TYPE, "type")
            .await
            .unwrap();
        media_type.body["adopted_revision_id"] = json!("type-v2");
        media::replace_head(&mut db, &mut media_type).await.unwrap();
        db.commit().await.unwrap();
    };
    assert_change_during_read(&h, adopt).await;
}

async fn assert_change_during_read(h: &Harness, mutate: impl Future<Output = ()>) {
    h.content.pause_read.notify_one();
    let request = h.post(LEASE, h.arguments());
    let mutation = async {
        h.content.started.notified().await;
        mutate.await;
        h.content.finish.notify_one();
    };
    let (reply, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(request, mutation)
    })
    .await
    .unwrap();
    rejected(reply, "MEDIA_BASIS_CHANGED");
    assert_no_hold(&h.db.pool).await;
}

async fn assert_release(h: &Harness, id: &str) {
    rejected(
        h.post(RELEASE, json!({"project_id":OTHER_PROJECT,"lease_id":id}))
            .await,
        "NOT_FOUND",
    );
    let admission = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
         SELECT $1,id,clock_timestamp(),clock_timestamp()+interval '30 seconds'
         FROM checklist.transfer_grants WHERE hold_id=$2",
    )
    .bind(admission)
    .bind(id)
    .execute(&h.db.pool)
    .await
    .unwrap();

    let release = json!({"project_id":PROJECT,"lease_id":id});
    let closing = granted(h.post(RELEASE, release.clone()).await);
    assert_eq!(
        closing,
        json!({"state":"active","closed":true,"lease_id":id})
    );
    let expired: bool = sqlx::query_scalar(
        "SELECT expires_at<clock_timestamp() FROM checklist.transfer_grants WHERE hold_id=$1",
    )
    .bind(id)
    .fetch_one(&h.db.pool)
    .await
    .unwrap();
    assert!(expired);
    sqlx::query(
        "UPDATE checklist.transfer_admissions SET edge_ended_at=clock_timestamp(),
         proxy_ended_at=clock_timestamp(),finished_at=clock_timestamp() WHERE id=$1",
    )
    .bind(admission)
    .execute(&h.db.pool)
    .await
    .unwrap();
    let released = granted(h.post(RELEASE, release.clone()).await);
    assert_eq!(released["state"], "released");
    assert_eq!(granted(h.post(RELEASE, release).await), released);

    let other = granted(h.post(LEASE, h.arguments()).await);
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&h.db.pool).await.unwrap();
    let stale = h
        .post(
            RELEASE,
            json!({"project_id":PROJECT,"lease_id":other["lease_id"]}),
        )
        .await;
    rejected(stale, "NOT_FOUND");
}

async fn reverse(pool: &PgPool) {
    let mut db = pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    let mut item = media::get_record(&mut db, PROJECT, media::ITEM, "item")
        .await
        .unwrap();
    item.body["last_decision_id"] = Value::Null;
    media::replace_head(&mut db, &mut item).await.unwrap();
    db.commit().await.unwrap();
}

async fn assert_no_hold(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.storage_holds")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

fn granted((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"].clone()
}

fn rejected((status, body): (StatusCode, Value), code: &str) {
    assert!(status.is_client_error(), "{status} {body}");
    assert_eq!(body["error"]["code"], code, "{body}");
}

#[derive(Default)]
struct Bytes {
    pause_read: Notify,
    return_bad_bytes: Notify,
    started: Notify,
    finish: Notify,
}

async fn get_object(State(bytes): State<Arc<Bytes>>) -> impl IntoResponse {
    if bytes.pause_read.notified().now_or_never().is_some() {
        bytes.started.notify_one();
        bytes.finish.notified().await;
    }
    let mut content = CONTENT.to_vec();
    if bytes.return_bad_bytes.notified().now_or_never().is_some() {
        content[0] ^= 1;
    }
    (
        [(axum::http::header::ETAG, "\"fixture-version-3\"")],
        content,
    )
}

#[path = "media_example_read_seed.rs"]
mod seed;
use seed::Harness;
