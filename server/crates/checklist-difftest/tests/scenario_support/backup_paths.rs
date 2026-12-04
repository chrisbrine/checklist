use super::{app_transfer, operation_result, worker::write_private};
use crate::{
    assembly::{Assembly, response_bytes, response_json, send},
    identity_fixture::PROJECT,
};
use checklist_domain::identity::Digest;
use checklist_object_operations::backend::GRANT_HEADER;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) async fn create_verified_restore(server: &Assembly, backup: &Value) -> Value {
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

pub(super) fn register_projection(
    server: &Assembly,
    root: &Path,
    backup: &Value,
    expected: &Value,
) {
    let backup_id = backup["backup_id"].as_str().unwrap();
    let scratch = root.parent().unwrap();
    let projections = scratch.join("projections");
    let generation = projections.join(backup_id);
    for directory in [&projections, &generation] {
        fs::DirBuilder::new().mode(0o700).create(directory).unwrap();
    }
    let spool = generation.join(Digest::hash(PROJECT.as_bytes()).to_string());
    write_private(&spool, b"{\"type\":\"recovery_image\"}\n");
    let executable = PathBuf::from(env::var_os("CHECKLIST_3I_SERVER").unwrap());
    let identity = server.db.store.identity();
    let profile = scratch.join("projection-profile.json");
    write_private(
        &profile,
        &serde_json::to_vec(&json!({
            "destination":{"server":identity.server_id,"incarnation":identity.incarnation,
                "build":Digest::hash(&fs::read(&executable).unwrap()).as_bytes()},
            "database_url_file":server.directory.join("postgres"),
            "verification_key_file":scratch.join("unused-verifier")
        }))
        .unwrap(),
    );
    let invocation = |digest: &str| {
        let mut command = Command::new(&executable);
        command
            .env_clear()
            .args(["move-import", "register-projection", "--operator-config"])
            .arg(&profile)
            .args([
                "--backup-id",
                backup_id,
                "--manifest-sha256",
                digest,
                "--project",
                PROJECT,
                "--work-dir",
            ])
            .arg(scratch)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.status().unwrap().success()
    };
    assert!(
        !invocation(backup["manifest_sha256"].as_str().unwrap()),
        "untyped spool refused"
    );
    fs::write(&spool, format!("{expected}\n")).unwrap();
    assert!(!invocation(&Digest::hash(b"other backup").to_string()));
    assert!(
        invocation(backup["manifest_sha256"].as_str().unwrap()),
        "operator could not seal the typed projection"
    );
}

pub(super) async fn check_portable_export(server: &Assembly, export: &Value, expected: &Value) {
    assert_eq!(export["part_count"], 1);
    let manifest_id = export["manifest_id"].as_str().unwrap();
    let fetch = async |part: &str| {
        let path = format!(
            "/v1/projects/{PROJECT}/exports/{}/parts/{part}",
            export["export_id"].as_str().unwrap()
        );
        let response = send(server.get_query(
            &path,
            &server.db.owner,
            &[(
                "manifest_sha256",
                export["manifest_sha256"].as_str().unwrap(),
            )],
        ))
        .await;
        let status = response.status();
        let (_, lease) = response_json(response, status).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "GET {path}: portable part lease refused: {}",
            lease["error"]["code"].as_str().unwrap_or("no-code")
        );
        read_portable_part(server, &lease["data"]).await
    };
    let manifest = fetch(manifest_id).await;
    let part_id = manifest["parts"][0]["id"].as_str().unwrap();
    assert_eq!(fetch(part_id).await, *expected);
}

async fn read_portable_part(server: &Assembly, lease: &Value) -> Value {
    let response = send(app_transfer(server.transfer(Method::GET, lease))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let content = response_bytes(response).await;
    assert_eq!(lease["size"], content.len());
    assert_eq!(lease["sha256"], Digest::hash(&content).to_string());
    let grant: uuid::Uuid = serde_json::from_value(lease["headers"][GRANT_HEADER].clone())
        .expect("transfer grant UUID");
    super::wait_for_transfer_end(|| {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions WHERE grant_id=$1 AND finished_at IS NOT NULL)")
            .bind(grant)
            .fetch_one(&server.db.pool)
    })
    .await;
    serde_json::from_slice(&content).unwrap()
}
