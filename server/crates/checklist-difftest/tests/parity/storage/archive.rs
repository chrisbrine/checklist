use super::{OBJECT, owner_storage_action, queued_ticket, seed_project, upload};
use crate::{
    assembly::{Assembly, json_response, send},
    identity_fixture::PROJECT,
};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

fn archive_fixture() -> Value {
    serde_json::from_str(include_str!("../../../fixtures/3Ha/scenarios.json")).expect("checked-in baseline fixture")
}

pub(super) async fn changed_ticket_invalidates_purge_preview_without_removing_ticket() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let baseline = archive_fixture();
    let task = queued_ticket(&server, "Purge preview guard").await;
    let trashed = owner_storage_action(
        &server,
        "task_archive",
        json!({"task_id":task,"expected_revision":1,"action":"trash"}),
    )
    .await;
    assert_eq!(trashed["trashed"], true);
    let revision = &trashed["revision"];
    let preview = owner_storage_action(
        &server,
        "task_purge_preview",
        json!({"task_id":task,"expected_revision":revision}),
    )
    .await;
    assert_eq!(preview["can_purge"], true);
    let note = owner_storage_action(
        &server,
        "message_send",
        json!({
            "task_id":task,"body":"This note was saved after the purge preview.",
        }),
    )
    .await;
    assert!(note["id"].is_string());
    check_stale_purge(&server, &task, revision, &preview, &baseline).await;
}

async fn check_stale_purge(
    server: &Assembly,
    task: &str,
    revision: &Value,
    preview: &Value,
    baseline: &Value,
) {
    let owner = &server.db.owner;
    let purge = server
        .owner_command(
            "task_purge",
            Some(PROJECT),
            &json!({
                "task_id":task,"expected_revision":revision,"preview_digest":preview["digest"],
            }),
        )
        .await;
    let (status, denied) = server.terminal(owner, Some(PROJECT), purge).await;
    assert!(!status.is_success());
    assert_eq!(denied["error"]["code"], baseline["purge"]["stale"]);
    let path = format!("/v1/projects/{PROJECT}/tickets/{task}");
    let (_, ticket) = json_response(server.get(&path, &server.db.owner), StatusCode::OK).await;
    assert_eq!(ticket["data"]["title"], "Purge preview guard");
}

pub(super) async fn archive_cleanup_undo_keeps_the_exact_garage_original() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let paired = archive_fixture();
    let sample: Value = serde_json::from_str(OBJECT).unwrap();
    let size = paired["archive"]["selected_bytes"].as_u64().unwrap() as usize;
    let bytes = &sample["body"].as_str().unwrap().as_bytes()[..size];
    let created = owner_storage_action(
        &server,
        "task_create",
        json!({
            "epic_id":"epic","title":"Fixture archive with protected original",
        }),
    )
    .await;
    let ticket = created["id"].as_str().unwrap();
    let original = upload(&server, Some(ticket), "archive.txt", "attachment", bytes).await;
    let attachment = original["object_series_id"].as_str().unwrap();
    configure_archive_cleanup(&server).await;

    let archive =
        reject_stale_archive(&server, ticket, attachment, &created["revision"], &paired).await;
    archive_and_restore(&server, ticket, archive, attachment, bytes).await;
}

async fn reject_stale_archive(
    server: &Assembly,
    ticket: &str,
    attachment: &str,
    revision: &Value,
    paired: &Value,
) -> Value {
    let owner = &server.db.owner;
    let preview = owner_storage_action(
        server,
        "attachment_cleanup_preview",
        json!({"task_id":ticket}),
    )
    .await;
    assert_eq!(
        preview["attachment_ids"],
        json!([attachment]),
        "archive holds: {}",
        preview["holds"]
    );
    assert_eq!(preview["clean_bytes"], paired["archive"]["selected_bytes"]);
    let edited = owner_storage_action(server, "task_edit", json!({
        "task_id":ticket,"expected_revision":revision,"patch":{"title":"Archive preview no longer current"},
    })).await;
    let archive = json!({
        "task_id":ticket,"expected_revision":edited["revision"],"cleanup":true,
        "cleanup_preview_id":preview["cleanup_preview_id"],
    });
    let stale = server
        .owner_command("task_archive", Some(PROJECT), &archive)
        .await;
    let (status, failure) = server.terminal(owner, Some(PROJECT), stale).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], paired["archive"]["stale"]);

    archive
}

async fn configure_archive_cleanup(server: &Assembly) {
    owner_storage_action(server, "archive_storage_settings", json!({
        "expected_revision":1,"settings_revision":1,"archive_storage":{
            "preset":"clean_large_managed_on_archive","large_original_bytes":1,"retained_budget_bytes":0
        },
    })).await;
}

async fn archive_and_restore(
    server: &Assembly,
    ticket: &str,
    mut archive: Value,
    attachment: &str,
    bytes: &[u8],
) {
    let owner = &server.db.owner;
    let current = owner_storage_action(
        server,
        "attachment_cleanup_preview",
        json!({"task_id":ticket}),
    )
    .await;
    archive["cleanup_preview_id"] = current["cleanup_preview_id"].clone();
    let applied = owner_storage_action(server, "task_archive", archive).await;
    let job = applied["cleanup_job"]["id"].as_str().unwrap();
    let detail = format!("/v1/projects/{PROJECT}/tickets/{ticket}");
    let (_, archived) = json_response(server.get(&detail, owner), StatusCode::OK).await;
    assert_eq!(archived["data"]["archived"], true);
    let restored = owner_storage_action(server, "task_archive", json!({
        "task_id":ticket,"expected_revision":archived["data"]["revision"],"action":"unarchive","undo":true,
    })).await;
    assert_eq!(restored["archived"], false);
    let job_state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(job)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(job_state, "canceled");

    check_preserved_original(server, attachment, bytes).await;
}

async fn check_preserved_original(server: &Assembly, attachment: &str, bytes: &[u8]) {
    let size = bytes.len();
    let read = owner_storage_action(
        server,
        "attachment_read",
        json!({
            "attachment_id":attachment,"representation":"original","offset":0,"length":size,
        }),
    )
    .await;
    let range = send(server.transfer(Method::GET, &read["transfer"])).await;
    assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.bytes().await.unwrap().as_ref(), bytes);
}
