use super::{backup_identity, operation_result};
use crate::assembly::Assembly;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub(super) struct PrivateWorker(pub(super) Child);

impl PrivateWorker {
    pub(super) fn ensure_running(&mut self) {
        assert!(
            self.0.try_wait().unwrap().is_none(),
            "disposable recovery worker exited"
        );
    }
}

impl Drop for PrivateWorker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) async fn private_worker(server: &Assembly) -> (PrivateWorker, PathBuf) {
    let (mut command, root) = private_worker_command(server, false).await;
    (
        PrivateWorker(
            command
                .spawn()
                .expect("start disposable private recovery worker"),
        ),
        root,
    )
}

pub(crate) async fn private_worker_command(
    server: &Assembly,
    descriptor: bool,
) -> (Command, PathBuf) {
    let scratch = PathBuf::from(env::var_os("CHECKLIST_3I_SCRATCH").unwrap())
        .join(format!("storage-worker-{}", uuid::Uuid::new_v4()));
    let recovery = scratch.join("recovery");
    fs::DirBuilder::new().mode(0o700).create(&scratch).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&recovery).unwrap();
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let file = configure_postgres(server, &scratch).await;
    let address: std::net::SocketAddr =
        env::var("CHECKLIST_TEST_S3_ADDR").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let identity = server.db.store.identity();
    let age_key = scratch.join("age-fixture");
    backup_identity::write(&age_key);
    let mut worker = worker_command(&recovery, descriptor);
    configure_identity(&mut worker, server, identity);
    worker
        .env("CHECKLIST_SERVER_S3_ENDPOINT", format!("http://{address}"))
        .env(
            "CHECKLIST_SERVER_S3_ACCESS_KEY_FILE",
            env::var_os("CHECKLIST_3I_S3_ACCESS_FILE").unwrap(),
        )
        .env(
            "CHECKLIST_SERVER_S3_SECRET_KEY_FILE",
            env::var_os("CHECKLIST_3I_S3_SECRET_FILE").unwrap(),
        )
        .env("CHECKLIST_SERVER_WORK_DIR", scratch)
        .env(
            "CHECKLIST_SERVER_BACKUP_ROOT",
            if descriptor {
                recovery.join("must-not-open")
            } else {
                recovery.clone()
            },
        )
        .env("CHECKLIST_SERVER_BACKUP_AGE_IDENTITY_FILE", age_key)
        .env("CHECKLIST_SERVER_BACKUP_PG_DUMP", tools.join("pg_dump"))
        .env("CHECKLIST_SERVER_BACKUP_PG_SERVICE_FILE", file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (worker, recovery)
}

fn configure_identity(
    worker: &mut Command,
    server: &Assembly,
    identity: checklist_store_core::Identity,
) {
    worker
        .env_clear()
        .env("CHECKLIST_SERVER_PROFILE", "local_http")
        .env(
            "CHECKLIST_SERVER_DATABASE_URL_FILE",
            server.directory.join("postgres"),
        )
        .env("CHECKLIST_SERVER_SERVER_ID", identity.server_id.to_string())
        .env(
            "CHECKLIST_SERVER_STORE_INCARNATION",
            identity.incarnation.to_string(),
        )
        .env(
            "CHECKLIST_SERVER_IDENTITY_KEY_FILE",
            server.directory.join("fixture-identity"),
        )
        .env(
            "CHECKLIST_SERVER_ADMISSION_KEY_FILE",
            server.directory.join("fixture-admission"),
        )
        .env(
            "CHECKLIST_SERVER_CURSOR_KEY_FILE",
            server.directory.join("fixture-cursor"),
        );
}

async fn configure_postgres(server: &Assembly, scratch: &Path) -> PathBuf {
    let dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    assert_eq!(dsn.username(), "postgres");
    assert!(dsn.password().is_none());
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    let file = scratch.join("pg_service.conf");
    fs::write(&file, format!(
        "[checklist-backup]\nhost=127.0.0.1\nport={port}\nuser=postgres\ndbname={database}\nsslmode=disable\n\
         [checklist-restore]\nhost=127.0.0.1\nport={port}\nuser=postgres\nsslmode=disable\n",
        port = dsn.port().unwrap(),
    )).unwrap();
    write_private(&scratch.join("restore-postgres"), dsn.as_str().as_bytes());
    file
}

fn worker_command(recovery: &Path, descriptor: bool) -> Command {
    let binary = env::var_os("CHECKLIST_3I_SERVER").unwrap();
    if descriptor {
        let mut shell = Command::new("/bin/sh");
        shell
            .args([
                "-c",
                "exec 3<\"$1\"; shift; exec \"$@\"",
                "recovery-fixture",
            ])
            .arg(recovery)
            .arg(binary)
            .arg("--private-backup-worker-btrfs-fd");
        shell
    } else {
        let mut direct = Command::new(binary);
        direct.arg("--private-backup-worker");
        direct
    }
}

pub(super) fn write_private(path: &Path, bytes: &[u8]) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

pub(super) async fn captured_backup(server: &Assembly, reason: &str) -> Value {
    let reply = server
        .owner_command("backup_create", None, &json!({"reason":reason}))
        .await;
    assert_eq!(reply.status(), StatusCode::ACCEPTED);
    operation_result(server, reply, None).await["data"].clone()
}
