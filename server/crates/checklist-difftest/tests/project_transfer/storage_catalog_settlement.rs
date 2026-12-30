//! Owner-only loss receipts for exactly identified historical backup catalogs.

pub(crate) use checklist_difftest_support::identity as identity_fixture;

use axum::{Router, extract::State, http::StatusCode, routing::head};
use checklist_api_objects::object_routes::{
    AttachmentCommand, AttachmentCommandFailure, ObjectCommands,
};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint},
    versions::Objects,
};
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT, sign_command};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::{sync::Notify, task::JoinHandle};

const BUCKET: &str = "synthetic-managed";
const FAMILY: &str = "historical_backup_catalog";
const CATALOG: &str = "backup-historical-catalog:fixture";
const PATH: &str = "objects/backup-catalogs/fixture";
const SETTLE: &str = "storage_missing_settle";
const MD: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA: &str = "2222222222222222222222222222222222222222222222222222222222222222";

const STORAGE_LOSS: &str =
    include_str!("../../../../../contracts/storage-managed-file-loss.schema.json");
const ORIGINAL_LOSS: &str =
    include_str!("../../../../../contracts/attachment-original-loss.schema.json");

fn assert_listing(schema: &str, data: &Value) {
    let contract: Value = serde_json::from_str(schema).unwrap();
    let listing = json!({"$defs":contract["$defs"],"$ref":"#/$defs/listing"});
    let validator = jsonschema::draft202012::new(&listing).unwrap();
    validator.validate(data).unwrap();
}

#[checklist_test_pg::pg_test]
async fn original_loss_reply_matches_the_listing_contract() {
    let harness = Harness::new(StatusCode::NOT_FOUND, true, false).await;
    let attachment_id = "00000000-0000-0000-0000-000000000021";
    sqlx::query(
        "INSERT INTO checklist.attachments
            (project_id,id,revision,name,mode,availability,sha256,size,details)
         VALUES ($1,$2,1,'Fixture','managed','original_missing',decode($3,'hex'),4,
             jsonb_build_object('original_loss',jsonb_build_object('last_known_sha256',$3::text,
                 'last_known_size',4,'found_at','2026-12-01T00:00:00Z')))",
    )
    .bind(PROJECT)
    .bind(attachment_id)
    .bind(SHA)
    .execute(&harness.fixture.pool)
    .await
    .unwrap();
    let report = harness
        .commands
        .missing_originals(&harness.fixture.owner.access_token, PROJECT, json!({}))
        .await
        .unwrap();
    assert_eq!(report["attachments"][0]["attachment_id"], attachment_id);
    assert_listing(ORIGINAL_LOSS, &report);
    let storage = harness.list().await;
    let row = &storage["files"][0];
    assert_eq!(row["record_id"], attachment_id);
    assert_eq!(row["state"], "settled");
    assert!(row["relative_path"].is_null());
    assert_listing(STORAGE_LOSS, &storage);
}

#[checklist_test_pg::pg_test]
async fn owner_settles_only_verified_absence() {
    let harness = Harness::new(StatusCode::NOT_FOUND, true, false).await;
    let issues = harness.list().await;
    assert_listing(STORAGE_LOSS, &issues);
    let row = &issues["files"][0];
    assert_eq!(row["record_id"], CATALOG);
    assert_eq!(row["relative_path"], PATH);
    assert_eq!(row["revision"], 1);
    assert_eq!(row["project_id"], Value::Null);
    assert_eq!(row["settlement_available"], true);
    assert_eq!(row["state"], "unsettled");
    let args = selection(1);
    assert_wrong_scope(&harness, &args).await;
    let settled = harness.settle(args.clone()).await.unwrap();
    assert_eq!(settled["state"], "settled");
    assert_eq!(settled["loss"]["last_known_sha256"], SHA);
    assert_eq!(settled["loss"]["last_known_size"], 4);
    assert!(settled["loss"]["found_at"].is_string());
    assert_eq!(harness.settle(args).await.unwrap(), settled);
    assert_eq!(harness.loss_count().await, 1);
    assert_eq!(
        harness.list().await["files"][0]["settlement_available"],
        false
    );
    let effects = sqlx::query_as::<_, (i64, i64)>(
        "SELECT count(*), count(*) FILTER(WHERE project_id IS NULL AND visibility='owner'
         AND owner_proof_id IS NOT NULL) FROM checklist.events WHERE kind='storage_managed_file_loss_settled'",
    ).fetch_one(&harness.fixture.pool).await.unwrap();
    assert_eq!(effects, (1, 1));
}

#[checklist_test_pg::pg_test]
async fn historical_catalog_refuses_unavailable_evidence() {
    for (status, tracked, protected, code) in [
        (StatusCode::OK, true, false, "MANAGED_FILE_PRESENT"),
        (
            StatusCode::BAD_REQUEST,
            true,
            false,
            "MANAGED_FILE_INSPECTION_FAILED",
        ),
        (
            StatusCode::NOT_FOUND,
            false,
            false,
            "MANAGED_FILE_NOT_SETTLEABLE",
        ),
        (
            StatusCode::NOT_FOUND,
            true,
            true,
            "MANAGED_FILE_NOT_SETTLEABLE",
        ),
    ] {
        let h = Harness::new(status, tracked, protected).await;
        assert_catalog_refusal(&h, status, code).await;
    }
}

async fn assert_catalog_refusal(harness: &Harness, status: StatusCode, code: &str) {
    assert_eq!(harness.settle(selection(1)).await.unwrap_err().code, code);
    assert_eq!(harness.loss_count().await, 0);
    if status != StatusCode::OK {
        assert_eq!(
            harness.list().await["files"][0]["settlement_available"],
            false
        );
    }
}

#[checklist_test_pg::pg_test]
async fn historical_catalog_rejects_a_locator_changed_during_probe() {
    let h = Harness::new(StatusCode::NOT_FOUND, true, false).await;
    h.probe.pause.notify_one();
    let update = async {
        h.probe.started.notified().await;
        sqlx::query("UPDATE checklist.internal_receipts SET revision=2 WHERE id=$1")
            .bind(CATALOG)
            .execute(&h.fixture.pool)
            .await
            .unwrap();
        h.probe.release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(h.settle(selection(1)), update)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().code, "REVISION_CONFLICT");
    assert_eq!(h.loss_count().await, 0);
    assert_eq!(h.settle(selection(2)).await.unwrap()["revision"], 2);
}

fn assert_wrong_scope<'a>(
    h: &'a Harness,
    args: &'a Value,
) -> futures_util::future::BoxFuture<'a, ()> {
    Box::pin(async move {
        let foreign = sign_command(&h.fixture, SETTLE, Some(OTHER_PROJECT), args).await;
        sqlx::query(
            "UPDATE checklist.project_grants SET revoked_at=now() WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(OTHER_PROJECT)
        .bind(OWNER_ID)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
        let result = h
            .commands
            .attachment(
                &h.fixture.owner.access_token,
                OTHER_PROJECT,
                AttachmentCommand::settle_storage(args.clone()).unwrap(),
                foreign.mutation(),
            )
            .await;
        assert!(matches!(
            result.unwrap_err().status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
        assert_eq!(h.loss_count().await, 0);
    })
}

fn selection(revision: i64) -> Value {
    json!({"family":FAMILY,"record_id":CATALOG,"relative_path":PATH,"expected_revision":revision})
}

struct Probe {
    status: StatusCode,
    pause: Notify,
    started: Notify,
    release: Notify,
}

async fn head_file(State(probe): State<Arc<Probe>>) -> StatusCode {
    use futures_util::FutureExt;
    if probe.pause.notified().now_or_never().is_some() {
        probe.started.notify_one();
        probe.release.notified().await;
    }
    probe.status
}

struct Harness {
    fixture: Fixture,
    commands: ObjectCommands,
    probe: Arc<Probe>,
    bytes: JoinHandle<()>,
}

impl Harness {
    async fn new(status: StatusCode, tracked: bool, protected: bool) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let path = seed(&fixture, tracked, protected).await;
        let probe = Arc::new(Probe {
            status,
            pause: Notify::new(),
            started: Notify::new(),
            release: Notify::new(),
        });
        let (objects, bytes) = storage(&fixture.pool, &path, probe.clone()).await;
        let commands = ObjectCommands::new(fixture.service.clone(), fixture.pool.clone(), objects);
        Self {
            fixture,
            commands,
            probe,
            bytes,
        }
    }

    fn settle<'a>(
        &'a self,
        args: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<Value, AttachmentCommandFailure>> {
        Box::pin(async move {
            let proof = sign_command(&self.fixture, SETTLE, Some(PROJECT), &args).await;
            let intent = AttachmentCommand::settle_storage(args)?;
            let result = self
                .commands
                .attachment(
                    &self.fixture.owner.access_token,
                    PROJECT,
                    intent,
                    proof.mutation(),
                )
                .await?;
            Ok(result["data"].clone())
        })
    }

    async fn list(&self) -> Value {
        self.commands
            .missing_storage(
                &self.fixture.owner.access_token,
                PROJECT,
                json!({"include_global":true}),
                &[9; 32],
            )
            .await
            .unwrap()
    }

    async fn loss_count(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.workflow_records WHERE family='legacy_managed_loss'",
        )
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.bytes.abort();
    }
}

async fn storage(pool: &PgPool, path: &str, probe: Arc<Probe>) -> (Arc<Objects>, JoinHandle<()>) {
    let router = Router::new()
        .route(&format!("/{BUCKET}"), head(|| async { StatusCode::OK }))
        .route(&format!("/{BUCKET}/"), head(|| async { StatusCode::OK }))
        .route(&format!("/{BUCKET}/{path}"), head(head_file))
        .with_state(probe);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let buckets = BucketNames::new(BUCKET, "synthetic-exports").unwrap();
    let backend = Maintenance::new(
        MaintenanceEndpoint {
            url: &url,
            region: "us-east-1",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        pool.clone(),
    )
    .unwrap();
    let objects = Arc::new(Objects::new(buckets, backend, None));
    let bytes = tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    (objects, bytes)
}

async fn seed(fixture: &Fixture, tracked: bool, protected: bool) -> String {
    let incarnation = fixture.store.identity().incarnation;
    let key = format!("system/imports/{incarnation}/{MD}/{SHA}");
    let pool = &fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.move_import(target_incarnation,source_incarnation,source_snapshot,source_fence,
          source_fence_digest,source_capture_manifest,manifest_digest,target_build,bucket,object_namespace,
          namespace_token,namespace_verified,staging_budget)
         SELECT $1,gen_random_uuid(),d,gen_random_uuid(),d,d,d,d,$2,d,gen_random_uuid(),true,1048576
         FROM (SELECT decode($3,'hex') AS d) hash",
    ).bind(incarnation).bind(BUCKET).bind(MD).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,state,details)
         VALUES($1,'legacy_backup_catalog',1,'historical',$2)",
    )
    .bind(CATALOG)
    .bind(json!({"path":PATH,"sha256":SHA,"size":4}))
    .execute(pool)
    .await
    .unwrap();
    if tracked {
        sqlx::query(
            "INSERT INTO checklist.move_import_objects(object_key,digest,bytes,verified)
                     VALUES($1,decode($2,'hex'),4,true)",
        )
        .bind(&key)
        .bind(SHA)
        .execute(pool)
        .await
        .unwrap();
    }
    if protected {
        sqlx::query("INSERT INTO checklist.backup_generations(id,revision,state,created_at,upgrade_protection)
                     VALUES('fixture',1,'partial',now(),'prepared')")
            .execute(pool).await.unwrap();
    }
    key
}
