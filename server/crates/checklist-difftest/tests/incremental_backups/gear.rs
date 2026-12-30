//! Shared disposable PostgreSQL 19 + Garage harness for CL-704 regressions.
use crate::{
    backup_identity,
    identity_fixture::{Fixture, OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command},
};
use checklist_api::backup_records as backup_api;
use checklist_api_backup::{BackupWorker, WorkerStorage};
use checklist_domain::backup_records::Method;
use checklist_object_delta::incremental::WalSnapshotConfig;
use checklist_object_operations::{
    StorageError,
    backups::ExactStorage,
};
use checklist_object_recovery::backups::{
    CaptureFiles, Captures, SnapshotWriter, VerifiedCapture,
};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, OperationRun, ReceiptOutcome, Scope, Terminal,
    queues::{Lease, WorkerLane},
};
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    str::FromStr,
    time::Duration,
};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub(crate) struct Gear {
    pub(crate) f: Fixture,
    pub(crate) managed: ExactStorage,
    pub(crate) recovery: ExactStorage,
    pub(crate) exports: ExactStorage,
    pub(crate) capture: Captures,
    pub(crate) scratch: PathBuf,
    pub(crate) backup_root: PathBuf,
}

pub(crate) struct WorkerEnv {
    pub(crate) tools: PathBuf,
    pub(crate) conf: PathBuf,
    pub(crate) work: PathBuf,
    pub(crate) wal_dir: Option<PathBuf>,
}

pub(crate) struct FixtureDump;

impl SnapshotWriter for FixtureDump {
    async fn write(&self, _snapshot: &str, out: &mut (impl AsyncWrite + Unpin + Send)) -> Result<(), StorageError> {
        out.write_all(b"PGDMP-cl704-regression-fixture").await.map_err(|_| StorageError::Unproved)
    }
}

pub(crate) struct FailingDump;

impl SnapshotWriter for FailingDump {
    async fn write(&self, _snapshot: &str, _out: &mut (impl AsyncWrite + Unpin + Send)) -> Result<(), StorageError> {
        Err(StorageError::Unproved)
    }
}

pub(crate) struct Runner;

impl Authorize for Runner {
    async fn authorize(
        &self,
        _: &mut sqlx::PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), checklist_store_core::Error> {
        Ok(())
    }
}

pub(crate) fn owner() -> Caller<'static> {
    Caller::Issuer {
        id: OWNER_ID,
        principal: OWNER_PRINCIPAL,
        kind: IssuerKind::OwnerDevice,
        generation: 1,
        authority_epoch: 1,
    }
}

fn gate_const(name: &str) -> &'static str {
    const SRC: &str =
        include_str!("../../../checklist-transfer-edge/src/transfer_edge/qualification/mod.rs");
    let tag = format!("const {name}: &str = \"");
    SRC.lines()
        .find_map(|line| line.strip_prefix(&tag)?.strip_suffix("\";"))
        .unwrap()
}

impl Gear {
    pub(crate) async fn new() -> Self {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        let origin = format!("http://{}", env::var("CHECKLIST_TEST_S3_ADDR").unwrap());
        let (key, secret, m_name, e_name) =
            (gate_const("KEY"), gate_const("SECRET"), gate_const("MANAGED"), gate_const("EXPORTS"));
        let connect = |b| ExactStorage::connect(&origin, "us-east-1", key, secret, None, b).unwrap();
        let (scratch, backup_root, age_key) = init_scratch().await;
        let rec = || ExactStorage::backup_root_with_identity(&backup_root, &age_key).unwrap();
        let capture = make_capture(&f, connect(m_name), rec(), None);
        Self {
            f,
            managed: connect(m_name),
            recovery: rec(),
            exports: connect(e_name),
            capture,
            scratch,
            backup_root,
        }
    }

    pub(crate) fn service(&self) -> BackupRecords {
        BackupRecords::new(self.f.store.clone(), self.f.service.clone())
    }

    pub(crate) async fn seed_ticket(&self, id: &str) {
        for sql in [
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,'done',1,'Done','done',1) ON CONFLICT DO NOTHING",
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES($1,'epic','EP-1',1,'Fixture') ON CONFLICT DO NOTHING",
        ] {
            sqlx::query(sql).bind(PROJECT).execute(&self.f.pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO checklist.tickets
               (project_id,id,key,revision,epic_id,status_id,title,readiness,closed_at)
             VALUES($1,$2,$2,1,'epic','done',$2,'ready',clock_timestamp()-interval '300 days')
             ON CONFLICT DO NOTHING",
        )
        .bind(PROJECT)
        .bind(id)
        .execute(&self.f.pool)
        .await
        .unwrap();
    }

    pub(crate) async fn seed_object(&self, ticket: &str, body: &[u8]) -> Uuid {
        let id = Uuid::new_v4();
        let loc = self
            .managed
            .locator(&format!("projects/{PROJECT}/tickets/{ticket}/attachment/{id}/v1/body"))
            .unwrap();
        let proof = self.managed.upload_bytes(&loc, body).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.objects
               (id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$1,$2,$3,'attachment',1,1,$4,$5,'body',$6,$7,'available',now(),now())",
        )
        .bind(id)
        .bind(PROJECT)
        .bind(ticket)
        .bind(loc.bucket())
        .bind(loc.key())
        .bind(proof.bytes as i64)
        .bind(proof.sha256.as_slice())
        .execute(&self.f.pool)
        .await
        .unwrap();
        id
    }

    pub(crate) async fn worker_env(&self, wal_dir: Option<PathBuf>) -> WorkerEnv {
        let opts = PgConnectOptions::from_str(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
        let db: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&self.f.pool)
            .await
            .unwrap();
        let conf = self.scratch.join("pg-service.conf");
        let body = format!(
            "[checklist-backup]\nhost=127.0.0.1\nport={0}\nuser=postgres\ndbname={db}\nsslmode=disable\n\
             [checklist-restore]\nhost=127.0.0.1\nport={0}\nuser=postgres\ndbname=postgres\nsslmode=disable\n",
            opts.get_port()
        );
        tokio::fs::write(&conf, body).await.unwrap();
        let work = self.scratch.join(format!("worker-{}", Uuid::new_v4().simple()));
        tokio::fs::DirBuilder::new().mode(0o700).create(&work).await.unwrap();
        let restore_pg = work.join("restore-postgres");
        let restore_dsn = format!("postgresql://postgres@127.0.0.1:{}/postgres?sslmode=disable\n", opts.get_port());
        tokio::fs::write(&restore_pg, restore_dsn).await.unwrap();
        tokio::fs::set_permissions(&restore_pg, std::fs::Permissions::from_mode(0o600)).await.unwrap();
        WorkerEnv {
            tools: PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap()),
            conf,
            work,
            wal_dir,
        }
    }

    pub(crate) fn make_worker(&self, env: &WorkerEnv) -> BackupWorker {
        let mut w = BackupWorker::new(
            self.f.pool.clone(),
            self.f.store.identity().incarnation,
            WorkerStorage {
                managed: self.managed.clone(),
                recovery: self.recovery.clone(),
                export: self.exports.clone(),
            },
            env.tools.join("pg_dump"),
            env.conf.clone(),
            env.work.clone(),
        )
        .unwrap();
        if let Some(dir) = &env.wal_dir {
            w = w.with_wal_state_dir(dir.clone());
        }
        w
    }
}

async fn init_scratch() -> (PathBuf, PathBuf, PathBuf) {
    let base = PathBuf::from(env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").unwrap())
        .join(format!("cl704-reg-{}", Uuid::new_v4().simple()));
    let backup_root = base.join("backup-root");
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&backup_root)
        .await
        .unwrap();
    let key = base.join("age.key");
    backup_identity::write(&key);
    tokio::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    (base, backup_root, key)
}

async fn submit_owner_command(
    g: &Gear,
    service: &BackupRecords,
    method: Method,
    args: &Value,
) -> ReceiptOutcome {
    let proof = sign_command(&g.f, method.name(), None, args).await;
    backup_api::submit(service, &g.f.owner.access_token, None, method, args, proof.mutation())
        .await
        .unwrap()
        .outcome
}

pub(crate) async fn submit_backup_op(
    g: &Gear,
    service: &BackupRecords,
    method: Method,
    args: &Value,
) -> Uuid {
    let ReceiptOutcome::Operation(op) = submit_owner_command(g, service, method, args).await else {
        panic!("expected operation for {}", method.name());
    };
    op.id
}

pub(crate) async fn start_backup(g: &Gear, service: &BackupRecords) -> (Uuid, Lease, OperationRun) {
    let op_id = submit_backup_op(g, service, Method::Create, &json!({"reason": "cl704-reg"})).await;
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = g.f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, op_id.to_string());
    let run = g.f.store.start_operation(owner(), Scope::Installation, op_id, &lease, &Runner)
        .await
        .unwrap();
    (op_id, lease, run)
}

async fn materialize_and_finish(
    g: &Gear,
    service: &BackupRecords,
    capture: &Captures,
    writer: &impl SnapshotWriter,
) -> Uuid {
    let (op, lease, run) = start_backup(g, service).await;
    capture.begin(op).await.unwrap();
    let (db, mf) = (g.scratch.join(format!("db-{op}")), g.scratch.join(format!("mf-{op}")));
    let files = CaptureFiles { database: &db, manifest: &mf };
    let verified = capture.materialize(op, files, writer).await.unwrap();
    files.retire().await.unwrap();
    finish_capture_op(g, op, &lease, &run, verified).await;
    op
}

pub(crate) async fn run_generation(g: &Gear, service: &BackupRecords) -> Uuid {
    materialize_and_finish(g, service, &g.capture, &FixtureDump).await
}

fn make_capture(
    f: &Fixture,
    managed: ExactStorage,
    recovery: ExactStorage,
    wal_dir: Option<PathBuf>,
) -> Captures {
    let base = Captures::new(f.pool.clone(), f.store.identity().incarnation, managed, recovery)
        .unwrap();
    match wal_dir {
        Some(state_dir) => base.with_wal_config(WalSnapshotConfig {
            state_dir,
            max_wait: Duration::from_secs(5),
        }),
        None => base,
    }
}

pub(crate) async fn run_wal_generation(g: &Gear, wal_dir: PathBuf) -> Uuid {
    let capture = make_capture(&g.f, g.managed.clone(), g.recovery.clone(), Some(wal_dir));
    materialize_and_finish(g, &g.service(), &capture, &FailingDump).await
}

async fn finish_capture_op(g: &Gear, op: Uuid, lease: &Lease, run: &OperationRun, verified: VerifiedCapture) {
    let mut cell = Some(verified);
    g.f.store
        .finish_operation(
            (owner(), Scope::Installation),
            run,
            lease,
            &Runner,
            async |tx| checklist_api_backup::finish_capture(tx, op, cell.take().unwrap()).await,
        )
        .await
        .unwrap();
}

pub(crate) async fn seed_wal_ledger(g: &Gear) -> PathBuf {
    let dir = g.scratch.join(format!("wal-state-{}", Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let (tli, sysid, lsn, offset): (i32, String, String, i64) = sqlx::query_as(
        "SELECT (pg_control_checkpoint()).timeline_id::int, (pg_control_system()).system_identifier::text,
                cur::text, (cur - '0/0'::pg_lsn)::bigint FROM (SELECT pg_current_wal_lsn() AS cur) q",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    let seg0 = u64::try_from(offset).unwrap() >> 24;
    let base_lsn = format!("{:X}/{:X}", seg0 >> 8, (seg0 & 0xFF) << 24);
    let mut wal_body = String::new();
    for seg in seg0..seg0 + 16 {
        let entry = json!({
            "kind": "wal", "name": format!("{tli:08X}{:08X}{:08X}", seg >> 8, seg & 0xFF),
            "timeline": tli, "start_lsn": format!("{:X}/{:X}", seg >> 8, (seg & 0xFF) << 24),
            "system_identifier": sysid, "chain": "a".repeat(64),
        });
        wal_body.push_str(&format!("{entry}\n"));
    }
    let base_body = format!("{}\n", json!({
        "kind": "base", "base_type": "full", "name": "base-fixture-1",
        "key": "system/base/base-fixture-1/base.tar.gz.seal", "timeline": tli,
        "start_lsn": base_lsn, "stop_lsn": lsn, "system_identifier": sysid,
    }));
    let files = [
        ("config.json", format!("{}\n", json!({"system_identifier": sysid}))),
        ("base-ledger.jsonl", base_body),
        ("wal-ledger.jsonl", wal_body),
    ];
    for (name, body) in files {
        tokio::fs::write(dir.join(name), body).await.unwrap();
    }
    dir
}

pub(crate) async fn expire_object(pool: &PgPool, id: Uuid) {
    sqlx::query("UPDATE checklist.objects SET state='expired' WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

pub(crate) async fn sealed_locator(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT locator FROM checklist.backup_sealed_objects WHERE object_id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(crate) async fn set_keep_count(g: &Gear, service: &BackupRecords, count: u32) {
    let outcome = submit_owner_command(
        g,
        service,
        Method::RetentionSet,
        &json!({"backup_keep_count": count}),
    )
    .await;
    assert!(matches!(outcome, ReceiptOutcome::Terminal(Terminal::Success(_))));
}

pub(crate) async fn finish_retire(g: &Gear, generation: Uuid, intent: &Value) {
    let retired = g.capture.retire(generation, intent).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    checklist_api_backup::finish_prune(&mut tx, retired)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
