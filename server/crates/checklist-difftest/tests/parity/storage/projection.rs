use super::{
    backup_paths::{check_portable_export, register_projection},
    operation_result, seed_project, signed_at,
    worker::{captured_backup, private_worker},
};
use crate::{assembly::Assembly, identity_fixture::PROJECT};
use serde_json::json;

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
    let backup = captured_backup(&server, "storage integration fixture").await;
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
