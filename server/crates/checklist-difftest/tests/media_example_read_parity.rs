//! Exact historical owner media evidence against the scoped HTTP routes.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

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

#[test]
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

#[tokio::test]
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

#[tokio::test]
async fn media_example_rechecks_decision_after_reading_exact_bytes() {
    let h = Harness::new().await;
    assert_change_during_read(&h, reverse(&h.db.pool)).await;
}

#[tokio::test]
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

struct Server(String, JoinHandle<()>);

impl Server {
    async fn listen(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        Self(
            origin,
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.1.abort();
    }
}

struct Harness {
    db: Fixture,
    winner: Uuid,
    loser: Uuid,
    content: Arc<Bytes>,
    routes: Server,
    _storage: Server,
    client: reqwest::Client,
}

impl Harness {
    async fn new() -> Self {
        let db = Fixture::new().await;
        let [winner, loser] = [Uuid::new_v4(), Uuid::new_v4()];
        seed(&db.pool, winner, loser).await;
        let content = Arc::new(Bytes::default());
        let storage = Server::listen(
            Router::new()
                .route(&format!("/{BUCKET}/{}", key(winner)), get(get_object))
                .with_state(content.clone()),
        )
        .await;
        let service = MediaIntake::new(
            db.service.clone(),
            db.store.clone(),
            RECOVERY_TEST_KEY,
            1,
            Some(objects(&db, &storage.0)),
        );
        let routes = Server::listen(checklist_api::media_intake::router(service, |_, body| {
            axum::Json(body).into_response()
        }))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            db,
            winner,
            loser,
            content,
            routes,
            _storage: storage,
            client,
        }
    }

    fn arguments(&self) -> Value {
        json!({"project_id":PROJECT,"round_id":"display","target_id":TARGET,
            "decision_id":DECISION,"reference_id":self.winner,"seconds":15})
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.routes.0))
            .bearer_auth(&self.db.owner.access_token)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "no-store"
        );
        (
            response.status(),
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap(),
        )
    }
}

fn objects(db: &Fixture, endpoint: &str) -> Arc<MediaObjects> {
    let buckets = BucketNames::new(BUCKET, "fixture-exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: endpoint,
            region: "us-east-1",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        db.pool.clone(),
    )
    .unwrap();
    let bucket = checklist_object_operations::s3::connect(
        endpoint,
        "us-east-1",
        BUCKET,
        "fixture",
        "fixture",
    )
    .unwrap();
    let signer = Signer::new(ORIGIN, "us-east-1", "fixture", "fixture", buckets.clone()).unwrap();
    Arc::new(MediaObjects::new(
        Arc::new(maintenance),
        bucket,
        buckets,
        Some(signer),
    ))
}

async fn seed(pool: &PgPool, winner: Uuid, loser: Uuid) {
    let mut db = pool.begin().await.unwrap();
    let mut source = record(
        media::ROUND,
        "source",
        json!({"type_id":"type","state":"open"}),
    );
    let display = record(
        media::ROUND,
        "display",
        json!({"type_id":"type","state":"draft"}),
    );
    let (media_type, definition, context) = comparison_type();
    let item = record(
        media::ITEM,
        "item",
        json!({"round_id":"source","state":"published","last_decision_id":DECISION}),
    );
    let basis = sha256(b"exact-basis");
    let target = record(
        media::TARGET,
        TARGET,
        json!({
            "round_id":"source","item_id":"item","title":"Published comparison","type_revision_id":"type-v1",
            "context_id":"context","publication_ready":true,"review_basis_signature":basis,
            "review_basis_base64":"ZXhhY3QtYmFzaXM=","candidate_ids":["winner","loser"]
        }),
    );
    let basis = build_manifest(&source, &definition, &context, &[(&item, &target)]).unwrap();
    let manifest = record(media::MANIFEST, "manifest", basis);
    source.body["manifest_id"] = json!(manifest.id());
    let decision = record(
        "media_owner_decision",
        DECISION,
        json!({
            "round_id":"source","item_id":"item","target_id":TARGET,"disposition":"accepted","winner_id":"winner",
            "manifest_id":manifest.id(),"manifest_digest":manifest.body["digest"],"review_basis_signature":basis
        }),
    );
    for row in [
        &media_type,
        &definition,
        &source,
        &display,
        &context,
        &item,
        &target,
        &manifest,
        &decision,
    ] {
        media::insert_record(&mut db, row, None).await.unwrap();
    }
    for (name, id) in [("winner", winner), ("loser", loser)] {
        seed_original(&mut db, name, id).await;
    }
    db.commit().await.unwrap();
}

fn comparison_type() -> (Record, Record, Record) {
    let media_type = record(
        media::TYPE,
        "type",
        json!({"state":"enabled","adopted_revision_id":"type-v1"}),
    );
    let definition = record(media::DEFINITION, "type-v1", json!({"type_id":"type"}));
    let context = record(
        media::CONTEXT,
        "context",
        json!({"round_id":"source","type_revision_id":"type-v1"}),
    );
    (media_type, definition, context)
}

fn record(family: &'static str, id: &str, mut body: Value) -> Record {
    for (field, value) in [
        ("id", json!(id)),
        ("project_id", json!(PROJECT)),
        ("revision", json!(1)),
        ("origin", json!("human_ui")),
        ("author_session_id", json!("human")),
        ("created_at", json!("2026-12-07T00:00:00Z")),
    ] {
        body[field] = value;
    }
    Record { family, body }
}

async fn seed_original(db: &mut PgConnection, name: &str, id: Uuid) {
    let candidate = record(
        media::CANDIDATE,
        name,
        json!({
            "round_id":"source","item_id":"item","slots":[{
                "slot_id":"original","object_id":id,"object_version":3,
                "size":CONTENT.len(),"sha256":sha256(CONTENT)
            }]
        }),
    );
    media::insert_record(db, &candidate, None).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
         bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,'media',1,3,$3,$4,$5,$6,sha256($7),'available',now(),now())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(BUCKET)
    .bind(key(id))
    .bind(name)
    .bind(CONTENT.len() as i64)
    .bind(CONTENT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
         VALUES($1,'media_item_target',$2,'original',$3,true)",
    ).bind(id).bind(TARGET).bind(PROJECT).execute(db).await.unwrap();
}

fn key(id: Uuid) -> String {
    format!("projects/{PROJECT}/shared/media/{id}/v3/example.txt")
}
