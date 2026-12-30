use super::{
    operation_result, queued_ticket, seed_project, upload,
    worker::{PrivateWorker, captured_backup, private_worker},
};
use crate::{assembly::Assembly, identity_fixture::PROJECT};
use checklist_domain::identity::Digest;
use checklist_object_recovery::backups::{ExactStorage, FileProof, StoredObject};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub(super) async fn signed_keep_count_prunes_the_old_verified_generation_only() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Backup managed object").await;
    let managed = upload(
        &server,
        Some(&ticket),
        "archive.txt",
        "attachment",
        b"backup bytes",
    )
    .await;
    let (mut worker, root) = private_worker(&server).await;
    let generations = capture_generations(&server, &mut worker, &root).await;
    verify_isolated_dump(&server, &root, &generations[1], &ticket, &managed).await;
    let keep = json!({"backup_keep_count":1});
    let changed = server
        .owner_command("backup_retention_set", None, &keep)
        .await;
    operation_result(&server, changed, None).await;
    wait_for_retired_generation(&server, &mut worker, &generations[0]).await;
    let managed_id = uuid::Uuid::parse_str(managed["object_id"].as_str().unwrap()).unwrap();
    check_pruned_generation(&server, &root, &generations, managed_id).await;
}

async fn capture_generations(
    server: &Assembly,
    worker: &mut PrivateWorker,
    root: &Path,
) -> Vec<String> {
    let mut generations = Vec::new();
    for reason in ["first synthetic backup", "second synthetic backup"] {
        worker.ensure_running();
        let receipt = captured_backup(server, reason).await;
        let id = receipt["backup_id"].as_str().expect("verified backup ID");
        generations.push(id.to_owned());
        assert!(root.join("system/backups").join(id).is_dir());
    }
    generations
}

async fn poll_retired_generation(pool: &sqlx::PgPool, worker: &mut PrivateWorker, oldest: &str) {
    loop {
        worker.ensure_running();
        let state: String =
            sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
                .bind(oldest)
                .fetch_one(pool)
                .await
                .unwrap();
        if state == "retired" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_retired_generation(server: &Assembly, worker: &mut PrivateWorker, oldest: &str) {
    let deadline = Duration::from_secs(25);
    tokio::time::timeout(
        deadline,
        poll_retired_generation(&server.db.pool, worker, oldest),
    )
    .await
    .expect("automatic count retirement finished");
}

async fn check_pruned_generation(
    server: &Assembly,
    root: &Path,
    generations: &[String],
    managed_id: uuid::Uuid,
) {
    let newest: String =
        sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
            .bind(&generations[1])
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(newest, "complete");
    assert!(!root.join("system/backups").join(&generations[0]).exists());
    assert!(root.join("system/backups").join(&generations[1]).is_dir());
    assert!(root.join(sealed_key(managed_id)).is_file());
    let args = json!({"backup_id":generations[0]});
    let retired = server.owner_command("restore_preview", None, &args).await;
    let (status, refused) = server.terminal(&server.db.owner, None, retired).await;
    assert!(!status.is_success());
    assert_eq!(refused["error"]["code"], "BACKUP_INCOMPLETE");
}

async fn verify_isolated_dump(
    server: &Assembly,
    root: &Path,
    backup: &str,
    ticket: &str,
    managed: &Value,
) {
    let generation = uuid::Uuid::parse_str(backup).expect("published backup UUID");
    let (recovery, dump) = download_verified_dump(server, root, backup, generation).await;
    let managed_id = uuid::Uuid::parse_str(managed["object_id"].as_str().unwrap()).unwrap();
    verify_managed_ciphertext(server, &recovery, root, managed_id).await;
    let isolated = restore_isolated_dump(server, root, &dump).await;
    let restored: (String, Vec<u8>) = sqlx::query_as(
        "SELECT t.title,o.sha256::bytea FROM checklist.tickets t
          JOIN checklist.objects o ON (o.project_id,o.ticket_id)=(t.project_id,t.id)
         WHERE t.project_id=$1 AND t.id=$2 AND o.id=$3",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(managed_id)
    .fetch_one(&isolated)
    .await
    .unwrap();
    assert_eq!(restored.0, "Backup managed object");
    assert_eq!(restored.1, Digest::hash(b"backup bytes").as_bytes());
    isolated.close().await;
}

async fn download_verified_dump(
    server: &Assembly,
    root: &Path,
    backup: &str,
    generation: uuid::Uuid,
) -> (ExactStorage, PathBuf) {
    let (part, size, hash): (uuid::Uuid, i64, Vec<u8>) = sqlx::query_as(
        "SELECT c.database_part,o.size::bigint,o.sha256::bytea FROM checklist.backup_capture_barriers c
         JOIN checklist.backup_generations g ON g.id=c.backup_id::text
         JOIN checklist.objects o ON o.id=c.database_part
         WHERE c.backup_id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL",
    )
    .bind(backup)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    use std::os::unix::fs::OpenOptionsExt;
    use tokio::io::AsyncReadExt;
    let generation_path = format!("system/backups/{generation}");
    let encrypted_dump = format!("{generation_path}/database/{part}");
    let mut header = [0; 22];
    tokio::fs::File::open(root.join(&encrypted_dump))
        .await
        .unwrap()
        .read_exact(&mut header)
        .await
        .unwrap();
    assert_eq!(&header, b"age-encryption.org/v1\n");

    let scratch = root.parent().unwrap();
    let recovery =
        ExactStorage::backup_root_with_identity(root, &scratch.join("age-fixture")).unwrap();
    let dump = scratch.join("verified.pg");
    let dump_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&dump)
        .unwrap();
    let proof = FileProof {
        bytes: u64::try_from(size).unwrap(),
        sha256: hash.try_into().unwrap(),
    };
    recovery
        .download(
            &StoredObject {
                locator: recovery.locator(&encrypted_dump).unwrap(),
                proof,
            },
            tokio::fs::File::from_std(dump_file),
        )
        .await
        .unwrap();

    (recovery, dump)
}

fn sealed_key(managed_id: uuid::Uuid) -> String {
    format!(
        "system/objects/{managed_id}/{}",
        Digest::hash(b"backup bytes")
    )
}

async fn verify_managed_ciphertext(
    server: &Assembly,
    recovery: &ExactStorage,
    root: &Path,
    managed_id: uuid::Uuid,
) {
    let q = "SELECT locator FROM checklist.backup_sealed_objects WHERE object_id=$1";
    let managed_key: String = sqlx::query_scalar(q)
        .bind(managed_id)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(managed_key, sealed_key(managed_id));
    let ciphertext = fs::read(root.join(&managed_key)).unwrap();
    assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
    assert!(
        !ciphertext
            .windows(b"backup bytes".len())
            .any(|part| part == b"backup bytes")
    );
    let mut managed_bytes = Vec::new();
    recovery
        .download(
            &StoredObject {
                locator: recovery.locator(&managed_key).unwrap(),
                proof: FileProof::of(b"backup bytes"),
            },
            &mut managed_bytes,
        )
        .await
        .unwrap();
    assert_eq!(managed_bytes, b"backup bytes");
}

async fn restore_isolated_dump(server: &Assembly, root: &Path, dump: &Path) -> sqlx::PgPool {
    let target = format!("restored_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {target}")))
        .execute(&server.db.pool)
        .await
        .unwrap();
    let mut dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    dsn.set_path(&target);
    let service = root.parent().unwrap().join("pg_restore_service.conf");
    fs::write(
        &service,
        format!(
            "[restore]\nhost=127.0.0.1\nport={}\nuser=postgres\ndbname={target}\nsslmode=disable\n",
            dsn.port().unwrap(),
        ),
    )
    .unwrap();
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
    let status = tokio::time::timeout(
        Duration::from_secs(25),
        tokio::process::Command::new(tools.join("pg_restore"))
            .env_clear()
            .env("PGSERVICEFILE", service)
            .args([
                "--no-password",
                "--no-owner",
                "--no-privileges",
                "--exit-on-error",
                "--single-transaction",
                "--dbname=service=restore",
            ])
            .arg(dump)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        status.success(),
        "isolated pg_restore of the assembled capture"
    );
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn.as_str())
        .await
        .unwrap()
}
