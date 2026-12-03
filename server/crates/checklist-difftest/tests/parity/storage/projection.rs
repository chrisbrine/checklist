use super::super::upload::wait_for_transfer_end;
use super::{
    app_transfer, operation_result, seed_project, signed_at,
    worker::{captured_backup, private_worker, write_private},
};
use crate::{
    assembly::{Assembly, json_response, response_bytes, send},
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

pub(super) async fn operator_registers_captured_projection_for_signed_exact_part_transfer() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let row: (String, bool) =
        sqlx::query_as("SELECT name,archived FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    let expected = json!({"type":"project","rows":{"id":PROJECT,"name":row.0,"archived":row.1}});
    let (_worker, root) = private_worker(&server).await;
    let backup = captured_backup(&server).await;
    let backup_id = backup["backup_id"].as_str().unwrap();
    sqlx::query("UPDATE checklist.projects SET name='Changed since capture' WHERE id=$1")
        .bind(PROJECT)
        .execute(&server.db.pool)
        .await
        .unwrap();
    let args = json!({"backup_id":backup_id,"format_version":1});
    let path = format!("/v1/backups/{backup_id}/export");
    let command_body = json!({"project_id":PROJECT,"format_version":1});
    let reply = signed_at(&server, "backup_export", &path, &args, command_body.clone()).await;
    let (_, missing) = server
        .terminal(&server.db.owner, Some(PROJECT), reply)
        .await;
    assert_eq!(missing["error"]["code"], "PORTABLE_PROJECTION_REQUIRED");

    register_projection(&server, &root, &backup, &expected);
    let reply = signed_at(&server, "backup_export", &path, &args, command_body).await;
    let published = operation_result(&server, reply, Some(PROJECT)).await;
    check_portable_export(&server, &published["data"], &expected).await;
}

fn register_projection(server: &Assembly, root: &Path, backup: &Value, expected: &Value) {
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

async fn check_portable_export(server: &Assembly, export: &Value, expected: &Value) {
    assert_eq!(export["part_count"], 1);
    let manifest_id = export["manifest_id"].as_str().unwrap();
    let fetch = async |part: &str| {
        let path = format!(
            "/v1/projects/{PROJECT}/exports/{}/parts/{part}",
            export["export_id"].as_str().unwrap()
        );
        let (_, lease) = json_response(
            server.get_query(
                &path,
                &server.db.owner,
                &[(
                    "manifest_sha256",
                    export["manifest_sha256"].as_str().unwrap(),
                )],
            ),
            StatusCode::OK,
        )
        .await;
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
    wait_for_transfer_end(|| {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions WHERE grant_id=$1 AND finished_at IS NOT NULL)")
            .bind(grant)
            .fetch_one(&server.db.pool)
    })
    .await;
    serde_json::from_slice(&content).unwrap()
}
