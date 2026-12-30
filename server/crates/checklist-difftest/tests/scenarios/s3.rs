use crate::{
    assembly::{Assembly, response_bytes, send},
    backup_paths::{check_portable_export, create_verified_restore, register_projection},
    identity_fixture::PROJECT,
    linked_round::owner,
    steps::{project_query, query, text},
    tickets::{queued_ticket, seed_project},
    upload::{operation_result, signed_at, upload},
    worker::{PrivateWorker, captured_backup, private_worker},
};
use checklist_domain::identity::Digest;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path, time::Duration};
use tokio::time::{sleep, timeout};

const BYTES: &[u8] = b"W2 exact managed attachment";

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: assembled HTTPS, PostgreSQL, Garage and private backup worker"
)]
async fn s3_storage_cycle() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "W2 durable attachment").await;
    let uploaded = check_version_lease(&server, &ticket).await;
    let (mut worker, root) = private_worker(&server).await;
    let backup = capture_and_prune(&server, &mut worker, &root).await;
    let restore = create_verified_restore(&server, &backup).await;
    assert_ne!(
        restore["store_incarnation"],
        server.db.store.identity().incarnation.to_string()
    );
    let copy = root.parent().unwrap().join(text(&restore, "restore_id"));
    assert_eq!(
        fs::read(copy.join(text(&uploaded, "object_id"))).unwrap(),
        BYTES
    );
    export_portable(&server, &root, &backup).await;
}

async fn check_version_lease(server: &Assembly, ticket: &str) -> Value {
    let first = upload(server, Some(ticket), "w2-version.txt", "attachment", BYTES).await;
    let series = text(&first, "object_series_id");
    let lease = owner(server, "attachment_read", json!({
        "attachment_id":series, "object_version":first["object_version"], "representation":"original",
    })).await;
    assert_eq!(lease["object_id"], first["object_id"]);
    assert_eq!(lease["object_version"], first["object_version"]);
    let digest = json!(Digest::hash(BYTES));
    assert_attachment_metadata(server, ticket, series, &digest).await;
    assert_eq!(lease["sha256"], digest);
    let get = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(response_bytes(get).await, BYTES);
    owner(
        server,
        "attachment_read_release",
        json!({"read_hold_id":lease["read_hold_id"]}),
    )
    .await;
    first
}

async fn assert_attachment_metadata(server: &Assembly, ticket: &str, series: &str, digest: &Value) {
    let metadata = project_query(
        server,
        &server.db.owner,
        "/v1/queries/attachment_read",
        &[("attachment_id", series)],
    )
    .await;
    assert_eq!(metadata["id"], series);
    assert_eq!(metadata["task_id"], ticket);
    assert_eq!(&metadata["sha256"], digest);
    assert!(metadata.get("transfer").is_none());
}

async fn capture_and_prune(server: &Assembly, worker: &mut PrivateWorker, root: &Path) -> Value {
    set_keep_two(server).await;
    let mut backups = Vec::new();
    for _ in 0..3 {
        worker.ensure_running();
        let backup = captured_backup(server, "W2 encrypted storage cycle").await;
        assert!(backup["manifest_sha256"].is_string());
        assert_encrypted(&root.join("system/backups").join(text(&backup, "backup_id")));
        backups.push(backup);
    }
    let data = root.join("system/backups");
    let oldest = text(&backups[0], "backup_id");
    timeout(Duration::from_secs(25), async {
        while data.join(oldest).exists() {
            worker.ensure_running();
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("private worker retires the oldest generation");
    assert_pruned(server, &data, oldest, &backups[1..]).await;
    backups.pop().unwrap()
}

async fn set_keep_two(server: &Assembly) {
    let retention = server
        .owner_command(
            "backup_retention_set",
            None,
            &json!({"backup_keep_count":2}),
        )
        .await;
    operation_result(server, retention, None).await;
    let visible = query(
        server,
        &server.db.owner,
        "/v1/queries/backup_retention_get",
        &[],
    )
    .await;
    assert_eq!(visible["backup_keep_count"], 2);
}

async fn assert_pruned(server: &Assembly, data: &Path, oldest: &str, retained: &[Value]) {
    crate::assembly::json_response(
        server.get(&format!("/v1/backups/{oldest}"), &server.db.owner),
        StatusCode::NOT_FOUND,
    )
    .await;
    for backup in retained {
        let id = text(backup, "backup_id");
        assert_encrypted(&data.join(id));
        let visible = query(server, &server.db.owner, &format!("/v1/backups/{id}"), &[]).await;
        assert_eq!(visible["status"], "complete");
        assert_eq!(visible["manifest_sha256"], backup["manifest_sha256"]);
    }
    let refused = server
        .owner_command("restore_preview", None, &json!({"backup_id":oldest}))
        .await;
    let (status, receipt) = server.terminal(&server.db.owner, None, refused).await;
    assert!(!status.is_success());
    assert_eq!(receipt["error"]["code"], "BACKUP_INCOMPLETE");
}

fn assert_encrypted(generation: &Path) {
    const AGE_HEADER: &[u8] = b"age-encryption.org/v1\n";
    let manifest = fs::read_dir(generation.join("manifest"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut prefix = [0; AGE_HEADER.len()];
    fs::File::open(manifest)
        .unwrap()
        .read_exact(&mut prefix)
        .unwrap();
    assert_eq!(prefix, AGE_HEADER);
}

async fn export_portable(server: &Assembly, root: &Path, backup: &Value) {
    let expected = json!({"type":"project","rows":{"id":PROJECT,"name":PROJECT,"archived":false}});
    register_projection(server, root, backup, &expected);
    let backup_id = text(backup, "backup_id");
    let export = signed_at(
        server,
        "backup_export",
        &format!("/v1/backups/{backup_id}/export"),
        &json!({"backup_id":backup_id,"format_version":1}),
        json!({"project_id":PROJECT,"format_version":1}),
    )
    .await;
    let receipt = operation_result(server, export, Some(PROJECT)).await;
    check_portable_export(server, &receipt["data"], &expected).await;
}
