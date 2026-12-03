#[path = "../object_retention/backup_identity.rs"]
mod backup_identity;

use super::work::{queued_ticket, seed_project};
use crate::{
    assembly::{Assembly, binding, json_response, response_bytes, response_json, send, sign},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_domain::identity::Digest;
use checklist_objects::backups::{ExactStorage, FileProof, StoredObject};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url, header};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

const OBJECT: &str = include_str!("../../fixtures/4A/managed-range.json");

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled TLS endpoint"
)]
async fn rust_client_requires_the_configured_ca_and_certificate_name() {
    use checklist_client::transport::{Endpoint, Trust};
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

    let server = Assembly::start().await;
    Endpoint::new(&server.origin, Trust::PemRoots(server.ca_pem()))
        .unwrap()
        .check_health()
        .await
        .expect("explicit CA authenticates the TLS endpoint");
    assert!(
        Endpoint::new(&server.origin, Trust::Platform)
            .unwrap()
            .check_health()
            .await
            .is_err()
    );

    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let unrelated = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap())
        .unwrap()
        .pem();
    assert!(
        Endpoint::new(&server.origin, Trust::PemRoots(unrelated.as_bytes()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );

    let mut wrong_name = Url::parse(&server.origin).unwrap();
    wrong_name.set_host(Some("localhost")).unwrap();
    assert!(
        Endpoint::new(wrong_name.as_str(), Trust::PemRoots(server.ca_pem()))
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled service metadata and owner routes"
)]
async fn bootstrap_service_identity_and_installation_backup_retention() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let (_, service) =
        json_response(server.request(Method::GET, "/v1/service"), StatusCode::OK).await;
    let installation = server.db.store.identity();
    assert_eq!(
        service["data"]["server_id"],
        installation.server_id.to_string()
    );
    assert_eq!(
        service["data"]["incarnation"],
        installation.incarnation.to_string()
    );
    assert!(
        service["data"]["authority_epoch"]
            .as_i64()
            .is_some_and(|epoch| epoch > 0)
    );
    assert_eq!(service["data"]["transfer_origin"], server.transfer_origin);
    let caps = service["data"]["capabilities"]
        .as_array()
        .expect("service capabilities");
    for name in [
        "command_admissions",
        "events",
        "mcp",
        "owner_reauth",
        "presigned_transfers",
    ] {
        assert!(
            caps.iter().any(|cap| cap == name),
            "missing capability {name}"
        );
    }
    let (_, orchestrator) =
        json_response(server.get("/v1/orchestrator", owner), StatusCode::OK).await;
    assert_eq!(orchestrator["data"]["revision"], 0);

    let route = "/v1/queries/backup_retention_get";
    let call = || server.get(route, owner);
    let (_, initial) = json_response(call(), StatusCode::OK).await;
    assert_eq!(initial["data"]["backup_keep_count"], 2);
    let method = "backup_retention_set";
    let invalid = server
        .owner_command(method, None, &json!({"backup_keep_count":1.5}))
        .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let (key, machine) = server
        .machine(&["backup_retention_get", "backup_retention_set"])
        .await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding(
                "worker",
                "backup-worker",
                &["backup_retention_get", "backup_retention_set"],
            ),
        )
        .await;
    let denied_read = send(server.get(route, &worker)).await;
    assert_eq!(denied_read.status(), StatusCode::FORBIDDEN);
    let admission = server.mint(&worker).await;
    let denied = send(server.command(
        method,
        None,
        &json!({"backup_keep_count":1}),
        &worker,
        &admission,
    ))
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let changed = server
        .owner_command(method, None, &json!({"backup_keep_count":1}))
        .await;
    let reply = operation_result(&server, changed, None).await;
    if let Some(count) = reply["data"]["backup_keep_count"].as_u64() {
        assert_eq!(count, 1);
    }
    let (_, retained) = json_response(call(), StatusCode::OK).await;
    assert_eq!(retained["data"]["backup_keep_count"], 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled retention command and preview hooks"
)]
async fn changed_ticket_invalidates_purge_preview_without_removing_ticket() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let baseline: Value = crate::assembly::reference::fixture(
        "3Ha",
        include_str!("../../fixtures/3Ha/scenarios.json"),
    );
    let task = queued_ticket(&server, "Purge preview guard").await;
    let owner = &server.db.owner;
    let trash = server
        .owner_command(
            "task_archive",
            Some(PROJECT),
            &json!({"task_id":task,"expected_revision":1,"action":"trash"}),
        )
        .await;
    let trashed = operation_result(&server, trash, Some(PROJECT)).await;
    assert_eq!(trashed["data"]["trashed"], true);
    let revision = &trashed["data"]["revision"];
    let preview = server
        .owner_command(
            "task_purge_preview",
            Some(PROJECT),
            &json!({"task_id":task,"expected_revision":revision}),
        )
        .await;
    let preview = operation_result(&server, preview, Some(PROJECT)).await;
    assert_eq!(preview["data"]["can_purge"], true);
    let note = server
        .owner_command(
            "message_send",
            Some(PROJECT),
            &json!({
                "task_id":task,"body":"This note was saved after the purge preview.",
            }),
        )
        .await;
    let note = operation_result(&server, note, Some(PROJECT)).await;
    assert!(note["data"]["id"].is_string());
    let purge = server
        .owner_command(
            "task_purge",
            Some(PROJECT),
            &json!({
                "task_id":task,"expected_revision":revision,"preview_digest":preview["data"]["digest"],
            }),
        )
        .await;
    let (status, denied) = server.terminal(owner, Some(PROJECT), purge).await;
    assert!(!status.is_success());
    assert_eq!(denied["error"]["code"], baseline["purge"]["stale"]);
    let (_, ticket) = json_response(
        server.get(
            &format!("/v1/projects/{PROJECT}/tickets/{task}"),
            &server.db.owner,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ticket["data"]["title"], "Purge preview guard");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled archive preview, undo and real protected bytes"
)]
async fn archive_cleanup_undo_keeps_the_exact_garage_original() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let owner = &server.db.owner;
    let paired: Value = crate::assembly::reference::fixture(
        "3Ha",
        include_str!("../../fixtures/3Ha/scenarios.json"),
    );
    let sample: Value = serde_json::from_str(OBJECT).unwrap();
    let size = paired["archive"]["selected_bytes"].as_u64().unwrap() as usize;
    let bytes = &sample["body"].as_str().unwrap().as_bytes()[..size];
    let created = server
        .owner_command(
            "task_create",
            Some(PROJECT),
            &json!({
                "epic_id":"epic","title":"Fixture archive with protected original",
            }),
        )
        .await;
    let created = operation_result(&server, created, Some(PROJECT)).await;
    let ticket = created["data"]["id"].as_str().unwrap();
    let original = upload(&server, Some(ticket), "archive.txt", "attachment", bytes).await;
    let attachment = original["object_series_id"].as_str().unwrap();
    let settings = server.owner_command("archive_storage_settings", Some(PROJECT), &json!({
        "expected_revision":1,"settings_revision":1,"archive_storage":{
            "preset":"clean_large_managed_on_archive","large_original_bytes":1,"retained_budget_bytes":0
        },
    })).await;
    operation_result(&server, settings, Some(PROJECT)).await;

    let preview = server
        .owner_command(
            "attachment_cleanup_preview",
            Some(PROJECT),
            &json!({"task_id":ticket}),
        )
        .await;
    let preview = operation_result(&server, preview, Some(PROJECT)).await;
    assert_eq!(
        preview["data"]["attachment_ids"],
        json!([attachment]),
        "archive holds: {}",
        preview["data"]["holds"]
    );
    assert_eq!(
        preview["data"]["clean_bytes"],
        paired["archive"]["selected_bytes"]
    );
    let edit = server.owner_command("task_edit", Some(PROJECT), &json!({
        "task_id":ticket,"expected_revision":created["data"]["revision"],"patch":{"title":"Archive preview no longer current"},
    })).await;
    let edited = operation_result(&server, edit, Some(PROJECT)).await;
    let mut archive = json!({
        "task_id":ticket,"expected_revision":edited["data"]["revision"],"cleanup":true,
        "cleanup_preview_id":preview["data"]["cleanup_preview_id"],
    });
    let stale = server
        .owner_command("task_archive", Some(PROJECT), &archive)
        .await;
    let (status, failure) = server.terminal(owner, Some(PROJECT), stale).await;
    assert!(!status.is_success());
    assert_eq!(failure["error"]["code"], paired["archive"]["stale"]);

    let current = server
        .owner_command(
            "attachment_cleanup_preview",
            Some(PROJECT),
            &json!({"task_id":ticket}),
        )
        .await;
    let current = operation_result(&server, current, Some(PROJECT)).await;
    archive["cleanup_preview_id"] = current["data"]["cleanup_preview_id"].clone();
    let applied = server
        .owner_command("task_archive", Some(PROJECT), &archive)
        .await;
    let applied = operation_result(&server, applied, Some(PROJECT)).await;
    let job = applied["data"]["cleanup_job"]["id"].as_str().unwrap();
    let detail = format!("/v1/projects/{PROJECT}/tickets/{ticket}");
    let (_, archived) = json_response(server.get(&detail, owner), StatusCode::OK).await;
    assert_eq!(archived["data"]["archived"], true);
    let undo = server.owner_command("task_archive", Some(PROJECT), &json!({
        "task_id":ticket,"expected_revision":archived["data"]["revision"],"action":"unarchive","undo":true,
    })).await;
    let restored = operation_result(&server, undo, Some(PROJECT)).await;
    assert_eq!(restored["data"]["archived"], false);
    let job_state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(job)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(job_state, "canceled");

    let read = server
        .owner_command(
            "attachment_read",
            Some(PROJECT),
            &json!({
                "attachment_id":attachment,"representation":"original","offset":0,"length":size,
            }),
        )
        .await;
    let read = operation_result(&server, read, Some(PROJECT)).await;
    let range = send(server.transfer(Method::GET, &read["data"]["transfer"])).await;
    assert_eq!(range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.bytes().await.unwrap().as_ref(), bytes);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the production signer, transfer edge and Garage"
)]
async fn published_object_serves_the_exact_paired_range_then_releases_hold() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut fixture: Value = serde_json::from_str(OBJECT).unwrap();
    if let Some(swift) = crate::assembly::reference::paired("4A") {
        fixture["expected"] = swift.get("range").expect("observed Swift range").clone();
        assert_eq!(swift["hold_state"], "released");
    }
    let ticket = queued_ticket(&server, "Exact range").await;
    let bytes = fixture["body"].as_str().unwrap().as_bytes();
    let name = "paired-range.txt";
    let upload = upload(&server, Some(&ticket), name, "attachment", bytes).await;
    let attachment = upload["object_series_id"]
        .as_str()
        .expect("published attachment ID");
    let read = "/v1/queries/attachment_read";
    let (_, metadata) = json_response(
        server.get_query(
            read,
            &server.db.owner,
            &[("project_id", PROJECT), ("attachment_id", attachment)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(metadata["data"]["sha256"], fixture["expected"]["sha256"]);
    assert!(metadata["data"].get("transfer").is_none());
    let foreign = send(server.get_query(
        read,
        &server.db.owner,
        &[("project_id", OTHER_PROJECT), ("attachment_id", attachment)],
    ))
    .await;
    assert!(matches!(
        foreign.status(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));

    let lease = response_json(
        server
            .owner_command(
                "attachment_read",
                Some(PROJECT),
                &json!({
                    "attachment_id":attachment,"representation":"original",
                    "offset":fixture["offset"],"length":fixture["length"],
                }),
            )
            .await,
        StatusCode::OK,
    )
    .await
    .1;
    let grant = &lease["data"]["transfer"];
    assert_eq!(lease["data"]["representation"], "original");
    assert_eq!(lease["data"]["object_version"], upload["object_version"]);
    for field in ["size", "offset", "length", "sha256", "eof"] {
        assert_eq!(
            lease["data"][field], fixture["expected"][field],
            "lease {field}"
        );
    }
    let mut altered = grant.clone();
    altered["headers"]["range"] = json!("bytes=11-14");
    let denied = send(app_transfer(server.transfer(Method::GET, &altered))).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let fetched = send(app_transfer(server.transfer(Method::GET, grant))).await;
    assert_eq!(fetched.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(fetched.headers()[header::CONTENT_RANGE], "bytes 12-15/16");
    assert_eq!(fetched.headers()[header::CONTENT_LENGTH], "4");
    assert_eq!(fetched.headers()[header::CACHE_CONTROL], "no-store");
    let range = fetched
        .bytes()
        .await
        .expect("read exact bytes from the real edge");
    assert_eq!(
        range.as_ref(),
        fixture["expected"]["content"].as_str().unwrap().as_bytes()
    );
    assert_eq!(
        Digest::hash(&range).to_string(),
        fixture["expected"]["chunk_sha256"]
    );
    let released = server
        .owner_command(
            "attachment_read_release",
            Some(PROJECT),
            &json!({"read_hold_id":lease["data"]["read_hold_id"]}),
        )
        .await;
    assert_eq!(released.status(), StatusCode::OK);
    assert!(
        !send(server.transfer(Method::GET, grant))
            .await
            .status()
            .is_success()
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled attachment leases and the real transfer edge"
)]
async fn attachment_leases_label_the_preview_and_preserve_the_exact_original() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Versioned evidence").await;
    let original = upload(
        &server,
        Some(&ticket),
        "original.txt",
        "attachment",
        b"retained original",
    )
    .await;
    let attachment = original["object_series_id"].as_str().unwrap();
    check_attachment_bytes(
        &server,
        &json!({"attachment_id":attachment,"representation":"preview"}),
        "original",
        &original,
        b"retained original",
    )
    .await;

    let replacement = publish_upload(
        &server,
        json!({
            "task_id":ticket,"kind":"attachment","name":"replacement.txt","size":11,
            "sha256":Digest::hash(b"replacement"),"object_series_id":attachment,
            "expected_object_id":original["object_id"],
        }),
        b"replacement",
    )
    .await;
    check_attachment_bytes(
        &server,
        &json!({"attachment_id":attachment,"representation":"original"}),
        "original",
        &replacement,
        b"replacement",
    )
    .await;
    check_attachment_bytes(
        &server,
        &json!({"attachment_id":attachment,"representation":"original","object_version":original["object_version"]}),
        "original",
        &original,
        b"retained original",
    )
    .await;
    check_mcp_attachment_lease(&server, attachment, &original).await;

    let preview = upload(&server, Some(&ticket), "preview.txt", "media", b"preview").await;
    // Seed the persisted derivative link. Its bytes and version came through
    // the same real reserve, transfer and publication routes.
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ($1,'attachment',$2,'preview',$3,$4,true)",
    )
    .bind(uuid::Uuid::parse_str(preview["object_id"].as_str().unwrap()).unwrap())
    .bind(attachment)
    .bind(PROJECT)
    .bind(ticket)
    .execute(&server.db.pool)
    .await
    .unwrap();
    check_attachment_bytes(
        &server,
        &json!({"attachment_id":attachment,"representation":"preview"}),
        "preview",
        &preview,
        b"preview",
    )
    .await;
}

async fn check_mcp_attachment_lease(server: &Assembly, attachment: &str, original: &Value) {
    use checklist_client::commands::mcp::Mcp;

    let capabilities = &["attachment_read", "attachment_read_release"];
    let (key, machine) = server.machine(capabilities).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "versioned-evidence-reader", capabilities),
        )
        .await;
    let mut mcp = Mcp::new(server.session(&worker));
    let call = |id, name, arguments| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
    };
    for version in [json!(0), Value::Null] {
        let denied = mcp.exchange(call(1, "attachment_read", json!({
            "project_id":PROJECT,"attachment_id":attachment,"representation":"original","object_version":version,
        }))).await;
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["structuredContent"]["error"]["code"],
            "INVALID_INPUT"
        );
    }

    let read = mcp.exchange(call(2, "attachment_read", json!({
        "project_id":PROJECT,"attachment_id":attachment,"representation":"original","object_version":original["object_version"],
        "offset":0,"length":8,
    }))).await;
    assert_eq!(
        read["result"]["isError"], false,
        "{}",
        read["result"]["structuredContent"]["error"]["code"]
    );
    let read = &read["result"]["structuredContent"];
    assert_eq!(read["command_outcome"], "succeeded");
    let lease = &read["data"];
    assert_eq!(lease["representation"], "original");
    assert_eq!(lease["object_version"], original["object_version"]);
    let fetched = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(fetched.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(fetched.bytes().await.unwrap().as_ref(), b"retained");

    let released = mcp
        .exchange(call(
            3,
            "attachment_read_release",
            json!({
                "project_id":PROJECT,"read_hold_id":lease["read_hold_id"],
            }),
        ))
        .await;
    assert_eq!(
        released["result"]["isError"], false,
        "{}",
        released["result"]["structuredContent"]["error"]["code"]
    );
    assert!(
        !send(server.transfer(Method::GET, &lease["transfer"]))
            .await
            .status()
            .is_success()
    );
}

async fn check_attachment_bytes(
    server: &Assembly,
    args: &Value,
    representation: &str,
    object: &Value,
    bytes: &[u8],
) {
    let response = server
        .owner_command("attachment_read", Some(PROJECT), args)
        .await;
    let (_, result) = response_json(response, StatusCode::OK).await;
    let lease = &result["data"];
    assert_eq!(lease["representation"], representation);
    assert_eq!(lease["object_id"], object["object_id"]);
    assert_eq!(lease["object_version"], object["object_version"]);
    assert_eq!(lease["sha256"], Digest::hash(bytes).to_string());
    let fetched = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(fetched.bytes().await.unwrap().as_ref(), bytes);
    let release = server
        .owner_command(
            "attachment_read_release",
            Some(PROJECT),
            &json!({"read_hold_id":lease["read_hold_id"]}),
        )
        .await;
    assert_eq!(release.status(), StatusCode::OK);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled transfer upload, import and recovery workers"
)]
async fn staged_project_bytes_import_and_replay_with_inert_history() {
    let mut server = Assembly::start().await;
    seed_project(&server).await;
    let args = preview_staged_import(&server).await;
    let admitted = server.mint(&server.db.owner).await;
    let envelope = server
        .owner_headers("import_commit", Some(PROJECT), &args, &admitted)
        .await;
    let call = |server: &Assembly, envelope: &checklist_domain::identity::Envelope| {
        let owner = &server.db.owner;
        sign(
            server.command("import_commit", Some(PROJECT), &args, owner, &admitted),
            owner,
            envelope,
            &server.db.owner_key,
        )
    };
    // Block only the structural apply. The actual HTTP admission can still
    // commit, and no import rows can be written by the old process.
    let mut structural = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut structural, PROJECT)
        .await
        .unwrap();
    let (_, accepted) =
        response_json(send(call(&server, &envelope)).await, StatusCode::ACCEPTED).await;
    let operation = accepted["operation_id"].as_str().unwrap();
    server.stop_http();
    structural.rollback().await.unwrap();
    server.restart_http_in_place().await;
    let owner = &server.db.owner;
    let interrupted = server
        .wait_operation(owner, operation, Some(PROJECT), "0")
        .await;
    assert_eq!(interrupted["operation_id"], operation);
    assert_eq!(interrupted["command_id"], accepted["command_id"]);
    assert_eq!(interrupted["error"]["code"], "OPERATION_INTERRUPTED");
    let renewed = server
        .owner_headers("import_commit", Some(PROJECT), &args, &admitted)
        .await;
    let retry = send(call(&server, &renewed)).await;
    let (_, pending) = response_json(retry, StatusCode::ACCEPTED).await;
    assert_eq!(pending["operation_id"], operation);
    let first = server
        .wait_operation(owner, operation, Some(PROJECT), "10")
        .await;
    assert_eq!(first["wait"]["finished"], true);
    assert_eq!(first["command_id"], accepted["command_id"]);
    assert!(first["error"].is_null(), "{}", first["error"]["code"]);
    let replay =
        operation_result(&server, send(call(&server, &renewed)).await, Some(PROJECT)).await;
    assert_eq!(first["data"]["receipt_id"], replay["data"]["receipt_id"]);
    let receipt = first["data"]["receipt_id"]
        .as_str()
        .expect("exact scoped import receipt");
    let read = "/v1/queries/import_receipt_get";
    let (_, imported) = json_response(
        server.get_query(
            read,
            owner,
            &[("project_id", PROJECT), ("receipt_id", receipt)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(imported["data"]["state"], "committed");
    let foreign = send(server.get_query(
        read,
        owner,
        &[("project_id", OTHER_PROJECT), ("receipt_id", receipt)],
    ))
    .await;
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
    let exported = operation_result(&server, exported, Some(PROJECT)).await;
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
    let rollback = server
        .owner_command(
            "import_rollback",
            Some(PROJECT),
            &json!({
                "receipt_id":receipt,"expected_revision":imported["data"]["revision"],
            }),
        )
        .await;
    let rollback = operation_result(&server, rollback, Some(PROJECT)).await;
    assert_eq!(rollback["data"]["preserved_managed_bytes"], true);
    let (_, rolled_back) = json_response(
        server.get_query(
            read,
            owner,
            &[("project_id", PROJECT), ("receipt_id", receipt)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(rolled_back["data"]["state"], "rolled_back");
    assert_eq!(rolled_back["data"]["revision"], 2);
    let (status, denied) = server
        .terminal(
            owner,
            Some(PROJECT),
            server
                .owner_command("import_commit", Some(PROJECT), &args)
                .await,
        )
        .await;
    assert!(!status.is_success());
    assert_eq!(denied["error"]["code"], "IMPORT_SOURCE_CONFLICT");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled import and permanent purge"
)]
async fn import_later_work_blocks_rollback_and_purge_retires_history() {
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

    let revision: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let trashed = owner_storage_action(
        &server,
        "task_archive",
        json!({"task_id":ticket,"expected_revision":revision,"action":"trash"}),
    )
    .await;
    let revision = &trashed["revision"];
    let preview = owner_storage_action(
        &server,
        "task_purge_preview",
        json!({"task_id":ticket,"expected_revision":revision}),
    )
    .await;
    assert_eq!(preview["can_purge"], true);
    owner_storage_action(
        &server,
        "task_purge",
        json!({"task_id":ticket,"expected_revision":revision,"preview_digest":preview["digest"]}),
    )
    .await;

    let (_, retired) = json_response(
        server.get_query(
            "/v1/queries/import_receipt_get",
            &server.db.owner,
            &[("project_id", PROJECT), ("receipt_id", receipt)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(retired["data"]["state"], "committed");
    assert_eq!(retired["data"]["history_state"], "retired");
    assert_eq!(retired["data"]["records"], json!([]));
    assert!(retired["data"].get("created_ids").is_none());
    let exported = owner_storage_action(&server, "export_project", json!({})).await;
    assert!(
        exported["import_record"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    let replay = owner_storage_action(&server, "import_commit", args).await;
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
    let input = include_bytes!("../../fixtures/3Hc/project.json");
    let baseline: Value = crate::assembly::reference::fixture(
        "3Hc",
        include_str!("../../fixtures/3Hc/scenarios.json"),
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

async fn owner_storage_action(server: &Assembly, method: &str, args: Value) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), &args).await;
    operation_result(server, reply, Some(PROJECT)).await["data"].clone()
}

pub(super) async fn upload(
    server: &Assembly,
    ticket: Option<&str>,
    name: &str,
    kind: &str,
    bytes: &[u8],
) -> Value {
    let args = json!({
        "task_id":ticket,"kind":kind,"name":name,
        "size":bytes.len(),"sha256":Digest::hash(bytes),
    });
    publish_upload(server, args, bytes).await
}

async fn publish_upload(server: &Assembly, args: Value, bytes: &[u8]) -> Value {
    let reserve = signed_at(
        server,
        "upload_reserve",
        &format!("/v1/projects/{PROJECT}/uploads"),
        &args,
        args.clone(),
    )
    .await;
    let (headers, reserve) = response_json(reserve, StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let reserved = &reserve["data"];
    let upload = reserved["upload_id"].as_str().expect("staged upload ID");
    let transfer = &reserved["transfer"];
    let put = send(app_transfer(server.transfer(Method::PUT, transfer)).body(bytes.to_vec())).await;
    assert_eq!(
        put.status(),
        StatusCode::OK,
        "app-shaped Garage staging PUT"
    );
    assert_eq!(put.headers()[header::CACHE_CONTROL], "no-store");
    let _ = crate::assembly::response_bytes(put).await;
    let upload_id = uuid::Uuid::parse_str(upload).expect("staged upload UUID");
    // The success response can reach the client before the edge records the
    // end of both hops. Publication must follow that durable transfer boundary.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ended: bool = sqlx::query_scalar(
                "SELECT count(*)=1 AND COALESCE(bool_and(a.finished_at IS NOT NULL),false)
                 FROM checklist.transfer_grants g JOIN checklist.transfer_admissions a ON a.grant_id=g.id
                 WHERE g.upload_id=$1 AND g.method='PUT'",
            )
            .bind(upload_id)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the staged PUT reached its durable transfer end");
    let commit = signed_at(
        server,
        "upload_commit",
        &format!("/v1/projects/{PROJECT}/uploads/{upload}/commit"),
        &json!({"upload_id":upload}),
        json!({}),
    )
    .await;
    let result = operation_result(server, commit, Some(PROJECT)).await;
    assert_eq!(result["data"]["state"], "published");
    assert_eq!(result["data"]["upload_id"], upload);
    assert_eq!(result["data"]["object_id"], reserved["object_id"]);
    assert!(result["data"].get("transfer").is_none());
    result["data"].clone()
}

fn app_transfer(request: RequestBuilder) -> RequestBuilder {
    request
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::ACCEPT, "*/*")
        .header(header::ACCEPT_LANGUAGE, "en-CA,en;q=0.9")
        .header(header::USER_AGENT, "ChecklistApp/fixture")
        .header(header::CONNECTION, "keep-alive")
}

async fn signed_at(
    server: &Assembly,
    method: &str,
    path: &str,
    logical: &Value,
    body: Value,
) -> Response {
    let owner = &server.db.owner;
    let admission = server.mint(owner).await;
    let envelope = server
        .owner_headers(method, Some(PROJECT), logical, &admission)
        .await;
    let request = server
        .request(Method::POST, path)
        .bearer_auth(&owner.access_token)
        .header("Checklist-Command-Id", admission.id.to_string())
        .header("Checklist-Command-Admission", &admission.proof)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    send(sign(request, owner, &envelope, &server.db.owner_key)).await
}

async fn operation_result(server: &Assembly, reply: Response, project: Option<&str>) -> Value {
    let status = reply.status();
    let path = reply.url().path().to_owned();
    let (_, body) = response_json(reply, status).await;
    assert!(
        matches!(status, StatusCode::OK | StatusCode::ACCEPTED),
        "{path}: command returned {status} {}",
        body["error"]["code"].as_str().unwrap_or("no-code")
    );
    if status == StatusCode::OK {
        return body;
    }
    let operation = body["operation_id"]
        .as_str()
        .expect("accepted operation ID");
    let id = body["command_id"].as_str().expect("accepted command ID");
    let owner = &server.db.owner;
    let result = server.wait_operation(owner, operation, project, "20").await;
    assert_eq!(
        result["wait"]["finished"], true,
        "operation did not finish before the wait deadline"
    );
    assert!(
        result["error"].is_null(),
        "operation returned a domain error: {}",
        result["error"]["code"].as_str().unwrap_or("no-code")
    );
    let (_, receipt) = json_response(
        server.get(&format!("/v1/commands/{id}"), owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(receipt["command_id"], id);
    assert!(
        receipt["error"].is_null(),
        "command receipt carries a failure"
    );
    receipt
}

struct PrivateWorker(Child);

impl PrivateWorker {
    fn ensure_running(&mut self) {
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

async fn private_worker(server: &Assembly) -> (PrivateWorker, PathBuf) {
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

pub(super) async fn private_worker_command(
    server: &Assembly,
    descriptor: bool,
) -> (Command, PathBuf) {
    let scratch = PathBuf::from(env::var_os("CHECKLIST_3I_SCRATCH").unwrap())
        .join(format!("storage-worker-{}", uuid::Uuid::new_v4()));
    let recovery = scratch.join("recovery");
    fs::DirBuilder::new().mode(0o700).create(&scratch).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&recovery).unwrap();
    let tools = PathBuf::from(env::var_os("CHECKLIST_4B_PG_TOOLS").unwrap());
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
    let address: std::net::SocketAddr =
        env::var("CHECKLIST_TEST_S3_ADDR").unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    let identity = server.db.store.identity();
    let age_key = scratch.join("age-fixture");
    backup_identity::write(&age_key);
    let binary = env::var_os("CHECKLIST_3I_SERVER").unwrap();
    let mut worker = if descriptor {
        let mut shell = Command::new("/bin/sh");
        shell
            .args([
                "-c",
                "exec 3<\"$1\"; shift; exec \"$@\"",
                "recovery-fixture",
            ])
            .arg(&recovery)
            .arg(binary)
            .arg("--private-backup-worker-btrfs-fd");
        shell
    } else {
        let mut direct = Command::new(binary);
        direct.arg("--private-backup-worker");
        direct
    };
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
        )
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

fn write_private(path: &std::path::Path, bytes: &[u8]) {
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

async fn captured_backup(server: &Assembly) -> Value {
    let reply = server
        .owner_command(
            "backup_create",
            None,
            &json!({"reason":"storage integration fixture"}),
        )
        .await;
    assert_eq!(reply.status(), StatusCode::ACCEPTED);
    operation_result(server, reply, None).await["data"].clone()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the private recovery process"
)]
async fn signed_managed_restore_reaches_original_receipt_and_fences_a_separate_copy() {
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

    let preview = server
        .owner_command("restore_preview", None, &json!({"backup_id":backup_id}))
        .await;
    assert_eq!(preview.status(), StatusCode::ACCEPTED);
    let preview = operation_result(&server, preview, None).await;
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
    let created = operation_result(&server, create, None).await;
    let receipt = &created["data"];
    assert_eq!(receipt["status"], "complete");
    assert_eq!(receipt["dispatch"], "quarantined");
    assert_eq!(receipt["existing_store_preserved"], true);
    assert_eq!(receipt["manifest_sha256"], backup["manifest_sha256"]);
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
    .bind(&ticket)
    .fetch_one(&isolated)
    .await
    .unwrap();
    assert_eq!(title, "Original restore title");
    assert_eq!((active_issuers, pending), (0, 0));
    isolated.close().await;
    let active: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.storage_holds WHERE kind='restore_backup' AND state='active'")
        .fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(active, 0);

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

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the private operator and portable transfer edge"
)]
async fn operator_registers_captured_projection_for_signed_exact_part_transfer() {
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
    let reply = signed_at(&server, "backup_export", &path, &args, command_body).await;
    let published = operation_result(&server, reply, Some(PROJECT)).await;
    let export = &published["data"];
    assert_eq!(export["part_count"], 1);
    let manifest_id = export["manifest_id"].as_str().unwrap();
    let transfer = |part: &str| {
        format!(
            "/v1/projects/{PROJECT}/exports/{}/parts/{part}",
            export["export_id"].as_str().unwrap()
        )
    };
    let (_, manifest) = json_response(
        server.get_query(
            &transfer(manifest_id),
            &server.db.owner,
            &[(
                "manifest_sha256",
                export["manifest_sha256"].as_str().unwrap(),
            )],
        ),
        StatusCode::OK,
    )
    .await;
    let manifest = read_portable_part(&server, &manifest["data"]).await;
    let part_id = manifest["parts"][0]["id"].as_str().unwrap();
    let (_, part) = json_response(
        server.get_query(
            &transfer(part_id),
            &server.db.owner,
            &[(
                "manifest_sha256",
                export["manifest_sha256"].as_str().unwrap(),
            )],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(read_portable_part(&server, &part["data"]).await, expected);
}

async fn read_portable_part(server: &Assembly, lease: &Value) -> Value {
    let response = send(app_transfer(server.transfer(Method::GET, lease))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let content = response_bytes(response).await;
    assert_eq!(lease["size"], content.len());
    assert_eq!(lease["sha256"], Digest::hash(&content).to_string());
    serde_json::from_slice(&content).unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the recovery process and the gate runner's marker tmpfs"
)]
async fn recovery_descriptor_publishes_ready_only_after_lock_verification() {
    use std::path::Path;

    let server = Assembly::start().await;
    let marker = Path::new("/run/checklist-recovery/ready");
    assert!(!marker.exists(), "fresh service-gate tmpfs");
    let mut lock = server.db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(0x434c_3349_4230_i64)
        .execute(&mut *lock)
        .await
        .unwrap();
    let (mut refused, _) = private_worker_command(&server, true).await;
    let mut refused = PrivateWorker(refused.stderr(Stdio::piped()).spawn().unwrap());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(status) = refused.0.try_wait().unwrap() {
                assert!(!status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker refuses a held advisory lock");
    use std::io::Read;
    let mut error = String::new();
    refused
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("another private backup worker holds the lane"));
    assert!(!marker.exists());
    lock.rollback().await.unwrap();

    let (mut worker, _) = private_worker_command(&server, true).await;
    let mut worker = PrivateWorker(worker.spawn().unwrap());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            worker.ensure_running();
            if marker.exists() {
                assert_eq!(fs::read(marker).unwrap(), b"ready\n");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("descriptor worker verifies authority and publishes readiness");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed backup commands, the private worker and PostgreSQL 19 tools"
)]
async fn signed_keep_count_prunes_the_old_verified_generation_only() {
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
    let mut generations = Vec::new();
    for reason in ["first synthetic backup", "second synthetic backup"] {
        let reply = server
            .owner_command("backup_create", None, &json!({"reason":reason}))
            .await;
        assert_eq!(reply.status(), StatusCode::ACCEPTED);
        worker.ensure_running();
        let receipt = operation_result(&server, reply, None).await;
        let id = receipt["data"]["backup_id"]
            .as_str()
            .expect("verified backup ID");
        generations.push(id.to_owned());
        assert!(root.join("system/backups").join(id).is_dir());
    }
    verify_isolated_dump(&server, &root, &generations[1], &ticket, &managed).await;
    let changed = server
        .owner_command(
            "backup_retention_set",
            None,
            &json!({"backup_keep_count":1}),
        )
        .await;
    operation_result(&server, changed, None).await;
    let deadline = Duration::from_secs(25);
    tokio::time::timeout(deadline, async {
        loop {
            worker.ensure_running();
            let state: String =
                sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
                    .bind(&generations[0])
                    .fetch_one(&server.db.pool)
                    .await
                    .unwrap();
            if state == "retired" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("automatic count retirement finished");
    let newest: String =
        sqlx::query_scalar("SELECT state FROM checklist.backup_generations WHERE id=$1")
            .bind(&generations[1])
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(newest, "complete");
    assert!(!root.join("system/backups").join(&generations[0]).exists());
    assert!(root.join("system/backups").join(&generations[1]).is_dir());
    let retired = server
        .owner_command(
            "restore_preview",
            None,
            &json!({
                "backup_id":generations[0],
            }),
        )
        .await;
    let (status, refused) = server.terminal(&server.db.owner, None, retired).await;
    assert!(!status.is_success());
    assert_eq!(refused["error"]["code"], "BACKUP_INCOMPLETE");
}

async fn verify_isolated_dump(
    server: &Assembly,
    root: &std::path::Path,
    backup: &str,
    ticket: &str,
    managed: &Value,
) {
    let generation = uuid::Uuid::parse_str(backup).expect("published backup UUID");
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

    let managed_id = uuid::Uuid::parse_str(managed["object_id"].as_str().unwrap()).unwrap();
    let managed_key = format!("{generation_path}/managed/{managed_id}");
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
    let isolated = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn.as_str())
        .await
        .unwrap();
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

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled owner reauthentication"
)]
async fn signed_owner_reauth_replaces_family_and_refuses_replay() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let load = server
        .request(Method::POST, "/v1/auth/owner/reauth/challenge")
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"issuer_id":owner.issuer_id}).to_string());
    let (headers, challenge) = json_response(load, StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).expect("exact reauth challenge");
    envelope.command_id = uuid::Uuid::new_v4();
    let finish = |key: &crate::identity_fixture::Key| {
        server
            .request(Method::POST, "/v1/auth/owner/reauth/finish")
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"issuer_id":owner.issuer_id,"challenge_id":envelope.challenge_id,
                "command_id":envelope.command_id,"signature":key.wire_signature(&envelope)})
                .to_string(),
            )
    };
    let invalid = send(finish(&crate::identity_fixture::Key::new())).await;
    assert!(matches!(
        invalid.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let (_, current) = json_response(finish(&server.db.owner_key), StatusCode::OK).await;
    assert_eq!(current["data"]["issuer_id"], owner.issuer_id);
    assert_eq!(
        current["data"]["issuer_generation"],
        owner.issuer_generation
    );
    let renewed = current["data"]["access_token"]
        .as_str()
        .expect("renewed owner access");
    let read = "/v1/workspace/bootstrap";
    assert!(matches!(
        send(server.get(read, owner)).await.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    json_response(
        server.request(Method::GET, read).bearer_auth(renewed),
        StatusCode::OK,
    )
    .await;
    let replay = send(finish(&server.db.owner_key)).await;
    assert!(
        !replay.status().is_success(),
        "a used reauth challenge was accepted again"
    );
    let refresh = current["data"]["refresh_token"]
        .as_str()
        .expect("renewed refresh token");
    let (_, challenge) = json_response(
        server
            .request(Method::POST, "/v1/auth/token/challenge")
            .bearer_auth(refresh),
        StatusCode::OK,
    )
    .await;
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let refresh_request = || {
        server
            .request(Method::POST, "/v1/auth/token/refresh")
            .bearer_auth(refresh)
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"challenge_id":envelope.challenge_id,"command_id":envelope.command_id,
            "signature":server.db.owner_key.wire_signature(&envelope)})
                .to_string(),
            )
    };
    let (_, renewed) = json_response(refresh_request(), StatusCode::OK).await;
    assert_eq!(renewed["data"]["issuer_id"], owner.issuer_id);
    let issued = renewed["data"]["access_token"]
        .as_str()
        .expect("rotated owner access");
    json_response(
        server.request(Method::GET, read).bearer_auth(issued),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        send(refresh_request()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(
        matches!(
            send(server.request(Method::GET, read).bearer_auth(issued))
                .await
                .status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "refresh replay must fence the rotated family"
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed clear schedules and assembled cleanup dispatch"
)]
async fn clear_schedule_pages_stay_frozen_and_signed_apply_rechecks_current_state() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Frozen clear schedule").await;
    let first = upload(
        &server,
        Some(&ticket),
        "first.txt",
        "attachment",
        b"exact one",
    )
    .await;
    let second = upload(
        &server,
        Some(&ticket),
        "second.txt",
        "attachment",
        b"exact two",
    )
    .await;
    let objects: Vec<uuid::Uuid> = [
        first["object_id"].as_str().unwrap(),
        second["object_id"].as_str().unwrap(),
    ]
    .into_iter()
    .map(|id| uuid::Uuid::parse_str(id).unwrap())
    .collect();
    // Model an aged historical import without falsifying a backup or read lease.
    sqlx::query(
        "UPDATE checklist.objects SET retain_until=statement_timestamp()-interval '1 day'
        WHERE project_id=$1 AND id=ANY($2)",
    )
    .bind(PROJECT)
    .bind(&objects)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let owner = &server.db.owner;
    let route = format!("/v1/projects/{PROJECT}/objects/clear-schedule");
    let (_, first_page) = json_response(
        server.get_query(
            &route,
            owner,
            &[("ticket_id", ticket.as_str()), ("limit", "1")],
        ),
        StatusCode::OK,
    )
    .await;
    let page = &first_page["data"];
    assert_eq!(page["item_count"], 2);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    let cursor = page["next_cursor"]
        .as_str()
        .expect("scoped schedule continuation");
    let old_policy = page["items"][0]["policy_revision"].clone();
    let policy = server
        .owner_command(
            "project_settings_save",
            Some(PROJECT),
            &json!({
                "expected_revision":1,"policy":{"agent_rule_changes":"allowed"},
            }),
        )
        .await;
    assert_eq!(policy.status(), StatusCode::OK);
    let (_, second_page) = json_response(
        server.get_query(&route, owner, &[("cursor", cursor), ("limit", "1")]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second_page["data"]["digest"], page["digest"]);
    assert_eq!(
        second_page["data"]["items"][0]["policy_revision"],
        old_policy
    );
    assert_eq!(second_page["data"]["has_more"], false);
    assert_ne!(
        page["items"][0]["id"],
        second_page["data"]["items"][0]["id"]
    );
    let foreign = send(server.get_query(
        &format!("/v1/projects/{OTHER_PROJECT}/objects/clear-schedule"),
        owner,
        &[("cursor", cursor)],
    ))
    .await;
    assert!(!foreign.status().is_success());

    let id = page["id"].as_str().expect("immutable clear schedule ID");
    let digest = page["digest"]
        .as_str()
        .expect("exact clear schedule digest");
    let path = format!("{route}/{id}/apply");
    let method = "clear_schedule_apply";
    let tampered = "0".repeat(64);
    let wrong = signed_at(
        &server,
        method,
        &path,
        &json!({"schedule_id":id,"digest":tampered}),
        json!({"digest":tampered}),
    )
    .await;
    assert!(!wrong.status().is_success());
    let exact = signed_at(
        &server,
        method,
        &path,
        &json!({"schedule_id":id,"digest":digest}),
        json!({"digest":digest}),
    )
    .await;
    let (_, receipt) = response_json(exact, StatusCode::OK).await;
    let job = receipt["data"]["job_id"]
        .as_str()
        .expect("admitted clear schedule job");
    let result = format!("{route}/results/{job}");
    let (mut worker, _) = private_worker(&server).await;
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            worker.ensure_running();
            let (_, result) = json_response(server.get(&result, owner), StatusCode::OK).await;
            if result["data"]["processed_count"] == 2 {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("assembled clear worker processed the exact scope");
    assert_eq!(result["data"]["removed_bytes"], 0);
    assert!(
        result["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] != "cleared")
    );
}
