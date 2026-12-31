#[path = "abandoned_capture.rs"]
mod abandoned_capture;
pub(crate) use abandoned_capture::*;
#[path = "exhausted_capture.rs"]
mod exhausted_capture;
pub(crate) use exhausted_capture::*;
#[path = "object_delta.rs"]
mod object_delta;
pub(crate) use object_delta::object_delta;

use super::*;
use checklist_api_backup::{BackupWorker, WorkerStorage};
use checklist_object_recovery::backups::PgDump;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{path::Path, process::Stdio, str::FromStr};

pub(crate) async fn real_pg_dump() {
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
    let (target, services) = prepare_pg_service(&fixture, &root, connect.get_port()).await;
    let (dump, capture_time) = dump_exported_snapshot(&fixture, &tools, &services).await;
    let restored = Instant::now();
    restore_isolated_dump(&tools, &services, &dump).await;
    let isolated = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(connect.database(&target))
        .await
        .unwrap();
    assert_restored_snapshot(&fixture, &isolated).await;
    println!(
        "real pg_dump: capture {capture_time:.3?}, isolated pg_restore plus verification {:.3?}, total {:.3?}",
        restored.elapsed(),
        started.elapsed()
    );
    isolated.close().await;
}

pub(crate) async fn private_worker_keeps_capture_ciphertext_only() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "private-capture", 300).await;
    let payload = b"synthetic managed backup contents for the capture test";
    g.object("private-capture", payload).await;
    let (conf, work, interrupted) = private_worker_scratch(&g).await;
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    for (program, state) in [
        (tools.join("pg_dump"), "complete"),
        (interrupted, "incomplete"),
    ] {
        check_private_worker_result(&g, &service, &conf, &work, program, state).await;
        assert_private_artifacts_encrypted(&g.backup_root, payload).await;
    }
}

async fn prepare_pg_service(fixture: &Fixture, root: &Path, port: u16) -> (String, PathBuf) {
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
        port, port
    );
    tokio::fs::write(&services, settings).await.unwrap();
    (target, services)
}

async fn dump_exported_snapshot(
    fixture: &Fixture,
    tools: &Path,
    services: &Path,
) -> (Vec<u8>, Duration) {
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
        service_file: services.to_path_buf(),
        service: "capture".into(),
    };
    let captured = Instant::now();
    let mut dump = Vec::new();
    writer.write(&token, &mut dump).await.unwrap();
    let capture_time = captured.elapsed();
    snapshot.commit().await.unwrap();
    (dump, capture_time)
}

async fn restore_isolated_dump(tools: &Path, services: &Path, dump: &[u8]) {
    let mut restore = tokio::process::Command::new(tools.join("pg_restore"))
        .env_clear()
        .env("PGSERVICEFILE", services)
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
    restore.stdin.take().unwrap().write_all(dump).await.unwrap();
    assert!(
        restore.wait().await.unwrap().success(),
        "pg_restore failed in isolated fixture"
    );
}

async fn assert_restored_snapshot(fixture: &Fixture, isolated: &PgPool) {
    let marks: Vec<String> =
        sqlx::query_scalar("SELECT marker FROM public.snapshot_gate ORDER BY marker")
            .fetch_all(isolated)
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
    .fetch_one(isolated)
    .await
    .unwrap();
    assert!(schema_history > 0);
    assert_eq!(scope, 2);
}

pub(super) async fn private_worker_scratch(g: &Gear) -> (PathBuf, PathBuf, PathBuf) {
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
    (conf, work, interrupted)
}

async fn check_private_worker_result(
    g: &Gear,
    service: &BackupRecords,
    conf: &Path,
    work: &Path,
    program: PathBuf,
    state: &str,
) {
    let args = json!({"reason":"synthetic private worker capture"});
    let signature = sign_command(&g.f, Method::Create.name(), None, &args).await;
    let accepted = backup_api::submit(
        service,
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
    let mut worker = backup_worker(g, program, conf, work);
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
}

async fn visit_private_artifact(
    entry: tokio::fs::DirEntry,
    directories: &mut Vec<PathBuf>,
    artifacts: &mut usize,
    payload: &[u8],
) {
    if entry.file_type().await.unwrap().is_dir() {
        directories.push(entry.path());
        return;
    }
    *artifacts += 1;
    let bytes = tokio::fs::read(entry.path()).await.unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/v1\n"));
    assert!(!bytes.windows(5).any(|part| part == b"PGDMP"));
    assert!(!bytes.windows(payload.len()).any(|part| part == payload));
}

async fn assert_private_artifacts_encrypted(root: &Path, payload: &[u8]) {
    let mut directories = vec![root.to_path_buf()];
    let mut artifacts = 0;
    while let Some(path) = directories.pop() {
        let mut dir = tokio::fs::read_dir(path).await.unwrap();
        while let Some(entry) = dir.next_entry().await.unwrap() {
            visit_private_artifact(entry, &mut directories, &mut artifacts, payload).await;
        }
    }
    assert_eq!(
        artifacts, 3,
        "only the finished generation's exact artifacts"
    );
}

pub(super) fn backup_worker(g: &Gear, program: PathBuf, conf: &Path, work: &Path) -> BackupWorker {
    BackupWorker::new(
        g.f.pool.clone(),
        g.f.store.identity().incarnation,
        WorkerStorage {
            managed: g.managed.clone(),
            recovery: g.recovery.clone(),
            export: g.exports.clone(),
        },
        program,
        conf.to_path_buf(),
        work.to_path_buf(),
    )
    .unwrap()
}
