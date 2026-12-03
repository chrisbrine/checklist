#[path = "backup_identity.rs"]
mod backup_identity;

use crate::identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command,
};
use checklist_api::{
    backup_records as backup_api,
    object_retention::{self as api, Routes},
};
use checklist_domain::backup_records::Method;
use checklist_objects::{
    backend::{BucketNames, Maintenance, Signer},
    backups::{
        CaptureFiles, Captures, Error, ExactStorage, PartRequest, PortablePart, PortableProject,
        PortablePublisher, PortableTicket, SnapshotWriter, StoredObject, register_projection,
    },
    cleanup::{Cleanup, Filter, Step, WorkerPermit},
    versions::{Issuer, Objects},
};
use checklist_store::{
    Error as StoreError,
    admission::{
        Access, Authorize, Caller, IssuerKind, OperationRun, ReceiptBody, ReceiptOutcome, Scope,
        Terminal,
    },
    backup_records::{self, BackupRecords},
    identity::Mutation,
    queues::{Lease, WorkerLane},
};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use uuid::Uuid;

struct Gear {
    f: Fixture,
    routes: Routes,
    managed: ExactStorage,
    recovery: ExactStorage,
    exports: ExactStorage,
    cleanup: Cleanup,
    capture: Captures,
    publisher: PortablePublisher,
    scratch: PathBuf,
    backup_root: PathBuf,
}

fn setting(name: &str) -> &'static str {
    // Match the gate's own public fixture settings without another copy.
    const SUPPORT: &str =
        include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs");
    let prefix = format!("const {name}: &str = \"");
    SUPPORT
        .lines()
        .find_map(|line| line.strip_prefix(&prefix)?.strip_suffix("\";"))
        .unwrap()
}

impl Gear {
    async fn new() -> Self {
        let f = Fixture::new().await;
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
        let buckets = BucketNames::new(managed, exports).unwrap();
        let maintenance = Maintenance::new(
            &origin,
            region,
            key,
            secret,
            None,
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
        let objects = Arc::new(Objects::new(buckets, maintenance, Some(signer)));
        let incarnation = f.store.identity().incarnation;
        let routes = Routes::new(
            f.service.clone(),
            f.pool.clone(),
            incarnation,
            &[83; 32],
            objects,
        );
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
        let cleanup =
            Cleanup::new(f.pool.clone(), incarnation, bucket(managed), recovery()).unwrap();
        let capture =
            Captures::new(f.pool.clone(), incarnation, bucket(managed), recovery()).unwrap();
        let publisher = PortablePublisher::new(f.pool.clone(), bucket(exports));
        Self {
            f,
            routes,
            managed: bucket(managed),
            recovery: recovery(),
            exports: bucket(exports),
            cleanup,
            capture,
            publisher,
            scratch,
            backup_root,
        }
    }

    async fn apply(&self, schedule: Uuid, digest: &str) -> Uuid {
        let args = json!({"schedule_id":schedule,"digest":digest});
        let proof = sign_command(&self.f, api::CLEAR_APPLY, Some(PROJECT), &args).await;
        let call = || {
            self.routes
                .apply(&self.f.owner.access_token, PROJECT, &args, proof.mutation())
        };
        let receipt = call().await.unwrap().outcome;
        assert_eq!(call().await.unwrap().outcome, receipt);
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))) = receipt else {
            panic!("signed exact apply refused: {receipt:?}");
        };
        body["job_id"].as_str().unwrap().parse().unwrap()
    }

    async fn object(
        &self,
        ticket: &str,
        content: &[u8],
    ) -> (Uuid, checklist_objects::backend::Locator) {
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

fn owner() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

struct Runner;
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

async fn start(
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

async fn claim(f: &Fixture, job: Uuid) -> (WorkerPermit, Lease) {
    let owner = Uuid::new_v4();
    let lane = WorkerLane {
        kind: api::CLEAR_JOB,
        machine_id: None,
        owner,
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, job.to_string());
    let (job_id,epoch):(Uuid,i64)=sqlx::query_as(
        "SELECT id,lease_epoch FROM checklist.worker_jobs WHERE target_id=$1 AND kind=$2 AND lease_owner=$3",
    ).bind(job.to_string()).bind(api::CLEAR_JOB).bind(owner).fetch_one(&f.pool).await.unwrap();
    (
        WorkerPermit {
            job_id,
            owner,
            epoch,
        },
        lease,
    )
}

async fn ticket(pool: &PgPool, id: &str, days: i32) {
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

async fn hold(pool: &PgPool, id: Uuid, name: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO checklist.storage_holds(id,object_id,revision,kind,state)
                 VALUES($1,$2,1,'check','active')",
    )
    .bind(name)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

struct SnapshotFixture {
    primary: PgPool,
    expected: u64,
}

struct InterruptedDump;

impl SnapshotWriter for InterruptedDump {
    async fn write(
        &self,
        _: &str,
        output: &mut (impl tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<(), Error> {
        tokio::io::AsyncWriteExt::write_all(output, b"PGDMP partial")
            .await
            .unwrap();
        Err(Error::Unproved)
    }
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

async fn backup_start(g: &Gear, service: &BackupRecords) -> (Uuid, Lease, OperationRun) {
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

async fn backup_finish(
    g: &Gear,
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
    CaptureFiles {
        database: &db,
        manifest: &manifest,
    }
    .retire()
    .await
    .unwrap();
    assert!(!db.exists());
    assert!(!manifest.exists());
    let mut verified = Some(verified);
    g.f.store
        .finish_operation(
            owner(),
            Scope::Installation,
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
    let checklist_store::admission::OperationState::Succeeded(ReceiptBody::Inline(result)) =
        operation_result.state
    else {
        panic!("capture publication failed: {:?}", operation_result.state);
    };
    result["manifest_sha256"].as_str().unwrap().to_owned()
}

pub async fn count_prune() {
    use backup_records::Selection;
    use checklist_domain::identity::Digest;

    let g = Gear::new().await;
    ticket(&g.f.pool, "count-prune", 300).await;
    g.object("count-prune", b"managed bytes for recovery").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let backups = g.backup_root.join("system/backups");
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (operation, lease, run) = backup_start(&g, &service).await;
        g.capture.begin(operation).await.unwrap();
        backup_finish(&g, operation, &lease, &run, 1).await;
        let generation = backups.join(operation.to_string());
        for kind in ["database", "managed", "manifest"] {
            let mut entries = tokio::fs::read_dir(generation.join(kind)).await.unwrap();
            let file = entries.next_entry().await.unwrap().unwrap();
            let metadata = file.metadata().await.unwrap();
            assert!(metadata.is_file() && metadata.len() > 0);
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            use tokio::io::AsyncReadExt;
            let mut header = [0; 22];
            tokio::fs::File::open(file.path())
                .await
                .unwrap()
                .read_exact(&mut header)
                .await
                .unwrap();
            assert_eq!(&header, b"age-encryption.org/v1\n");
            assert!(entries.next_entry().await.unwrap().is_none());
        }
        ids.push(operation);
    }
    let [old, middle, newest] = ids.try_into().unwrap();
    let prune = async |trigger, expected: Uuid| {
        let selection = Selection::Automatic(trigger);
        let mut tx = g.f.pool.begin().await.unwrap();
        let preview = backup_records::prune_preview(&mut tx, selection)
            .await
            .unwrap();
        assert_eq!(preview["prune_count"], 1);
        let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
        let admitted = backup_records::admit_prune(&mut tx, selection, digest)
            .await
            .unwrap();
        assert_eq!(admitted.len(), 1);
        assert_eq!(admitted[0].backup_id, expected.to_string());
        tx.commit().await.unwrap();
        let retired = g
            .capture
            .retire(expected, &admitted[0].intent)
            .await
            .unwrap();
        let replay = g
            .capture
            .retire(expected, &admitted[0].intent)
            .await
            .unwrap();
        let mut tx = g.f.pool.begin().await.unwrap();
        api::finish_prune(&mut tx, retired).await.unwrap();
        api::finish_prune(&mut tx, replay).await.unwrap();
        tx.commit().await.unwrap();
        assert!(!backups.join(expected.to_string()).exists());
    };
    prune(newest, old).await;
    assert!(backups.join(middle.to_string()).is_dir());
    assert!(backups.join(newest.to_string()).is_dir());
    let before = {
        let mut tx = g.f.pool.begin().await.unwrap();
        let result = backup_records::prune_preview(&mut tx, Selection::Complete)
            .await
            .unwrap();
        assert_eq!(result["prune_count"], 0);
        serde_json::from_value::<Digest>(result["preview_sha256"].clone()).unwrap()
    };
    let args = json!({"backup_keep_count":1});
    let proof = sign_command(&g.f, Method::RetentionSet.name(), None, &args).await;
    let saved = backup_api::submit(
        &service,
        &g.f.owner.access_token,
        None,
        Method::RetentionSet,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    assert!(
        matches!(saved, ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data)))
        if data["backup_keep_count"] == 1)
    );
    let trigger = proof.headers.challenge_id;
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs WHERE kind=$1 AND target_id=$2 AND state='ready'",
    ).bind(backup_records::RETENTION_JOB_KIND).bind(trigger.to_string()).fetch_one(&g.f.pool).await.unwrap();
    assert_eq!(queued, 1);
    let mut tx = g.f.pool.begin().await.unwrap();
    let stale = backup_records::admit_prune(&mut tx, Selection::Complete, before).await;
    assert_eq!(stale.err().unwrap().code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    tx.rollback().await.unwrap();
    prune(trigger, middle).await;
    let mut remaining = tokio::fs::read_dir(backups).await.unwrap();
    assert_eq!(
        remaining.next_entry().await.unwrap().unwrap().file_name(),
        newest.to_string().as_str()
    );
    assert!(remaining.next_entry().await.unwrap().is_none());
}

pub async fn incomplete_prune() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "incomplete-prune", 300).await;
    g.object("incomplete-prune", b"managed bytes for incomplete recovery")
        .await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (generation, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(generation).await.unwrap();
    backup_finish(&g, generation, &lease, &run, 1).await;
    let id = generation.to_string();
    // Keep the sealed manifest and exact locator of an incomplete generation.
    sqlx::query(
        "UPDATE checklist.backup_generations SET state='incomplete',object_count=NULL,
         cleanup_proof_order=NULL,verified_at=NULL,completed_at=NULL WHERE id=$1",
    )
    .bind(&id)
    .execute(&g.f.pool)
    .await
    .unwrap();

    let selection = backup_records::Selection::IncompleteOnly;
    let mut tx = g.f.pool.begin().await.unwrap();
    let preview = backup_records::prune_preview(&mut tx, selection)
        .await
        .unwrap();
    assert_eq!(preview["prune_count"], 1);
    let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
    let admitted = backup_records::admit_prune(&mut tx, selection, digest)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, id);
    tx.commit().await.unwrap();
    let intent = &admitted[0].intent;

    // An unlisted file blocks directory removal after the manifest is unlinked.
    let directory = g.backup_root.join("system/backups").join(&id);
    let manifest = g
        .backup_root
        .join(intent["manifest"]["key"].as_str().unwrap());
    assert!(manifest.is_file());
    let obstacle = directory.join("unlisted");
    tokio::fs::write(&obstacle, b"keep").await.unwrap();
    let error = g.capture.retire(generation, intent).await.err();
    assert!(matches!(error, Some(Error::Unproved)), "{error:?}");
    assert!(!manifest.exists());
    assert!(obstacle.is_file());

    tokio::fs::rename(obstacle, g.scratch.join("unlisted"))
        .await
        .unwrap();
    let retired = g.capture.retire(generation, intent).await.unwrap();
    let replay = g.capture.retire(generation, intent).await.unwrap();
    assert!(!directory.exists());
    let mut tx = g.f.pool.begin().await.unwrap();
    api::finish_prune(&mut tx, retired).await.unwrap();
    api::finish_prune(&mut tx, replay).await.unwrap();
    tx.commit().await.unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
            .bind(id)
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(state, "retired");
}

pub async fn restart_capture(interruption: &str) {
    let g = Gear::new().await;
    ticket(&g.f.pool, "capture-restart", 300).await;
    g.object("capture-restart", b"frozen managed bytes").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (operation, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(operation).await.unwrap();
    let db = g.scratch.join(format!("database-{operation}"));
    let manifest = g.scratch.join(format!("manifest-{operation}"));
    if interruption == "dump" {
        assert!(matches!(
            g.capture
                .materialize(
                    operation,
                    CaptureFiles {
                        database: &db,
                        manifest: &manifest,
                    },
                    &InterruptedDump,
                )
                .await,
            Err(Error::Unproved)
        ));
        assert!(!db.exists(), "a stopped dump occupied the completed path");
        let prefix = format!("database-{operation}.partial-");
        let mut scratch = tokio::fs::read_dir(&g.scratch).await.unwrap();
        let mut found = false;
        while let Some(entry) = scratch.next_entry().await.unwrap() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                found = true;
                let partial = tokio::fs::read(entry.path()).await.unwrap();
                assert!(partial.starts_with(b"age-encryption.org/v1\n"));
                assert!(!partial.windows(5).any(|part| part == b"PGDMP"));
            }
        }
        assert!(found, "the aborted dump wrote an encrypted header");
        CaptureFiles {
            database: &db,
            manifest: &manifest,
        }
        .retire()
        .await
        .unwrap();
        let mut scratch = tokio::fs::read_dir(&g.scratch).await.unwrap();
        while let Some(entry) = scratch.next_entry().await.unwrap() {
            assert!(!entry.file_name().to_string_lossy().starts_with(&prefix));
        }
        assert!(
            tokio::fs::read_dir(&g.backup_root)
                .await
                .unwrap()
                .next_entry()
                .await
                .unwrap()
                .is_none()
        );
    } else if interruption == "manifest" {
        tokio::fs::write(&manifest, b"{\"format\":").await.unwrap();
    } else {
        let writer = SnapshotFixture {
            primary: g.f.pool.clone(),
            expected: 1,
        };
        g.capture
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
        let (database_part, database_key, manifest_part, manifest_key, managed_key):
            (Uuid, String, Uuid, String, String) = sqlx::query_as(
                "SELECT d.id,d.object_key,m.id,m.object_key,p.locator
                 FROM checklist.backup_capture_barriers b JOIN checklist.objects d ON d.id=b.database_part
                 JOIN checklist.objects m ON m.id=b.manifest_part
                 JOIN checklist.backup_objects p ON p.backup_id=b.backup_id
                 WHERE b.backup_id=$1 AND b.database_dispatch_at IS NOT NULL
                   AND b.manifest_dispatch_at IS NOT NULL",
            ).bind(operation.to_string()).fetch_one(&g.f.pool).await.unwrap();
        // Recreate the commit/rename gap and a dispatch without an S3 effect.
        tokio::fs::rename(
            &db,
            g.scratch
                .join(format!("database-{operation}.partial-{database_part}")),
        )
        .await
        .unwrap();
        for key in [&database_key, &manifest_key, &managed_key] {
            g.recovery
                .remove(&g.recovery.locator(key).unwrap())
                .await
                .unwrap();
        }
        sqlx::query("UPDATE checklist.objects SET state='verifying' WHERE id IN ($1,$2)")
            .bind(database_part)
            .bind(manifest_part)
            .execute(&g.f.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM checklist.backup_objects WHERE backup_id=$1")
            .bind(operation.to_string())
            .execute(&g.f.pool)
            .await
            .unwrap();
        let digest = backup_finish(&g, operation, &lease, &run, 1).await;
        assert_eq!(digest.len(), 64);
        assert!(!db.exists());
        for key in [&database_key, &manifest_key, &managed_key] {
            assert!(
                !g.recovery
                    .absent(&g.recovery.locator(key).unwrap())
                    .await
                    .unwrap()
            );
        }
        let resumed_manifest: Uuid = sqlx::query_scalar(
            "SELECT manifest_object FROM checklist.backup_generations WHERE id=$1",
        )
        .bind(operation.to_string())
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
        assert_eq!(resumed_manifest, manifest_part);
        return;
    }
    assert_eq!(
        backup_finish(&g, operation, &lease, &run, 1).await.len(),
        64
    );
}

#[derive(Clone, Copy)]
pub enum RevokeAt {
    BeforeCopy,
    DuringCopy,
    AfterAdmission,
}

pub async fn clear_revoked(at: RevokeAt) {
    let g = Gear::new().await;
    ticket(&g.f.pool, "revoked-clear", 300).await;
    let (object, live) = g.object("revoked-clear", b"exact clear target").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (backup, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(backup).await.unwrap();
    backup_finish(&g, backup, &lease, &run, 1).await;

    let page = g
        .routes
        .create(&g.f.owner.access_token, PROJECT, &Filter::default(), None)
        .await
        .unwrap();
    let job = g.apply(page.summary.id, &page.summary.digest).await;
    let (mut permit, _) = claim(&g.f, job).await;
    let mut copy = None;
    match at {
        RevokeAt::BeforeCopy => {}
        RevokeAt::DuringCopy => {
            let (cleanup, copying, resume, proxy) = pause_trash_copy(&g).await;
            let worker = tokio::spawn(async move { cleanup.step(permit).await });
            tokio::time::timeout(Duration::from_secs(5), copying)
                .await
                .expect("copy request reached Garage proxy")
                .unwrap();
            copy = Some((worker, resume, proxy));
        }
        RevokeAt::AfterAdmission => {
            assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Admitted);
        }
    }

    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(OWNER_ID)
    .execute(&g.f.pool)
    .await
    .unwrap();
    if matches!(at, RevokeAt::DuringCopy) {
        // A current grant does not revive an earlier exact signed authorization.
        sqlx::query(
            "UPDATE checklist.project_grants SET generation=generation+1,revoked_at=NULL
             WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(PROJECT)
        .bind(OWNER_ID)
        .execute(&g.f.pool)
        .await
        .unwrap();
    }
    if matches!(at, RevokeAt::AfterAdmission) {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
             WHERE id=$1",
        )
        .bind(permit.job_id)
        .execute(&g.f.pool)
        .await
        .unwrap();
        (permit, _) = claim(&g.f, job).await;
    }

    let step = if let Some((worker, resume, proxy)) = copy {
        resume.send(()).unwrap();
        let step = tokio::time::timeout(Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
        step
    } else {
        g.cleanup.step(permit).await
    };
    assert_eq!(step.unwrap(), Step::Recorded);
    assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Finished);
    let (state, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT state::text,reason::text FROM checklist.storage_job_items
         WHERE job_id=$1 AND section='clear_schedule' AND ordinal=0",
    )
    .bind(job.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    if matches!(at, RevokeAt::AfterAdmission) {
        assert_eq!(state, "removed");
    } else {
        assert_eq!(state, "skipped");
        assert_eq!(reason.as_deref(), Some("authority_changed"));
    }
    let intent: Option<String> =
        sqlx::query_scalar("SELECT state FROM checklist.object_removal_intents WHERE object_id=$1")
            .bind(object)
            .fetch_optional(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(
        intent.as_deref(),
        match at {
            RevokeAt::BeforeCopy => None,
            RevokeAt::DuringCopy => Some("abandoned"),
            RevokeAt::AfterAdmission => Some("reconciled"),
        }
    );
    assert_eq!(
        g.managed.absent(&live).await.unwrap(),
        matches!(at, RevokeAt::AfterAdmission)
    );
}

async fn pause_trash_copy(
    g: &Gear,
) -> (
    Cleanup,
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let garage = env::var("CHECKLIST_TEST_S3_ADDR").unwrap();
    let (started, copying) = oneshot::channel();
    let (resume, waiting) = oneshot::channel();
    let proxy = tokio::spawn(async move {
        let mut pause = Some((started, waiting));
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 8192);
                request.push(client.read_u8().await.unwrap());
            }
            let header = std::str::from_utf8(&request).unwrap().to_ascii_lowercase();
            let wait = if header.contains("\r\nx-amz-copy-source:") {
                pause.take()
            } else {
                None
            };
            let garage = garage.clone();
            connections.spawn(async move {
                if let Some((started, waiting)) = wait {
                    started.send(()).unwrap();
                    waiting.await.unwrap();
                }
                request.truncate(request.len() - 2);
                request.extend_from_slice(b"Connection: close\r\n\r\n");
                let mut upstream = TcpStream::connect(garage).await.unwrap();
                upstream.write_all(&request).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    let managed = ExactStorage::connect(
        &endpoint,
        "us-east-1",
        setting("KEY"),
        setting("SECRET"),
        None,
        setting("MANAGED"),
    )
    .unwrap();
    let cleanup = Cleanup::new(
        g.f.pool.clone(),
        g.f.store.identity().incarnation,
        managed,
        g.recovery.clone(),
    )
    .unwrap();
    (cleanup, copying, resume, proxy)
}

pub async fn restart_before_protected_copy() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "copy-restart", 300).await;
    let (object, live) = g.object("copy-restart", b"restart copy bytes").await;
    ticket(&g.f.pool, "late-hold", 290).await;
    let (held, held_live) = g.object("late-hold", b"keep these bytes").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (backup, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(backup).await.unwrap();
    backup_finish(&g, backup, &lease, &run, 2).await;
    let access = &g.f.owner.access_token;
    let page = g
        .routes
        .create(access, PROJECT, &Filter::default(), None)
        .await
        .unwrap();
    let job = g.apply(page.summary.id, &page.summary.digest).await;
    let (stopped, _) = claim(&g.f, job).await;
    let (intent, trash) = reserve_trash(&g, object, &live, stopped).await;
    assert!(g.managed.absent(&trash).await.unwrap());
    sqlx::query("UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(stopped.job_id).execute(&g.f.pool).await.unwrap();
    let (replacement, lease) = claim(&g.f, job).await;
    let unexpected = g
        .managed
        .upload_bytes(&trash, b"wrong target bytes")
        .await
        .unwrap();
    assert!(matches!(
        g.cleanup.step(replacement).await,
        Err(Error::Unproved)
    ));
    g.managed
        .verify(&StoredObject {
            locator: trash.clone(),
            proof: unexpected,
        })
        .await
        .unwrap();
    assert!(!g.managed.absent(&live).await.unwrap());
    g.managed.remove(&trash).await.unwrap();
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Admitted);
    assert!(!g.managed.absent(&trash).await.unwrap());
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Recorded);

    let (abandoned, orphan) = reserve_trash(&g, held, &held_live, replacement).await;
    let proof = g
        .managed
        .upload_bytes(&orphan, b"keep these bytes")
        .await
        .unwrap();
    hold(&g.f.pool, held, "late-copy-hold").await.unwrap();
    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Recorded);
    assert_eq!(g.cleanup.due_abandoned(None).await.unwrap()[0].1, abandoned);
    g.cleanup.retire_abandoned(abandoned).await.unwrap();
    g.cleanup.retire_abandoned(abandoned).await.unwrap();
    assert!(g.cleanup.due_abandoned(None).await.unwrap().is_empty());
    assert!(g.managed.absent(&orphan).await.unwrap());
    g.managed
        .verify(&StoredObject {
            locator: held_live,
            proof,
        })
        .await
        .unwrap();

    assert_eq!(g.cleanup.step(replacement).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease).await.unwrap();
    let result = g
        .routes
        .result(access, PROJECT, job, 0, None)
        .await
        .unwrap();
    assert_eq!(result["items"][0]["state"], "removed");
    assert_eq!(result["items"][1]["state"], "newly_held");
    assert_eq!(result["removed_bytes"], 18);
    assert!(g.managed.absent(&live).await.unwrap());
    let (finished, due): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "SELECT i.finished_at,o.trash_expires_at FROM checklist.object_removal_intents i
         JOIN checklist.objects o ON o.id=i.object_id WHERE i.id=$1",
    )
    .bind(intent)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!((due - finished).whole_hours(), 720);
}

async fn reserve_trash(
    g: &Gear,
    object: Uuid,
    live: &checklist_objects::backend::Locator,
    worker: WorkerPermit,
) -> (Uuid, checklist_objects::backend::Locator) {
    let intent = Uuid::new_v4();
    let trash = g
        .managed
        .locator(&format!("trash/held/2000-01-01/{object}/{intent}"))
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
           (id,object_id,live_revision,live_locator,trash_locator,state,cleanup_worker_id)
         VALUES($1,$2,1,$3,$4,'copying',$5)",
    )
    .bind(intent)
    .bind(object)
    .bind(sqlx::types::Json(live))
    .bind(sqlx::types::Json(&trash))
    .bind(worker.job_id)
    .execute(&g.f.pool)
    .await
    .unwrap();
    (intent, trash)
}

pub async fn exercise() {
    let started = Instant::now();
    let g = Gear::new().await;
    let access = &g.f.owner.access_token;
    ticket(&g.f.pool, "clear", 400).await;
    ticket(&g.f.pool, "held", 390).await;
    ticket(&g.f.pool, "reopened", 380).await;
    ticket(&g.f.pool, "future", 5).await;
    let (clear, live) = g.object("clear", b"clear exact bytes").await;
    let (held, held_locator) = g.object("held", b"held bytes").await;
    let (reopened, reopened_locator) = g.object("reopened", b"reopened bytes").await;
    let (future, future_locator) = g.object("future", b"future bytes").await;

    let backup = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (generation, lease, run) = backup_start(&g, &backup).await;
    g.capture.begin(generation).await.unwrap();
    let source_manifest = backup_finish(&g, generation, &lease, &run, 4).await;
    assert_eq!(source_manifest.len(), 64);

    let p = g
        .routes
        .create(access, PROJECT, &Filter::default(), Some(1))
        .await
        .unwrap();
    assert_eq!(p.summary.item_count, 4);
    let old_cursor = p.next_cursor.as_deref().unwrap();
    sqlx::query("UPDATE checklist.projects SET closed_days=40,settings_revision=2 WHERE id=$1")
        .bind(PROJECT)
        .execute(&g.f.pool)
        .await
        .unwrap();
    let next = g
        .routes
        .page(access, PROJECT, old_cursor, Some(2))
        .await
        .unwrap();
    assert_eq!(next.summary.digest, p.summary.digest);
    assert_eq!(next.items[0].id, held);
    assert_eq!(next.items[0].settings_revision, 1);
    assert_eq!(
        g.routes
            .page(access, OTHER_PROJECT, old_cursor, Some(1))
            .await
            .err()
            .unwrap()
            .code(),
        "CURSOR_RESET"
    );
    let mut edited = old_cursor.to_owned();
    edited.replace_range(
        0..1,
        if old_cursor.starts_with('A') {
            "B"
        } else {
            "A"
        },
    );
    assert_eq!(
        g.routes
            .page(access, PROJECT, &edited, Some(1))
            .await
            .err()
            .unwrap()
            .code(),
        "CURSOR_RESET"
    );

    let stale = g.apply(p.summary.id, &p.summary.digest).await;
    let (stale_permit, stale_lease) = claim(&g.f, stale).await;
    for _ in 0..4 {
        assert_eq!(g.cleanup.step(stale_permit).await.unwrap(), Step::Recorded);
    }
    assert_eq!(g.cleanup.step(stale_permit).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&stale_lease).await.unwrap();
    let stale_result = g
        .routes
        .result(access, PROJECT, stale, 0, Some(4))
        .await
        .unwrap();
    assert_eq!(stale_result["removed_bytes"], 0);
    assert_eq!(stale_result["items"][0]["state"], "changed");

    let current = g
        .routes
        .create(access, PROJECT, &Filter::default(), Some(20))
        .await
        .unwrap();
    assert_eq!(
        current.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        [clear, held, reopened, future]
    );
    assert_eq!(current.items[3].state, "future");
    let args = json!({"schedule_id":current.summary.id,"digest":current.summary.digest});
    let signed = sign_command(&g.f, api::CLEAR_APPLY, Some(PROJECT), &args).await;
    let wrong = json!({"schedule_id":current.summary.id,"digest":"0".repeat(64)});
    assert!(
        g.routes
            .apply(access, PROJECT, &wrong, signed.mutation())
            .await
            .is_err()
    );
    assert!(
        g.routes
            .apply(
                access,
                PROJECT,
                &args,
                Mutation {
                    signature: None,
                    ..signed.mutation()
                }
            )
            .await
            .is_err()
    );

    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES($1,'pending-manifest',1,'held',sha256(convert_to('check','UTF8')),1,clock_timestamp())",
    ).bind(PROJECT).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,'pending-check',1,'held','pending-manifest','fixture','open',clock_timestamp())",
    ).bind(PROJECT).execute(&g.f.pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET revision=revision+1,status_id='open',closed_at=NULL
                 WHERE project_id=$1 AND id='reopened'",
    )
    .bind(PROJECT)
    .execute(&g.f.pool)
    .await
    .unwrap();
    // Another object is due after the review. It cannot join the old manifest.
    ticket(&g.f.pool, "newly-due", 450).await;
    let (new, new_locator) = g.object("newly-due", b"outside frozen set").await;
    let review = g.apply(current.summary.id, &current.summary.digest).await;
    let (permit, _old_lease) = claim(&g.f, review).await;
    assert_eq!(g.cleanup.step(permit).await.unwrap(), Step::Admitted);
    assert!(hold(&g.f.pool, clear, "late-check").await.is_err());
    assert!(sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,'review','late-check','exact',$2,'clear',true)",
    ).bind(clear).bind(PROJECT).execute(&g.f.pool).await.is_err());
    assert!(
        sqlx::query("DELETE FROM checklist.clear_schedules WHERE id=$1")
            .bind(current.summary.id)
            .execute(&g.f.pool)
            .await
            .is_err()
    );

    // Admit a second capture after the removal was admitted. Its real
    // snapshot writer is unreachable until the exact admitted effect drains.
    let (second, second_lease, second_run) = backup_start(&g, &backup).await;
    g.capture.begin(second).await.unwrap();
    let db_path = g.scratch.join("refused-dump");
    let manifest_path = g.scratch.join("refused-manifest");
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected: 5,
    };
    assert!(matches!(
        g.capture
            .materialize(
                second,
                CaptureFiles {
                    database: &db_path,
                    manifest: &manifest_path
                },
                &writer
            )
            .await,
        Err(Error::CaptureBlocked)
    ));
    assert!(!tokio::fs::try_exists(&db_path).await.unwrap());

    // Model a lost DeleteObject response. The exact live key is already
    // absent, while the shared durable worker claim expires before restart.
    g.managed.remove(&live).await.unwrap();
    sqlx::query("UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(permit.job_id).execute(&g.f.pool).await.unwrap();
    let (new_permit, lease) = claim(&g.f, review).await;
    assert!(matches!(
        g.cleanup.step(permit).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Recorded);
    for _ in 0..3 {
        assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Recorded);
    }
    assert_eq!(g.cleanup.step(new_permit).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease).await.unwrap();
    let result = g
        .routes
        .result(access, PROJECT, review, 0, Some(10))
        .await
        .unwrap();
    println!("frozen clear result {result}");
    assert_eq!(result["removed_bytes"], 17);
    assert_eq!(result["item_count"], 4);
    assert_eq!(result["items"][1]["reason"], "pending_check");
    let items = result["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| i["state"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["removed", "newly_held", "changed", "skipped"]
    );
    assert!(
        items
            .iter()
            .all(|entry| entry["object_id"] != new.to_string())
    );
    for locator in [
        &held_locator,
        &reopened_locator,
        &future_locator,
        &new_locator,
    ] {
        assert!(!g.managed.absent(locator).await.unwrap());
    }
    let _: String = backup_finish(&g, second, &second_lease, &second_run, 5).await;

    let single = g
        .routes
        .create(
            access,
            PROJECT,
            &Filter {
                ticket_id: Some("newly-due".into()),
                ..Filter::default()
            },
            None,
        )
        .await
        .unwrap();
    let queued = g.apply(single.summary.id, &single.summary.digest).await;
    let (permit_new, lease_new) = claim(&g.f, queued).await;
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Admitted);
    assert!(!g.managed.absent(&new_locator).await.unwrap());
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Recorded);
    assert!(g.managed.absent(&new_locator).await.unwrap());
    assert_eq!(g.cleanup.step(permit_new).await.unwrap(), Step::Finished);
    g.f.store.complete_job(&lease_new).await.unwrap();

    // The hold is measured from the finished removal, not the copy.
    let (trash, at, due): (String, OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "SELECT o.trash_key,i.finished_at,o.trash_expires_at FROM checklist.objects o
         JOIN checklist.object_removal_intents i ON i.object_id=o.id
         WHERE o.id=$1 AND i.state='reconciled'",
    )
    .bind(clear)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!((due - at).whole_hours(), 720);
    assert!(matches!(
        g.cleanup.release(clear).await,
        Err(Error::Changed)
    ));
    assert!(
        !g.managed
            .absent(&g.managed.locator(&trash).unwrap())
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE checklist.objects SET trashed_at=clock_timestamp()-interval '32 days',
         trash_expires_at=clock_timestamp()-interval '1 day' WHERE id=$1",
    )
    .bind(clear)
    .execute(&g.f.pool)
    .await
    .unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    let trash_hold = g
        .cleanup
        .hold_trash(
            &mut tx,
            &Issuer {
                id: OWNER_ID,
                owner: true,
                capability: "trash_restore",
                write: true,
            },
            PROJECT,
            clear,
            2,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut bytes = Vec::new();
    g.cleanup.read_trash(trash_hold, &mut bytes).await.unwrap();
    assert_eq!(bytes, b"clear exact bytes");
    assert!(matches!(
        g.cleanup.release(clear).await,
        Err(Error::Changed)
    ));
    sqlx::query("UPDATE checklist.storage_holds SET state='released' WHERE id=$1")
        .bind(trash_hold.to_string())
        .execute(&g.f.pool)
        .await
        .unwrap();
    g.cleanup.release(clear).await.unwrap();
    assert!(
        g.managed
            .absent(&g.managed.locator(&trash).unwrap())
            .await
            .unwrap()
    );

    portable(&g, &backup, generation, &source_manifest).await;
    retirement_order(&g, generation, clear, permit.job_id).await;
    println!(
        "object retention and backup gate cases: {:.2}s",
        started.elapsed().as_secs_f64()
    );
}

async fn portable(g: &Gear, backup: &BackupRecords, generation: Uuid, source_manifest: &str) {
    let access = &g.f.owner.access_token;
    let args = json!({"backup_id":generation,"format_version":1});
    let proof = sign_command(&g.f, api::BACKUP_EXPORT, Some(PROJECT), &args).await;
    let denied = g
        .routes
        .export(access, PROJECT, &args, proof.mutation())
        .await
        .unwrap()
        .outcome;
    assert!(
        matches!(denied,ReceiptOutcome::Terminal(Terminal::Failure {code,..}) if code=="PORTABLE_PROJECTION_REQUIRED")
    );

    let restore_args = json!({"backup_id":generation});
    let restore_proof = sign_command(&g.f, "restore_preview", None, &restore_args).await;
    let restore = backup_api::submit(
        backup,
        access,
        None,
        Method::RestorePreview,
        &restore_args,
        restore_proof.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    let (restore_id, lease, run) = start(&g.f, restore, Scope::Installation).await;
    let mut tx = g.f.pool.begin().await.unwrap();
    assert!(
        backup_records::begin_restore(&mut tx, &run, &lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    let output = g.scratch.join("owned-recovery-stage");
    let staged = g
        .capture
        .stage_recovery(restore_id, generation, &output)
        .await
        .unwrap();
    assert_eq!(staged.generation(), generation);
    assert_eq!(staged.incarnation(), g.f.store.identity().incarnation);
    assert_eq!(staged.object_count(), 4);
    assert!(
        tokio::fs::read(output.join("database.pg"))
            .await
            .unwrap()
            .starts_with(b"PGDMP")
    );
    let mut tx = g.f.pool.begin().await.unwrap();
    register_projection(&mut tx, PROJECT, &staged, projection())
        .await
        .unwrap();
    assert!(
        register_projection(&mut tx, OTHER_PROJECT, &staged, projection())
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    register_projection(&mut tx, PROJECT, &staged, projection())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    g.f.store
        .finish_operation(
            owner(),
            Scope::Installation,
            &run,
            &lease,
            &Runner,
            async |_| {
                Ok(checklist_store::admission::TransactionWork::new(
                    Terminal::Failure {
                        code: "FIXTURE_STAGE_CONSUMED".into(),
                        body: None,
                    },
                ))
            },
        )
        .await
        .unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    backup_records::release_restore_hold(&mut tx, restore_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let proof = sign_command(&g.f, api::BACKUP_EXPORT, Some(PROJECT), &args).await;
    let accepted = g
        .routes
        .export(access, PROJECT, &args, proof.mutation())
        .await
        .unwrap()
        .outcome;
    let scope = Scope::Project {
        id: PROJECT,
        grant_generation: 1,
    };
    let (export, lease, run) = start(&g.f, accepted, scope).await;
    let mut wrong = projection();
    let Ok(PortablePart::Project(row)) = &mut wrong[0] else {
        unreachable!();
    };
    row.name = "Different but structurally valid".into();
    assert!(matches!(
        g.publisher
            .prepare(
                export,
                staged.manifest_sha256(),
                &g.scratch.join("wrong-projection"),
                wrong
            )
            .await,
        Err(Error::Unproved)
    ));
    let reserved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.objects WHERE object_key LIKE 'portable/'||$1||'/%'",
    )
    .bind(export.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(reserved, 0, "bad projection reserved permanent part IDs");

    // Seed the exact first reservation with no S3 effect, as if the worker
    // had stopped immediately after committing that row.
    let slot = serde_json::to_vec(&(export, 0)).unwrap();
    let hash = ring::digest::digest(&ring::digest::SHA256, &slot);
    let mut id: [u8; 16] = hash.as_ref()[..16].try_into().unwrap();
    id[6] = (id[6] & 0x0f) | 0x80;
    id[8] = (id[8] & 0x3f) | 0x80;
    let part_id = Uuid::from_bytes(id);
    let part_locator = g
        .exports
        .locator(&format!("portable/{export}/{part_id}"))
        .unwrap();
    let [first_part, _] = projection();
    let part_bytes = serde_json::to_vec(&first_part.unwrap()).unwrap();
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ($1,$1,'export',1,1,$2,'portable_export',$3,'export',octet_length($4::bytea),sha256($4),
                  'verifying',now(),now())",
    ).bind(part_id).bind(part_locator.bucket()).bind(part_locator.key()).bind(part_bytes)
        .execute(&g.f.pool).await.unwrap();
    assert!(g.exports.absent(&part_locator).await.unwrap());
    assert_export_unpublished(&g.f.pool, export).await;
    let draft = g
        .publisher
        .prepare(
            export,
            staged.manifest_sha256(),
            &g.scratch.join("good-projection"),
            projection(),
        )
        .await
        .unwrap();
    assert!(!g.exports.absent(&part_locator).await.unwrap());
    assert_export_unpublished(&g.f.pool, export).await;
    g.f.store
        .finish_operation(owner(), scope, &run, &lease, &Runner, async |tx| {
            api::finish_export(tx, &draft).await
        })
        .await
        .unwrap();
    let final_state =
        g.f.store
            .operation_get(owner(), scope, export, &Runner)
            .await
            .unwrap()
            .state;
    let checklist_store::admission::OperationState::Succeeded(ReceiptBody::Inline(data)) =
        final_state
    else {
        panic!("export projection failed: {final_state:?}");
    };
    assert_eq!(data["part_count"], 2);
    let manifest_id: Uuid = data["manifest_id"].as_str().unwrap().parse().unwrap();
    let mut part = PartRequest {
        export_id: export,
        manifest_sha256: data["manifest_sha256"].as_str().unwrap().into(),
        part_id: manifest_id,
    };
    let first = g.routes.part(access, PROJECT, &part).await.unwrap();
    let replay = g.routes.part(access, PROJECT, &part).await.unwrap();
    assert_eq!(first.object_id, manifest_id);
    assert_eq!(first.sha256, replay.sha256);
    assert_ne!(
        first.signed.headers.get("x-checklist-grant"),
        replay.signed.headers.get("x-checklist-grant")
    );
    part.part_id = part_id;
    let exact = g.routes.part(access, PROJECT, &part).await.unwrap();
    let grant = exact.signed.headers["x-checklist-grant"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let epoch = exact.signed.binding.authority_epoch;
    let incarnation = g.f.store.identity().incarnation;
    check_portable_edge(&g.f.pool, export, part_id, grant, incarnation, epoch).await;
    part.part_id = manifest_id;
    assert!(g.routes.part(access, OTHER_PROJECT, &part).await.is_err());
    let recovery_id: Uuid =
        sqlx::query_scalar("SELECT manifest_object FROM checklist.backup_generations WHERE id=$1")
            .bind(generation.to_string())
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    part.part_id = recovery_id;
    assert!(g.routes.part(access, PROJECT, &part).await.is_err());
    part.part_id = manifest_id;
    part.manifest_sha256 = source_manifest.into();
    assert!(g.routes.part(access, PROJECT, &part).await.is_err());
    part.manifest_sha256 = data["manifest_sha256"].as_str().unwrap().into();
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=2 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(OWNER_ID)
    .execute(&g.f.pool)
    .await
    .unwrap();
    assert!(g.routes.part(access, PROJECT, &part).await.is_err());
    let mut tx = g.f.pool.begin().await.unwrap();
    assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.rollback().await.unwrap();
    let state: String = sqlx::query_scalar("SELECT state FROM checklist.objects WHERE id=$1")
        .bind(manifest_id)
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
    assert_eq!(state, "expired");
}

async fn assert_export_unpublished(pool: &PgPool, export: Uuid) {
    let published: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.portable_exports WHERE id=$1)
          OR EXISTS(SELECT FROM checklist.transfer_grants WHERE portable_export_id=$1)",
    )
    .bind(export)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!published);
}

async fn portable_edge(db: &mut PgConnection, grant: Uuid, incarnation: Uuid, epoch: i64) -> bool {
    sqlx::query_scalar("SELECT checklist.lock_portable_transfer($1,$2,$3,$4)")
        .bind(grant)
        .bind(incarnation)
        .bind(OWNER_PRINCIPAL)
        .bind(epoch)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn check_portable_edge(
    pool: &PgPool,
    export: Uuid,
    object: Uuid,
    grant: Uuid,
    incarnation: Uuid,
    epoch: i64,
) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = '1500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = '1500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Normally the FK protects membership. Remove it only inside this
    // disposable transaction to prove the read-time edge fence independently.
    sqlx::query(
        "ALTER TABLE checklist.transfer_grants
                 DROP CONSTRAINT transfer_grants_portable_export_id_object_id_fkey",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("DELETE FROM checklist.portable_export_items WHERE export_id=$1 AND object_id=$2")
        .bind(export)
        .bind(object)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
    tx.rollback().await.unwrap();

    for statement in [
        "UPDATE checklist.transfer_grants SET expected_bytes=expected_bytes+1 WHERE id=$1",
        "UPDATE checklist.transfer_grants SET source_scope=sha256('changed') WHERE id=$1",
        "UPDATE checklist.transfer_grants SET portable_object_version=portable_object_version+1 WHERE id=$1",
        "UPDATE checklist.transfer_grants SET portable_manifest_digest=NULL,portable_object_sha256=NULL,
             portable_object_version=NULL WHERE id=$1",
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL statement_timeout = '1500ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(statement)
            .bind(grant)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(!portable_edge(&mut tx, grant, incarnation, epoch).await);
        tx.rollback().await.unwrap();
    }
}

fn projection() -> [Result<PortablePart, Error>; 2] {
    [
        Ok(PortablePart::Project(PortableProject {
            id: PROJECT.into(),
            name: "Fixture".into(),
            archived: false,
        })),
        Ok(PortablePart::Tickets(vec![PortableTicket {
            project_id: PROJECT.into(),
            id: "clear".into(),
            key: "CL-1".into(),
            title: "Clear reviewed object".into(),
            kind: None,
            priority: None,
            archived: false,
        }])),
    ]
}

async fn retirement_order(g: &Gear, generation: Uuid, object: Uuid, worker: Uuid) {
    let id = generation.to_string();
    let (generation_order,job):(i64,String)=sqlx::query_as(
        "SELECT g.cleanup_proof_order,w.target_id::text
         FROM checklist.backup_generations g CROSS JOIN checklist.worker_jobs w WHERE g.id=$1 AND w.id=$2",
    ).bind(&id).bind(worker).fetch_one(&g.f.pool).await.unwrap();
    let release:Option<OffsetDateTime>=sqlx::query_scalar(
        "SELECT released_at FROM checklist.backup_object_pins WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3",
    ).bind(&id).bind(object).bind(worker).fetch_one(&g.f.pool).await.unwrap();
    assert!(release.is_some());
    let mut tx = g.f.pool.begin().await.unwrap();
    let failure =
        sqlx::query("DELETE FROM checklist.backup_objects WHERE backup_id=$1 AND object_id=$2")
            .bind(&id)
            .bind(object)
            .execute(&mut *tx)
            .await
            .unwrap_err();
    assert_eq!(
        failure.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    tx.rollback().await.unwrap();

    let locator:serde_json::Value=sqlx::query_scalar(
        "SELECT jsonb_build_object('object_id',m.id,'bucket',m.bucket,'key',m.object_key,
                   'object_revision',m.revision,'provider_version',m.provider_version,'size',m.size,'sha256',encode(m.sha256,'hex'))
         FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object WHERE g.id=$1",
    ).bind(&id).fetch_one(&g.f.pool).await.unwrap();
    let intent = json!({"intent_id":Uuid::new_v4(),"manifest":locator});
    sqlx::query(
        "UPDATE checklist.backup_generations SET state='retiring',retirement=$2 WHERE id=$1",
    )
    .bind(&id)
    .bind(&intent)
    .execute(&g.f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.storage_jobs SET last_backup_proof_order=$2 WHERE id=$1")
        .bind(&job)
        .bind(generation_order)
        .execute(&g.f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_job_descriptor_pages
            (project_id,job_id,page_id,page_generation,first_item,item_count,last_backup_proof_order)
         VALUES($1,$2,'proof-audit-page','fixture-generation',0,1,$3)",
    ).bind(PROJECT).bind(&job).bind(generation_order).execute(&g.f.pool).await.unwrap();
    let pruned = g.capture.retire(generation, &intent).await.unwrap();
    let replay = g.capture.retire(generation, &intent).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    api::finish_prune(&mut tx, pruned).await.unwrap();
    api::finish_prune(&mut tx, replay).await.unwrap();
    tx.commit().await.unwrap();
    let actual: (String, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT g.state,g.cleanup_proof_order,j.last_backup_proof_order,p.last_backup_proof_order,
           (SELECT count(*) FROM checklist.backup_object_pins WHERE backup_id=g.id),
           (SELECT count(*) FROM checklist.backup_objects WHERE backup_id=g.id)
         FROM checklist.backup_generations g CROSS JOIN checklist.storage_jobs j
         JOIN checklist.storage_job_descriptor_pages p ON p.job_id=j.id
         WHERE g.id=$1 AND j.id=$2",
    )
    .bind(&id)
    .bind(job)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(
        actual,
        (
            "retired".into(),
            generation_order,
            generation_order,
            generation_order,
            0,
            0
        )
    );
}

fn proc_memory() -> (u64, u64) {
    let data = std::fs::read_to_string("/proc/self/status").expect("Linux gate process memory");
    let value = |key| {
        data.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    (value("VmRSS:"), value("VmHWM:"))
}

pub async fn schedule_page_bytes() {
    let g = Gear::new().await;
    let project = "p".repeat(384);
    let ticket = "t".repeat(384);
    let name = "\"\\".repeat(90);
    let mut tx = g.f.pool.begin().await.unwrap();
    for statement in [
        "INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,
         policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
         next_ticket_number,next_epic_number,next_triage_number)
         VALUES($1,1,'Long legacy project','LONG','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_removal_fences(project_id) VALUES($1)",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'done',1,'Done','done',1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','LONG-1',1,'Fixture')",
    ] {
        sqlx::query(statement)
            .bind(&project)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
                 VALUES($1,$2,1,'[]')",
    )
    .bind(&project)
    .bind(OWNER_ID)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,closed_at)
                 VALUES($1,$2,'LONG-2',1,'epic','done','Legacy ticket','ready',now()-interval '365 days')")
        .bind(&project).bind(&ticket).execute(&mut *tx).await.unwrap();
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "WITH ids AS MATERIALIZED (SELECT gen_random_uuid() id FROM generate_series(1,201)), inserted AS (
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                 bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT id,id,$1,$2,'attachment',1,1,$3,
                'projects/'||$1||'/tickets/'||$2||'/attachment/'||id::text||'/v1/test',
                $4,1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids RETURNING id)
         SELECT id FROM inserted ORDER BY id",
    ).bind(&project).bind(&ticket).bind(g.managed.bucket()).bind(&name).fetch_all(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let access = &g.f.owner.access_token;
    let mut page = g
        .routes
        .create(access, &project, &Filter::default(), Some(200))
        .await
        .unwrap();
    assert_eq!(page.summary.item_count, 201);
    let digest = page.summary.digest.clone();
    let mut observed = Vec::new();
    let mut max_bytes = 0;
    loop {
        let bytes = serde_json::to_vec(&page).unwrap().len();
        assert!(
            bytes <= 256 * 1024,
            "serialized schedule page was {bytes} bytes"
        );
        max_bytes = max_bytes.max(bytes);
        assert_eq!(page.summary.digest, digest);
        assert!(page.items.iter().all(|row| row.display_name == name));
        observed.extend(page.items.into_iter().map(|row| row.id));
        assert_eq!(page.has_more, page.next_cursor.is_some());
        let Some(cursor) = page.next_cursor else {
            break;
        };
        page = g
            .routes
            .page(access, &project, &cursor, Some(200))
            .await
            .unwrap();
    }
    assert_eq!(observed, expected);
    println!("Largest full page of escape-heavy legacy items: {max_bytes} bytes");
}

pub async fn large_schedule() {
    let (baseline, prior_peak) = proc_memory();
    let started = Instant::now();
    let g = Gear::new().await;
    ticket(&g.f.pool, "large", 365).await;
    let seeded=sqlx::query(
        "WITH ids AS MATERIALIZED (SELECT gen_random_uuid() id FROM generate_series(1,20000))
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                 bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT id,id,$1,'large','attachment',1,1,$2,
                'projects/'||$1||'/tickets/large/attachment/'||id::text||'/v1/test',
                'test',1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids",
    ).bind(PROJECT).bind(g.managed.bucket()).execute(&g.f.pool).await.unwrap().rows_affected();
    assert_eq!(seeded, 20_000);
    let seed_time = started.elapsed();
    let sample = Instant::now();
    let (before, before_peak) = proc_memory();
    let access = &g.f.owner.access_token;
    let filter = Filter {
        ticket_id: Some("large".into()),
        ..Filter::default()
    };
    let first = g
        .routes
        .create(access, PROJECT, &filter, Some(200))
        .await
        .unwrap();
    let first_page = sample.elapsed();
    assert_eq!(first.summary.item_count, 20_000);
    assert_eq!(first.summary.logical_bytes, 20_000);
    let mut last = None;
    let mut count = 0;
    let mut page = first;
    let digest = page.summary.digest.clone();
    let mut pages = 0;
    loop {
        for item in &page.items {
            let order = (item.due_at, item.id);
            assert!(last.is_none_or(|old| old < order));
            last = Some(order);
            count += 1;
        }
        pages += 1;
        assert_eq!(page.summary.digest, digest);
        assert!(page.items.len() <= 200);
        let Some(cursor) = page.next_cursor else {
            break;
        };
        page = g
            .routes
            .page(access, PROJECT, &cursor, Some(200))
            .await
            .unwrap();
    }
    let (after, peak) = proc_memory();
    assert_eq!((count, pages), (20_000, 100));
    assert!(
        peak.saturating_sub(before_peak) <= 32 * 1024,
        "schedule Rust RSS grew over 32 MiB"
    );
    println!(
        "20,000 versions and {pages} pages: seed {seed_time:.3?}, first page {first_page:.3?}, all pages {:.3?}, VmRSS {baseline}/{before}/{after} KiB, VmHWM {prior_peak}/{before_peak}/{peak} KiB [initial/pre-schedule/post-schedule]",
        sample.elapsed()
    );
    ticket(&g.f.pool, "overflow", 365).await;
    sqlx::query(
        "WITH id AS (SELECT gen_random_uuid() AS value)
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                  bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT value,value,$1,'overflow','attachment',1,1,$2,
                 'projects/'||$1||'/tickets/overflow/attachment/'||value::text||'/v1/test','test',
                 1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM id",
    ).bind(PROJECT).bind(g.managed.bucket()).execute(&g.f.pool).await.unwrap();
    assert!(
        g.routes
            .create(access, PROJECT, &Filter::default(), Some(200))
            .await
            .is_err()
    );
    assert_eq!(
        g.routes
            .create(
                access,
                PROJECT,
                &Filter {
                    ticket_id: Some("overflow".into()),
                    ..Filter::default()
                },
                None
            )
            .await
            .unwrap()
            .summary
            .item_count,
        1
    );
}

pub async fn real_pg_dump() {
    use checklist_objects::backups::PgDump;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::{process::Stdio, str::FromStr};

    let started = Instant::now();
    let dsn = env::var("CHECKLIST_TEST_DATABASE_URL").expect("disposable loopback PostgreSQL 19");
    let connect = PgConnectOptions::from_str(&dsn).unwrap();
    assert_eq!(connect.get_host(), "127.0.0.1");
    assert_eq!(connect.get_username(), "postgres");
    assert!(dsn.starts_with("postgresql://postgres@127.0.0.1:"));
    let root =
        PathBuf::from(env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").expect("owned private scratch"));
    let tools =
        PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").expect("PostgreSQL 19 client tools"));
    let fixture = Fixture::new().await;
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    let target = format!("isolated_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {target}")))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let services = root.join("pg_service.conf");
    let settings = format!(
        "[capture]\nhost=127.0.0.1\nport={}\nuser=postgres\ndbname={db}\nsslmode=disable\n\
                          [restore]\nhost=127.0.0.1\nport={}\nuser=postgres\ndbname={target}\nsslmode=disable\n",
        connect.get_port(),
        connect.get_port()
    );
    tokio::fs::write(&services, settings).await.unwrap();

    sqlx::raw_sql(
        "CREATE TABLE public.snapshot_gate(marker text PRIMARY KEY);
                   INSERT INTO public.snapshot_gate VALUES ('before');",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let mut snapshot = fixture
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .unwrap();
    let token: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
        .fetch_one(&mut *snapshot)
        .await
        .unwrap();
    sqlx::query("INSERT INTO public.snapshot_gate VALUES ('after')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let writer = PgDump {
        program: tools.join("pg_dump"),
        service_file: services.clone(),
        service: "capture".into(),
    };
    let captured = Instant::now();
    let mut dump = Vec::new();
    writer.write(&token, &mut dump).await.unwrap();
    let capture_time = captured.elapsed();
    snapshot.commit().await.unwrap();
    let restored = Instant::now();
    let mut restore = tokio::process::Command::new(tools.join("pg_restore"))
        .env_clear()
        .env("PGSERVICEFILE", &services)
        .env("PGSERVICE", "restore")
        .args([
            "--no-password",
            "--no-owner",
            "--no-privileges",
            "--exit-on-error",
            "--single-transaction",
            "--dbname=service=restore",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    restore
        .stdin
        .take()
        .unwrap()
        .write_all(&dump)
        .await
        .unwrap();
    assert!(
        restore.wait().await.unwrap().success(),
        "pg_restore failed in isolated fixture"
    );
    let isolated = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(connect.database(&target))
        .await
        .unwrap();
    let marks: Vec<String> =
        sqlx::query_scalar("SELECT marker FROM public.snapshot_gate ORDER BY marker")
            .fetch_all(&isolated)
            .await
            .unwrap();
    assert_eq!(marks, ["before"]);
    let live_count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.snapshot_gate")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(live_count, 2);
    let (schema_history, scope): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM public._sqlx_migrations),
                (SELECT count(*) FROM checklist.projects)",
    )
    .fetch_one(&isolated)
    .await
    .unwrap();
    assert!(schema_history > 0);
    assert_eq!(scope, 2);
    println!(
        "real pg_dump: capture {capture_time:.3?}, isolated pg_restore plus verification {:.3?}, total {:.3?}",
        restored.elapsed(),
        started.elapsed()
    );
    isolated.close().await;
}

pub async fn private_worker_keeps_capture_ciphertext_only() {
    use checklist_api::registry::private_backup::{BackupWorker, WorkerStorage};
    use sqlx::postgres::PgConnectOptions;
    use std::str::FromStr;

    let g = Gear::new().await;
    ticket(&g.f.pool, "private-capture", 300).await;
    let payload = b"synthetic managed backup contents for the capture test";
    g.object("private-capture", payload).await;
    let connect =
        PgConnectOptions::from_str(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    assert_eq!(connect.get_host(), "127.0.0.1");
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&g.f.pool)
        .await
        .unwrap();
    let conf = g.scratch.join("pg-service.conf");
    tokio::fs::write(&conf, format!("[checklist-backup]\nhost=127.0.0.1\nport={}\nuser=postgres\ndbname={db}\nsslmode=disable\n",
        connect.get_port())).await.unwrap();
    let work = g.scratch.join("worker");
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .await
        .unwrap();
    let interrupted = g.scratch.join("interrupted-dump");
    tokio::fs::write(
        &interrupted,
        b"#!/bin/sh\nprintf 'PGDMP synthetic interrupted fixture'\nexit 9\n",
    )
    .await
    .unwrap();
    tokio::fs::set_permissions(&interrupted, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let incarnation = g.f.store.identity().incarnation;
    for (program, state) in [
        (tools.join("pg_dump"), "complete"),
        (interrupted, "incomplete"),
    ] {
        let args = json!({"reason":"synthetic private worker capture"});
        let signature = sign_command(&g.f, Method::Create.name(), None, &args).await;
        let accepted = backup_api::submit(
            &service,
            &g.f.owner.access_token,
            None,
            Method::Create,
            &args,
            signature.mutation(),
        )
        .await
        .unwrap();
        let ReceiptOutcome::Operation(operation) = &accepted.outcome else {
            panic!("expected the private backup operation");
        };
        let mut worker = BackupWorker::new(
            g.f.pool.clone(),
            incarnation,
            WorkerStorage {
                managed: g.managed.clone(),
                recovery: g.recovery.clone(),
                export: g.exports.clone(),
            },
            program,
            conf.clone(),
            work.clone(),
        )
        .unwrap();
        assert!(worker.turn(&g.f.store).await.unwrap());
        let actual: String =
            sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
                .bind(operation.id.to_string())
                .fetch_one(&g.f.pool)
                .await
                .unwrap();
        assert_eq!(actual, state);
        let mut dir = tokio::fs::read_dir(work.join(operation.id.to_string()))
            .await
            .unwrap();
        assert!(
            dir.next_entry().await.unwrap().is_none(),
            "terminal capture scratch"
        );
        let mut directories = vec![g.backup_root.clone()];
        let mut artifacts = 0;
        while let Some(path) = directories.pop() {
            let mut dir = tokio::fs::read_dir(path).await.unwrap();
            while let Some(entry) = dir.next_entry().await.unwrap() {
                if entry.file_type().await.unwrap().is_dir() {
                    directories.push(entry.path());
                } else {
                    artifacts += 1;
                    let bytes = tokio::fs::read(entry.path()).await.unwrap();
                    assert!(bytes.starts_with(b"age-encryption.org/v1\n"));
                    assert!(!bytes.windows(5).any(|part| part == b"PGDMP"));
                    assert!(!bytes.windows(payload.len()).any(|part| part == payload));
                }
            }
        }
        assert_eq!(
            artifacts, 3,
            "only the finished generation's exact artifacts"
        );
    }
}
