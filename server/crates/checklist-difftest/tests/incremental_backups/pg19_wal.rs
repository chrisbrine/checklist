//! Live PostgreSQL 19 regressions: B3 (PITR exactness under concurrent writes)
//! and B4 (WAL vs logical restore preview/create).
use crate::{
    gear::{Gear, Runner, WorkerEnv, owner, run_wal_generation, seed_wal_ledger, submit_backup_op},
    identity_fixture::PROJECT,
};
use checklist_domain::backup_records::Method;
use checklist_object_delta::incremental::WalCheckpoint;
use checklist_object_operations::backups::{ExactStorage, FileProof, StoredObject};
use checklist_store_admission::{OperationState, ReceiptBody, Scope, Terminal};
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::json;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    env,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const PG19_TICKET: &str = "cl704-pg19";
type PitrRow = (i64, i64, String, i64, Vec<u8>);

pub(crate) async fn b3_wal_snapshot_exact_under_concurrent_writes() {
    let g = Gear::new().await;
    g.seed_ticket(PG19_TICKET).await;
    g.seed_object(PG19_TICKET, b"b3-initial-seed").await;
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let connect = PgConnectOptions::from_str(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    let pitr_root = g.scratch.join(format!("b3-pitr-{}", Uuid::new_v4().simple()));
    take_basebackup(&tools, connect.get_port(), &pitr_root).await;
    let min_wal = read_basebackup_start_wal(&pitr_root.join("data")).await;

    let op = capture_during_concurrent_writes(&g).await;
    let (cp, expected_count, expected_digest) = load_captured_checkpoint(&g, op).await;
    assert_post_checkpoint_progressed(&g.f.pool, cp.event_head).await;

    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&g.f.pool).await.unwrap();
    sqlx::query("SELECT pg_switch_wal()").execute(&g.f.pool).await.unwrap();
    copy_live_wal(&g.f.pool, &pitr_root.join("wal"), &min_wal).await;
    let restored = restore_pitr_and_query(&tools, &pitr_root, &cp.end_lsn, connect.database(&db_name)).await;
    assert_pitr_matches(&restored, &cp, expected_count, &expected_digest);
}

pub(crate) async fn b4_restore_preview_and_create_wal_vs_logical() {
    let g = Gear::new().await;
    g.seed_ticket(PG19_TICKET).await;
    g.seed_object(PG19_TICKET, b"b4-object-payload").await;
    let service = g.service();

    let logical_env = g.worker_env(None).await;
    let logical_gen = run_worker_create(&g, &service, &logical_env).await;
    let ok = run_worker_restore(&g, &service, &logical_env, Method::RestorePreview, logical_gen).await;
    assert!(matches!(ok, OperationState::Succeeded(_)), "logical preview failed: {ok:?}");

    let wal_env = g.worker_env(Some(seed_wal_ledger(&g).await)).await;
    let wal_gen = run_worker_create(&g, &service, &wal_env).await;
    assert_wal_restore_methods_refuse_cleanly(&g, &service, &wal_env, wal_gen).await;
    assert_tampered_wal_checkpoint_fails(&g, &service, &wal_env, wal_gen).await;
}

async fn take_basebackup(tools: &Path, port: u16, root: &Path) {
    tokio::fs::create_dir_all(root.join("wal")).await.unwrap();
    let out = tokio::process::Command::new(tools.join("pg_basebackup"))
        .args(["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "postgres",
               "-D", root.join("data").to_str().unwrap(), "-X", "none", "-c", "fast"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "pg_basebackup failed: {}", String::from_utf8_lossy(&out.stderr));
}

async fn capture_during_concurrent_writes(g: &Gear) -> Uuid {
    let wal_dir = seed_wal_ledger(g).await;
    let stop = Arc::new(AtomicBool::new(false));
    let commits = Arc::new(AtomicU64::new(0));
    let writers = spawn_writers(g, stop.clone(), commits.clone());
    wait_commits(&commits, 6).await;
    let started = Instant::now();
    let op = run_wal_generation(g, wal_dir).await;
    assert!(started.elapsed() < Duration::from_secs(5), "WAL capture exceeded 5s");
    wait_commits(&commits, commits.load(Ordering::Relaxed) + 6).await;
    stop.store(true, Ordering::Relaxed);
    for h in writers {
        h.await.unwrap();
    }
    op
}

fn spawn_writers(g: &Gear, stop: Arc<AtomicBool>, commits: Arc<AtomicU64>) -> Vec<tokio::task::JoinHandle<()>> {
    let (pool_a, stop_a, commits_a) = (g.f.pool.clone(), stop.clone(), commits.clone());
    let head_writer = tokio::spawn(async move {
        while !stop_a.load(Ordering::Relaxed) {
            sqlx::query("UPDATE checklist.installation SET event_head = event_head + 1 WHERE singleton")
                .execute(&pool_a).await.unwrap();
            commits_a.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    let (pool_b, managed) = (g.f.pool.clone(), g.managed.clone());
    let obj_writer = tokio::spawn(async move {
        let mut seq = 0u64;
        while !stop.load(Ordering::Relaxed) {
            seq += 1;
            insert_concurrent_object(&pool_b, &managed, seq).await;
            commits.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    vec![head_writer, obj_writer]
}

async fn insert_concurrent_object(pool: &PgPool, managed: &ExactStorage, seq: u64) {
    let id = Uuid::new_v4();
    let bytes = format!("b3-concurrent-{seq}-{id}").into_bytes();
    let loc = managed.locator(&format!("projects/{PROJECT}/attachments/{id}/v1")).unwrap();
    managed.upload_bytes(&loc, &bytes).await.unwrap();
    let proof = FileProof::of(&bytes);
    sqlx::query(
        "INSERT INTO checklist.objects
           (id,object_series_id,kind,revision,object_version,bucket_role,bucket,object_key,
            display_name,sha256,size,state,created_at,updated_at)
         VALUES($1,$1,'attachment',1,1,'managed',$2,$3,'concurrent',$4,$5,'available',now(),now())",
    )
    .bind(id).bind(loc.bucket()).bind(loc.key())
    .bind(proof.sha256.as_slice()).bind(proof.bytes as i64)
    .execute(pool).await.unwrap();
}

async fn wait_commits(commits: &AtomicU64, target: u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while commits.load(Ordering::Relaxed) < target {
        assert!(Instant::now() < deadline, "concurrent writers stalled");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn assert_post_checkpoint_progressed(pool: &PgPool, cp_head: i64) {
    let live: i64 = sqlx::query_scalar("SELECT event_head::bigint FROM checklist.installation WHERE singleton")
        .fetch_one(pool).await.unwrap();
    assert!(cp_head < live, "post-checkpoint writes must continue past checkpoint");
}

async fn load_captured_checkpoint(g: &Gear, op: Uuid) -> (WalCheckpoint, i64, Vec<u8>) {
    let (count, digest, key, sha, size): (i64, Vec<u8>, String, Vec<u8>, i64) = sqlx::query_as(
        "SELECT g.object_count, g.object_manifest_digest::bytea, o.object_key, o.sha256::bytea, o.size::bigint
         FROM checklist.backup_generations g
         JOIN checklist.objects o ON o.bucket_role='operator_recovery'
           AND o.object_key LIKE 'system/backups/' || g.id::text || '/database/%'
         WHERE g.id=$1",
    )
    .bind(op.to_string()).fetch_one(&g.f.pool).await.unwrap();
    let obj = StoredObject {
        locator: g.recovery.locator(&key).unwrap(),
        proof: FileProof { bytes: size as u64, sha256: sha.try_into().unwrap() },
    };
    let mut plain = Vec::new();
    g.recovery.download(&obj, &mut plain).await.unwrap();
    (serde_json::from_slice(&plain).unwrap(), count, digest)
}

fn is_wal_segment_name(name: &str) -> bool {
    name.len() == 24 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn should_copy_wal_segment(name: &str, min_wal: &str) -> bool {
    is_wal_segment_name(name) && name >= min_wal
}

async fn read_basebackup_start_wal(data_dir: &Path) -> String {
    let label = tokio::fs::read_to_string(data_dir.join("backup_label"))
        .await
        .expect("read backup_label after pg_basebackup");
    let start_line = label
        .lines()
        .find_map(|line| line.strip_prefix("START WAL LOCATION:"))
        .expect("backup_label must contain START WAL LOCATION");
    let file = start_line
        .trim()
        .split_once("(file ")
        .and_then(|(_, rest)| rest.strip_suffix(')'))
        .expect("START WAL LOCATION must contain (file <24-hex>)");
    assert!(
        is_wal_segment_name(file),
        "invalid START WAL segment in backup_label: {file}"
    );
    file.to_owned()
}

async fn copy_live_wal(pool: &PgPool, dst_wal: &Path, min_wal: &str) {
    let data_dir: String = sqlx::query_scalar("SHOW data_directory")
        .fetch_one(pool)
        .await
        .unwrap();
    if let Ok(entries) = tokio::fs::read_dir(Path::new(&data_dir).join("pg_wal")).await {
        copy_wal_entries(entries, dst_wal, min_wal).await;
        return;
    }
    // PGDATA is often in another container; copy segments over SQL instead.
    copy_wal_via_sql(pool, dst_wal, min_wal).await;
}

async fn copy_wal_entries(mut entries: tokio::fs::ReadDir, dst_wal: &Path, min_wal: &str) {
    while let Some(entry) = entries.next_entry().await.unwrap() {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if should_copy_wal_segment(&text, min_wal) {
            tokio::fs::copy(entry.path(), dst_wal.join(&name))
                .await
                .unwrap();
        }
    }
}

async fn copy_wal_via_sql(pool: &PgPool, dst_wal: &Path, min_wal: &str) {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT name, size::bigint FROM pg_ls_waldir() WHERE length(name) = 24")
            .fetch_all(pool)
            .await
            .unwrap();
    for (name, size) in rows {
        if !should_copy_wal_segment(&name, min_wal) {
            continue;
        }
        copy_wal_segment_sql(pool, dst_wal, &name, size).await;
    }
}

async fn copy_wal_segment_sql(pool: &PgPool, dst_wal: &Path, name: &str, size: i64) {
    let rel = format!("pg_wal/{name}");
    let mut file = tokio::fs::File::create(dst_wal.join(name)).await.unwrap();
    let mut offset = 0i64;
    let chunk = 4 * 1024 * 1024i64;
    while offset < size {
        let len = chunk.min(size - offset);
        let bytes: Vec<u8> = sqlx::query_scalar("SELECT pg_read_binary_file($1, $2, $3)")
            .bind(&rel)
            .bind(offset)
            .bind(len)
            .fetch_one(pool)
            .await
            .unwrap();
        assert!(
            !bytes.is_empty(),
            "pg_read_binary_file({rel}) returned 0 bytes at offset {offset}/{size}"
        );
        file.write_all(&bytes).await.unwrap();
        offset += bytes.len() as i64;
    }
}

struct PitrGuard {
    tools: PathBuf,
    data: PathBuf,
}

impl Drop for PitrGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new(self.tools.join("pg_ctl"))
            .args(["-D", self.data.to_str().unwrap(), "-m", "fast", "-w", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

async fn restore_pitr_and_query(
    tools: &Path,
    root: &Path,
    end_lsn: &str,
    base_connect: PgConnectOptions,
) -> PitrRow {
    let data = root.join("data");
    let conf = format!(
        "restore_command = 'cp {}/%f \"%p\"'\nrecovery_target_lsn = '{end_lsn}'\n\
         recovery_target_inclusive = on\nrecovery_target_action = 'pause'\n\
         hot_standby = on\narchive_mode = off\n",
        root.join("wal").display()
    );
    tokio::fs::write(data.join("postgresql.auto.conf"), conf).await.unwrap();
    tokio::fs::write(data.join("recovery.signal"), b"").await.unwrap();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let opts = format!(
        "-h 127.0.0.1 -p {port} -c unix_socket_directories='' -c dynamic_shared_memory_type=mmap -c max_connections=300 -c shared_buffers=64MB"
    );
    let log = root.join("pitr.log");
    let out = tokio::process::Command::new(tools.join("pg_ctl"))
        .args(["-D", data.to_str().unwrap(), "-l", log.to_str().unwrap(), "-o", &opts, "-w", "start"])
        .output().await.unwrap();
    if !out.status.success() {
        let log_body = tokio::fs::read_to_string(&log).await.unwrap_or_default();
        panic!("PITR start failed: {}\nlog:\n{log_body}", String::from_utf8_lossy(&out.stderr));
    }
    let _guard = PitrGuard { tools: tools.to_path_buf(), data };
    query_pitr_state(base_connect.port(port)).await
}

async fn query_pitr_state(opts: PgConnectOptions) -> PitrRow {
    let pool = PgPoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
    wait_pitr_paused(&pool).await;
    let row: PitrRow = sqlx::query_as(
        "SELECT
           (SELECT event_head::bigint FROM checklist.installation WHERE singleton),
           (SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton),
           (SELECT encode(sha256(convert_to(
                COALESCE(string_agg(version::text || ':' || encode(checksum,'hex') || ':' || success::text || E'\\n', '' ORDER BY version), ''),
                'UTF8')), 'hex') FROM public._sqlx_migrations),
           (SELECT count(*)::bigint FROM checklist.objects
            WHERE bucket_role='managed' AND state IN ('available','trashed')),
           (SELECT sha256(convert_to(
                COALESCE(string_agg(id::text || ':' || encode(sha256,'hex') || ':' || size::text || E'\\n', '' ORDER BY id), ''),
                'UTF8'))::bytea
            FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed'))",
    )
    .fetch_one(&pool).await.unwrap();
    pool.close().await;
    row
}

async fn wait_pitr_paused(pool: &PgPool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while sqlx::query_scalar::<_, String>("SELECT pg_get_wal_replay_pause_state()")
        .fetch_one(pool).await.unwrap() != "paused"
    {
        assert!(Instant::now() < deadline, "PITR cluster did not pause");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn assert_pitr_matches(restored: &PitrRow, cp: &WalCheckpoint, count: i64, digest: &[u8]) {
    assert_eq!(restored.0, cp.event_head);
    assert_eq!(restored.1, cp.authority_epoch.unwrap());
    assert_eq!(restored.2, cp.ledger_sha256);
    assert_eq!(restored.3, count);
    assert_eq!(restored.4.as_slice(), digest);
}

async fn run_worker_create(g: &Gear, service: &BackupRecords, env: &WorkerEnv) -> Uuid {
    let id = submit_backup_op(g, service, Method::Create, &json!({"reason": "b4-worker-create"})).await;
    assert!(g.make_worker(env).turn(&g.f.store).await.unwrap());
    id
}

async fn run_worker_restore_args(
    g: &Gear,
    service: &BackupRecords,
    env: &WorkerEnv,
    method: Method,
    args: serde_json::Value,
) -> OperationState {
    let id = submit_backup_op(g, service, method, &args).await;
    assert!(g.make_worker(env).turn(&g.f.store).await.unwrap());
    g.f.store.operation_get(owner(), Scope::Installation, id, &Runner).await.unwrap().state
}

async fn run_worker_restore(
    g: &Gear,
    service: &BackupRecords,
    env: &WorkerEnv,
    method: Method,
    generation: Uuid,
) -> OperationState {
    run_worker_restore_args(g, service, env, method, json!({"backup_id": generation.to_string()})).await
}

async fn assert_wal_restore_methods_refuse_cleanly(
    g: &Gear,
    service: &BackupRecords,
    env: &WorkerEnv,
    wal_gen: Uuid,
) {
    let preview = run_worker_restore(g, service, env, Method::RestorePreview, wal_gen).await;
    let manifest = assert_wal_host_restore_doc(preview);
    let create_args = json!({"backup_id": wal_gen.to_string(), "manifest_sha256": manifest});
    let create = run_worker_restore_args(g, service, env, Method::RestoreCreate, create_args).await;
    assert_wal_host_restore_doc(create);
    let holds: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.storage_holds WHERE state='active' AND kind='restore'")
        .fetch_one(&g.f.pool).await.unwrap();
    assert_eq!(holds, 0);
}

fn assert_wal_host_restore_doc(state: OperationState) -> String {
    let OperationState::Failed(Terminal::Failure { code, body: Some(ReceiptBody::Inline(doc)) }) = state else {
        panic!("expected WAL_CHECKPOINT_HOST_RESTORE_REQUIRED, got {state:?}");
    };
    assert_eq!((code.as_str(), doc["database_kind"].as_str()), ("WAL_CHECKPOINT_HOST_RESTORE_REQUIRED", Some("wal_lsn")));
    assert_eq!((doc["base_backup"].as_str(), doc["verified"].as_bool()), (Some("base-fixture-1"), Some(true)));
    assert_eq!(doc["host_restore_required"].as_bool(), Some(true));
    assert!(doc["end_lsn"].is_string() && doc["ledger_sha256"].is_string());
    assert!(!doc.to_string().contains("/workspaces"));
    doc["manifest_sha256"].as_str().unwrap().to_owned()
}

async fn assert_tampered_wal_checkpoint_fails(
    g: &Gear,
    service: &BackupRecords,
    env: &WorkerEnv,
    wal_gen: Uuid,
) {
    let key: String = sqlx::query_scalar(
        "SELECT object_key FROM checklist.objects
         WHERE bucket_role='operator_recovery'
           AND object_key LIKE 'system/backups/' || $1 || '/database/%'",
    )
    .bind(wal_gen.to_string()).fetch_one(&g.f.pool).await.unwrap();
    let path = g.backup_root.join(&key);
    let mut bytes = tokio::fs::read(&path).await.unwrap();
    let last = bytes.last_mut().unwrap();
    *last ^= 0xff;
    tokio::fs::write(&path, &bytes).await.unwrap();
    let state = run_worker_restore(g, service, env, Method::RestorePreview, wal_gen).await;
    let OperationState::Failed(Terminal::Failure { code, .. }) = state else {
        panic!("expected tamper failure, got {state:?}");
    };
    assert_eq!(code, "RESTORE_VERIFICATION_FAILED");
}
