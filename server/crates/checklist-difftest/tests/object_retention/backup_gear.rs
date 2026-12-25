//! Shared disposable PostgreSQL 19 + Garage gear of the object_retention and backup_capture
//! targets (CL-801): the storage every case reads, owner admission and backup capture.
#[path = "backup_identity.rs"]
mod backup_identity;

use crate::identity_fixture::{Fixture, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command};
use checklist_api::backup_records as backup_api;
use checklist_api_objects::object_retention as api;
use checklist_domain::backup_records::Method;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    backups::ExactStorage,
    versions::Objects,
};
use checklist_object_recovery::{
    backups::{CaptureFiles, Captures, SnapshotWriter},
    cleanup::Error,
};
use checklist_store_admission::queues::{Lease, WorkerLane};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, OperationRun, ReceiptBody, ReceiptOutcome, Scope,
};
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::{env, path::PathBuf, sync::Arc};
use uuid::Uuid;

/// Every test in each target that uses this gear runs alone. In parallel, the tests'
/// concurrent template database copies, bulk inserts and Garage writes saturate the gate
/// PostgreSQL's WAL writer for 30-60 s, so 30 s worker leases expire (LeaseLost) and lock
/// waits time out (55P03), and timing measurements lose meaning (CL-774).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// A target gear holds the shared gear in `backup` and adds the fields only its cases read.
macro_rules! extend_backup_gear {
    ($gear:ident) => {
        impl std::ops::Deref for $gear {
            type Target = BackupGear;

            fn deref(&self) -> &BackupGear {
                &self.backup
            }
        }
    };
}
pub(super) use extend_backup_gear;

pub(super) struct BackupGear {
    pub(super) f: Arc<Fixture>,
    pub(super) managed: ExactStorage,
    pub(super) recovery: ExactStorage,
    pub(super) exports: ExactStorage,
    pub(super) capture: Captures,
    pub(super) scratch: PathBuf,
}

pub(super) fn setting(name: &str) -> &'static str {
    // Match the gate's own public fixture settings without another copy.
    const SUPPORT: &str =
        include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs");
    let prefix = format!("const {name}: &str = \"");
    SUPPORT
        .lines()
        .find_map(|line| line.strip_prefix(&prefix)?.strip_suffix("\";"))
        .unwrap()
}

impl BackupGear {
    /// Open the gate gear once on the store of `f`. Also return the configured objects, which the retention
    /// routes use, and the backup root, which the capture cases read.
    pub(super) async fn open(f: Arc<Fixture>) -> (Self, Arc<Objects>, PathBuf) {
        f.store.prepare_event_window().await.unwrap();
        let address = env::var("CHECKLIST_TEST_S3_ADDR").unwrap();
        assert!(address.starts_with("127.0.0.1:"));
        let origin = format!("http://{address}");
        let region = "us-east-1";
        let key = setting("KEY");
        let secret = setting("SECRET");
        let managed = setting("MANAGED");
        let exports = setting("EXPORTS");
        let bucket =
            |name| ExactStorage::connect(&origin, region, key, secret, None, name).unwrap();
        let objects =
            configured_objects(&f, &origin, region, key, secret, (managed, exports)).await;
        let incarnation = f.store.identity().incarnation;
        let root = PathBuf::from(
            env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").expect("disposable owned gate scratch"),
        );
        let scratch = root.join(format!("4b-{}", Uuid::new_v4()));
        tokio::fs::create_dir(&scratch).await.unwrap();
        let backup_root = scratch.join("backup-root");
        tokio::fs::DirBuilder::new()
            .mode(0o700)
            .create(&backup_root)
            .await
            .unwrap();
        let key = scratch.join("age-fixture");
        backup_identity::write(&key);
        let recovery = || ExactStorage::backup_root_with_identity(&backup_root, &key).unwrap();
        let capture =
            Captures::new(f.pool.clone(), incarnation, bucket(managed), recovery()).unwrap();
        let gear = Self {
            f,
            managed: bucket(managed),
            recovery: recovery(),
            exports: bucket(exports),
            capture,
            scratch,
        };
        (gear, objects, backup_root)
    }

    pub(super) async fn object(
        &self,
        ticket: &str,
        content: &[u8],
    ) -> (Uuid, checklist_object_operations::backend::Locator) {
        let id = Uuid::new_v4();
        let locator = self
            .managed
            .locator(&format!(
                "projects/{PROJECT}/tickets/{ticket}/attachment/{id}/v1/test"
            ))
            .unwrap();
        let proof = self.managed.upload_bytes(&locator, content).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
                        object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,'attachment',1,1,$4,$5,'test',$6,$7,'available',now(),now())",
        ).bind(id).bind(PROJECT).bind(ticket).bind(locator.bucket()).bind(locator.key())
            .bind(proof.bytes as i64).bind(proof.sha256.as_slice()).execute(&self.f.pool).await.unwrap();
        (id, locator)
    }
}

pub(super) fn owner() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

pub(super) struct Runner;
impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), StoreError> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert!(scope.project().is_none_or(|id| id == PROJECT));
        Ok(())
    }
}

pub(super) async fn start(
    f: &Fixture,
    outcome: ReceiptOutcome,
    scope: Scope<'_>,
) -> (Uuid, Lease, OperationRun) {
    let ReceiptOutcome::Operation(operation) = outcome else {
        panic!("expected an operation: {outcome:?}");
    };
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, operation.id.to_string());
    let work = f
        .store
        .start_operation(owner(), scope, operation.id, &lease, &Runner)
        .await
        .unwrap();
    (operation.id, lease, work)
}

pub(super) async fn ticket(pool: &PgPool, id: &str, days: i32) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) VALUES
         ($1,'done',1,'Done','done',1),($1,'open',1,'Open','active',2) ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
                 VALUES($1,'epic','EP-1',1,'Fixture') ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,closed_at)
         VALUES($1,$2,$2,1,'epic','done',$2,'ready',clock_timestamp()-make_interval(days=>$3))",
    ).bind(PROJECT).bind(id).bind(days).execute(pool).await.unwrap();
}

pub(super) struct SnapshotFixture {
    pub(super) primary: PgPool,
    pub(super) expected: u64,
}

impl SnapshotWriter for SnapshotFixture {
    async fn write(
        &self,
        snapshot: &str,
        output: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<(), Error> {
        // Import the actual producer snapshot on a second PostgreSQL connection.
        // The service runner's Rust image has no libpq tools. This tiny fixture
        // materializer exercises the exact pin/proof path, not pg_dump format.
        assert!(snapshot.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'));
        let mut tx = self
            .primary
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SET TRANSACTION SNAPSHOT '{snapshot}'"
        )))
        .execute(&mut *tx)
        .await?;
        let count:i64=sqlx::query_scalar(
            "SELECT count(*) FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')",
        ).fetch_one(&mut *tx).await?;
        assert_eq!(count as u64, self.expected);
        let head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
            .fetch_one(&mut *tx)
            .await?;
        tokio::io::AsyncWriteExt::write_all(
            output,
            format!("PGDMP synthetic-snapshot-fixture {head} {count}").as_bytes(),
        )
        .await
        .unwrap();
        tx.commit().await?;
        Ok(())
    }
}

pub(super) async fn backup_start(
    g: &BackupGear,
    service: &BackupRecords,
) -> (Uuid, Lease, OperationRun) {
    let args = json!({"reason":"fixture"});
    let proof = sign_command(&g.f, "backup_create", None, &args).await;
    let outcome = backup_api::submit(
        service,
        &g.f.owner.access_token,
        None,
        Method::Create,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    start(&g.f, outcome, Scope::Installation).await
}

pub(super) async fn backup_finish(
    g: &BackupGear,
    operation: Uuid,
    lease: &Lease,
    run: &OperationRun,
    expected: u64,
) -> String {
    let db = g.scratch.join(format!("database-{operation}"));
    let manifest = g.scratch.join(format!("manifest-{operation}"));
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected,
    };
    let verified = g
        .capture
        .materialize(
            operation,
            CaptureFiles {
                database: &db,
                manifest: &manifest,
            },
            &writer,
        )
        .await
        .unwrap();
    // Revisit the exact recovery files and snapshot digest after the worker's
    // staged result was not consumed. The fixture writer cannot create twice.
    let resumed = g
        .capture
        .materialize(
            operation,
            CaptureFiles {
                database: &db,
                manifest: &manifest,
            },
            &writer,
        )
        .await
        .unwrap();
    assert_eq!(verified.manifest_object, resumed.manifest_object);
    assert_eq!(verified.manifest_sha256, resumed.manifest_sha256);
    for path in [&db, &manifest] {
        let bytes = tokio::fs::read(path).await.unwrap();
        assert!(bytes.starts_with(b"age-encryption.org/v1\n"));
        assert!(!bytes.windows(5).any(|part| part == b"PGDMP"));
    }
    let files = CaptureFiles {
        database: &db,
        manifest: &manifest,
    };
    files.retire().await.unwrap();
    assert!(!db.exists());
    assert!(!manifest.exists());
    publish_finished_backup(g, operation, lease, run, verified).await
}

async fn configured_objects(
    f: &Fixture,
    origin: &str,
    region: &str,
    key: &str,
    secret: &str,
    names: (&str, &str),
) -> Arc<Objects> {
    let buckets = BucketNames::new(names.0, names.1).unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: origin,
            region,
            key,
            secret,
            ca: None,
        },
        buckets.clone(),
        f.pool.clone(),
    )
    .unwrap();
    maintenance
        .configure_released_trash_expiry(1)
        .await
        .unwrap();
    let signer = Signer::new(
        "https://127.0.0.1:3443",
        region,
        key,
        secret,
        buckets.clone(),
    )
    .unwrap();
    Arc::new(Objects::new(buckets, maintenance, Some(signer)))
}

pub(super) async fn publish_finished_backup(
    g: &BackupGear,
    operation: Uuid,
    lease: &Lease,
    run: &OperationRun,
    verified: checklist_object_recovery::backups::VerifiedCapture,
) -> String {
    let mut verified = Some(verified);
    g.f.store
        .finish_operation(
            (owner(), Scope::Installation),
            run,
            lease,
            &Runner,
            async |tx| api::finish_capture(tx, operation, verified.take().unwrap()).await,
        )
        .await
        .unwrap();
    let operation_result =
        g.f.store
            .operation_get(owner(), Scope::Installation, operation, &Runner)
            .await
            .unwrap();
    let checklist_store_admission::OperationState::Succeeded(ReceiptBody::Inline(result)) =
        operation_result.state
    else {
        panic!("capture publication failed: {:?}", operation_result.state);
    };
    result["manifest_sha256"].as_str().unwrap().to_owned()
}
