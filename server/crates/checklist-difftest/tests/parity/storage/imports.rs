use super::{operation_result, owner_storage_action, seed_project, upload};
use crate::{
    assembly::{Admission, Assembly, json_response, response_json, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};

pub(super) async fn staged_project_bytes_import_and_replay_with_inert_history() {
    let mut server = Assembly::start().await;
    seed_project(&server).await;
    let args = preview_staged_import(&server).await;
    let admitted = server.mint(&server.db.owner).await;
    let (accepted, operation) = interrupt_import(&mut server, &args, &admitted).await;
    let first = resume_import(&server, &args, &admitted, &accepted, &operation).await;
    let receipt = first["data"]["receipt_id"]
        .as_str()
        .expect("exact scoped import receipt");
    let imported = check_inert_import(&server, receipt).await;
    check_import_rollback(&server, receipt, &imported, &args).await;
}

fn import_commit_request(
    server: &Assembly,
    args: &Value,
    admission: &Admission,
    envelope: &checklist_domain::identity::Envelope,
) -> RequestBuilder {
    let owner = &server.db.owner;
    sign(
        server.command("import_commit", Some(PROJECT), args, owner, admission),
        owner,
        envelope,
        &server.db.owner_key,
    )
}

async fn interrupt_import(
    server: &mut Assembly,
    args: &Value,
    admitted: &Admission,
) -> (Value, String) {
    let envelope = server
        .owner_headers("import_commit", Some(PROJECT), args, admitted)
        .await;
    // Block only the structural apply. The actual HTTP admission can still
    // commit, and no import rows can be written by the old process.
    let mut structural = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut structural, PROJECT)
        .await
        .unwrap();
    let (_, accepted) = response_json(
        send(import_commit_request(server, args, admitted, &envelope)).await,
        StatusCode::ACCEPTED,
    )
    .await;
    let operation = accepted["operation_id"].as_str().unwrap().to_owned();
    server.stop_http();
    structural.rollback().await.unwrap();
    server.restart_http_in_place().await;
    let interrupted = server
        .wait_operation(&server.db.owner, &operation, Some(PROJECT), "0")
        .await;
    assert_eq!(interrupted["operation_id"], operation.as_str());
    assert_eq!(interrupted["command_id"], accepted["command_id"]);
    assert_eq!(interrupted["error"]["code"], "OPERATION_INTERRUPTED");
    (accepted, operation)
}

async fn resume_import(
    server: &Assembly,
    args: &Value,
    admitted: &Admission,
    accepted: &Value,
    operation: &str,
) -> Value {
    let owner = &server.db.owner;
    let renewed = server
        .owner_headers("import_commit", Some(PROJECT), args, admitted)
        .await;
    let retry = send(import_commit_request(server, args, admitted, &renewed)).await;
    let (_, pending) = response_json(retry, StatusCode::ACCEPTED).await;
    assert_eq!(pending["operation_id"], operation);
    let first = server
        .wait_operation(owner, operation, Some(PROJECT), "10")
        .await;
    assert_eq!(first["wait"]["finished"], true);
    assert_eq!(first["command_id"], accepted["command_id"]);
    assert!(first["error"].is_null(), "{}", first["error"]["code"]);
    let replay = operation_result(
        server,
        send(import_commit_request(server, args, admitted, &renewed)).await,
        Some(PROJECT),
    )
    .await;
    assert_eq!(first["data"]["receipt_id"], replay["data"]["receipt_id"]);
    first
}

fn import_receipt_request(server: &Assembly, project: &str, receipt: &str) -> RequestBuilder {
    server.get_query(
        "/v1/queries/import_receipt_get",
        &server.db.owner,
        &[("project_id", project), ("receipt_id", receipt)],
    )
}

async fn read_import_receipt(server: &Assembly, receipt: &str) -> Value {
    let request = import_receipt_request(server, PROJECT, receipt);
    json_response(request, StatusCode::OK).await.1
}

async fn check_inert_import(server: &Assembly, receipt: &str) -> Value {
    let imported = read_import_receipt(server, receipt).await;
    assert_eq!(imported["data"]["state"], "committed");
    let foreign = send(import_receipt_request(server, OTHER_PROJECT, receipt)).await;
    assert!(matches!(
        foreign.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND state='active'",
    )
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        attempts, 0,
        "historical import must not recreate work authority"
    );
    let exported = server
        .owner_command("export_project", Some(PROJECT), &json!({}))
        .await;
    let exported = operation_result(server, exported, Some(PROJECT)).await;
    let history = exported["data"]["import_record"].to_string();
    assert!(history.contains("original-owner"));
    assert!(history.contains("source-key"));
    let raw = exported["data"].to_string();
    for marker in [
        "foreign-fixture-marker",
        "synthetic-claim-marker",
        "synthetic-access-marker",
        "synthetic-route-marker",
    ] {
        assert!(
            !raw.contains(marker),
            "re-export leaked a synthetic control"
        );
    }
    imported
}

async fn check_import_rollback(server: &Assembly, receipt: &str, imported: &Value, args: &Value) {
    let owner = &server.db.owner;
    let rollback = server
        .owner_command(
            "import_rollback",
            Some(PROJECT),
            &json!({
                "receipt_id":receipt,"expected_revision":imported["data"]["revision"],
            }),
        )
        .await;
    let rollback = operation_result(server, rollback, Some(PROJECT)).await;
    assert_eq!(rollback["data"]["preserved_managed_bytes"], true);
    let rolled_back = read_import_receipt(server, receipt).await;
    assert_eq!(rolled_back["data"]["state"], "rolled_back");
    assert_eq!(rolled_back["data"]["revision"], 2);
    let (status, denied) = server
        .terminal(
            owner,
            Some(PROJECT),
            server
                .owner_command("import_commit", Some(PROJECT), args)
                .await,
        )
        .await;
    assert!(!status.is_success());
    assert_eq!(denied["error"]["code"], "IMPORT_SOURCE_CONFLICT");
}

pub(super) async fn import_later_work_blocks_rollback_and_purge_retires_history() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let args = preview_staged_import(&server).await;
    let imported = owner_storage_action(&server, "import_commit", args.clone()).await;
    let receipt = imported["receipt_id"].as_str().unwrap();
    let ticket: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.tickets
         WHERE project_id=$1 AND details->>'import_receipt_id'=$2",
    )
    .bind(PROJECT)
    .bind(receipt)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    owner_storage_action(
        &server,
        "message_send",
        json!({"task_id":ticket,"body":"Synthetic work added after the imported record."}),
    )
    .await;
    let rollback = server
        .owner_command(
            "import_rollback",
            Some(PROJECT),
            &json!({"receipt_id":receipt,"expected_revision":1}),
        )
        .await;
    let (_, denied) = server
        .terminal(&server.db.owner, Some(PROJECT), rollback)
        .await;
    assert_eq!(denied["error"]["code"], "IMPORT_ROLLBACK_CHANGED");

    purge_imported_ticket(&server, &ticket).await;
    check_retired_import(&server, receipt, args, &ticket).await;
}

async fn purge_imported_ticket(server: &Assembly, ticket: &str) {
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let trashed = owner_storage_action(
        server,
        "task_archive",
        json!({"task_id":ticket,"expected_revision":revision,"action":"trash"}),
    )
    .await;
    let revision = &trashed["revision"];
    let preview = owner_storage_action(
        server,
        "task_purge_preview",
        json!({"task_id":ticket,"expected_revision":revision}),
    )
    .await;
    assert_eq!(preview["can_purge"], true);
    owner_storage_action(
        server,
        "task_purge",
        json!({"task_id":ticket,"expected_revision":revision,"preview_digest":preview["digest"]}),
    )
    .await;
}

async fn check_retired_import(server: &Assembly, receipt: &str, args: Value, ticket: &str) {
    let retired = read_import_receipt(server, receipt).await;
    assert_eq!(retired["data"]["state"], "committed");
    assert_eq!(retired["data"]["history_state"], "retired");
    assert_eq!(retired["data"]["records"], json!([]));
    assert!(retired["data"].get("created_ids").is_none());
    let exported = owner_storage_action(server, "export_project", json!({})).await;
    assert!(
        exported["import_record"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    let replay = owner_storage_action(server, "import_commit", args).await;
    assert_eq!(replay, json!({"receipt_id":receipt,"source_replayed":true}));
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2"
        )
        .bind(PROJECT)
        .bind(ticket)
        .fetch_one(&server.db.pool)
        .await
        .unwrap()
    );
}

async fn preview_staged_import(server: &Assembly) -> Value {
    let input = include_bytes!("../../../fixtures/3Hc/project.json");
    let baseline: Value = crate::assembly::reference::fixture(
        "3Hc",
        include_str!("../../../fixtures/3Hc/scenarios.json"),
    );
    let stage = upload(
        server,
        None,
        "fixture-project.json",
        "project_import",
        input,
    )
    .await;
    let mut args = json!({
        "staged_upload":stage["upload_id"],"source_format":"checklist-project/1",
        "source_namespace":"3i-source-fixture",
    });
    let preview = owner_storage_action(server, "import_preview", args.clone()).await;
    assert_eq!(preview["authority"], baseline["review"]["authority"]);
    args["expected_revision"] = preview["destination_revision"].clone();
    args["preview_digest"] = preview["preview_digest"].clone();
    args
}
