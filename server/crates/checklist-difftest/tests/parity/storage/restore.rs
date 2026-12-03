use super::{
    operation_result, queued_ticket, seed_project, upload,
    worker::{captured_backup, private_worker},
};
use crate::{
    assembly::{Assembly, response_json},
    identity_fixture::PROJECT,
};
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use std::{env, fs, path::Path, time::Duration};

pub(super) async fn queued_backup_wait_returns_pending_past_socket_idle() {
    let server = Assembly::start().await;
    // A capture stays queued while the private worker is absent.
    let accepted = server
        .owner_command(
            "backup_create",
            None,
            &json!({"reason":"receipt wait fixture"}),
        )
        .await;
    let (_, body) = response_json(accepted, StatusCode::ACCEPTED).await;
    let operation = body["operation_id"].as_str().unwrap();
    let start = tokio::time::Instant::now();
    let (_, reply) = server
        .wait_operation(&server.db.owner, operation, None, "20")
        .await;
    // The final authorized read may reply during the last poll interval plus margin.
    assert!(start.elapsed() >= Duration::from_millis(19_700));
    assert_eq!(reply["operation_id"], operation);
    assert_eq!(reply["wait"]["finished"], false);
    assert_eq!(reply["data"]["state"], "queued");
}

pub(super) async fn signed_managed_restore_reaches_original_receipt_and_fences_a_separate_copy() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Original restore title").await;
    let original = upload(
        &server,
        Some(&ticket),
        "restore.txt",
        "attachment",
        b"exact restore bytes",
    )
    .await;
    let (_worker, root) = private_worker(&server).await;
    let backup = captured_backup(&server).await;
    let backup_id = backup["backup_id"].as_str().unwrap();
    let backup_dir = root.join("system/backups").join(backup_id);
    let encrypted = fs::read_dir(backup_dir.join("manifest"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(
        fs::read(&encrypted)
            .unwrap()
            .starts_with(b"age-encryption.org/v1\n")
    );

    let receipt = create_verified_restore(&server, &backup).await;
    check_restored_store(&server, &root, &receipt, &ticket, &original).await;
    check_refused_restore_sources(&server, &backup, &encrypted).await;
}

async fn create_verified_restore(server: &Assembly, backup: &Value) -> Value {
    let backup_id = backup["backup_id"].as_str().unwrap();
    let preview = server
        .owner_command("restore_preview", None, &json!({"backup_id":backup_id}))
        .await;
    assert_eq!(preview.status(), StatusCode::ACCEPTED);
    let preview = operation_result(server, preview, None).await;
    assert_eq!(
        preview["data"]["manifest_sha256"],
        backup["manifest_sha256"]
    );
    assert_eq!(preview["data"]["project_count"], 2);
    assert_eq!(preview["data"]["managed_files"], 1);
    assert_eq!(
        preview["data"]["store_id"],
        server.db.store.identity().server_id.to_string()
    );

    let create = server
        .owner_command(
            "restore_create",
            None,
            &json!({
                "backup_id":backup_id,"manifest_sha256":preview["data"]["manifest_sha256"]
            }),
        )
        .await;
    assert_eq!(create.status(), StatusCode::ACCEPTED);
    let created = operation_result(server, create, None).await;
    let receipt = &created["data"];
    assert_eq!(receipt["status"], "complete");
    assert_eq!(receipt["dispatch"], "quarantined");
    assert_eq!(receipt["existing_store_preserved"], true);
    assert_eq!(receipt["manifest_sha256"], backup["manifest_sha256"]);
    receipt.clone()
}

async fn check_restored_store(
    server: &Assembly,
    root: &Path,
    receipt: &Value,
    ticket: &str,
    original: &Value,
) {
    let copy = uuid::Uuid::parse_str(receipt["restore_id"].as_str().unwrap()).unwrap();
    let mut dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    dsn.set_path(&format!("checklist_restore_{}", copy.simple()));
    let isolated = sqlx::PgPool::connect(dsn.as_str()).await.unwrap();
    let recovered: (uuid::Uuid, String) =
        sqlx::query_as("SELECT incarnation,admission_mode FROM checklist.installation")
            .fetch_one(&isolated)
            .await
            .unwrap();
    assert_eq!(receipt["store_incarnation"], recovered.0.to_string());
    assert_eq!(recovered.1, "fenced");
    assert_eq!(
        fs::read(
            root.parent()
                .unwrap()
                .join(copy.to_string())
                .join(original["object_id"].as_str().unwrap())
        )
        .unwrap(),
        b"exact restore bytes"
    );
    let live: (uuid::Uuid, String) =
        sqlx::query_as("SELECT incarnation,admission_mode FROM checklist.installation")
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(
        live,
        (server.db.store.identity().incarnation, "writable".into())
    );
    assert_ne!(live.0, recovered.0);
    let (title, active_issuers, pending): (String, i64, i64) = sqlx::query_as(
        "SELECT title,(SELECT count(*) FROM checklist.issuer_bindings WHERE revoked_at IS NULL),
                (SELECT count(*) FROM checklist.worker_jobs WHERE state IN ('ready','leased'))
         FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&isolated)
    .await
    .unwrap();
    assert_eq!(title, "Original restore title");
    assert_eq!((active_issuers, pending), (0, 0));
    isolated.close().await;
    let active: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.storage_holds WHERE kind='restore_backup' AND state='active'")
        .fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(active, 0);
}

async fn check_refused_restore_sources(server: &Assembly, backup: &Value, encrypted: &Path) {
    let backup_id = backup["backup_id"].as_str().unwrap();
    for (method, args) in [
        (
            "restore_preview",
            json!({"staged_upload_id":uuid::Uuid::new_v4()}),
        ),
        (
            "restore_create",
            json!({"staged_upload_id":uuid::Uuid::new_v4(),"manifest_sha256":backup["manifest_sha256"]}),
        ),
    ] {
        let unsupported = server.owner_command(method, None, &args).await;
        assert_ne!(unsupported.status(), StatusCode::ACCEPTED);
        let (_, refused) = server.terminal(&server.db.owner, None, unsupported).await;
        assert_eq!(refused["error"]["code"], "RESTORE_SOURCE_UNSUPPORTED");
    }
    fs::write(encrypted, b"unreadable encrypted manifest fixture").unwrap();
    let corrupt = server
        .owner_command("restore_preview", None, &json!({"backup_id":backup_id}))
        .await;
    assert_eq!(corrupt.status(), StatusCode::ACCEPTED);
    let (_, refused) = server.terminal(&server.db.owner, None, corrupt).await;
    assert_eq!(refused["error"]["code"], "RESTORE_VERIFICATION_FAILED");
    wait_for_failed_restore_hold_release(server).await;
}

async fn wait_for_failed_restore_hold_release(server: &Assembly) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let held: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM checklist.storage_holds
                WHERE kind='restore_backup' AND state='active')",
            )
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if !held {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("release the failed operation's source hold");
}
