use super::{OBJECT, app_transfer, publish_upload, queued_ticket, seed_project, upload};
use crate::{
    assembly::{Assembly, binding, json_response, response_json, send},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::Digest;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

pub(super) async fn published_object_serves_the_exact_paired_range_then_releases_hold() {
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

    check_exact_paired_range(&server, &fixture, &upload, attachment).await;
}

async fn check_exact_paired_range(
    server: &Assembly,
    fixture: &Value,
    upload: &Value,
    attachment: &str,
) {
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
    check_paired_transfer(server, fixture, grant).await;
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

async fn check_paired_transfer(server: &Assembly, fixture: &Value, grant: &Value) {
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
}

pub(super) async fn attachment_leases_label_the_preview_and_preserve_the_exact_original() {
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

    check_persisted_preview(&server, &ticket, attachment).await;
}

async fn check_persisted_preview(server: &Assembly, ticket: &str, attachment: &str) {
    let preview = upload(server, Some(ticket), "preview.txt", "media", b"preview").await;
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
        server,
        &json!({"attachment_id":attachment,"representation":"preview"}),
        "preview",
        &preview,
        b"preview",
    )
    .await;
}

async fn check_mcp_attachment_lease(server: &Assembly, attachment: &str, original: &Value) {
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
    reject_missing_attachment_versions(&mut mcp, attachment).await;
    check_mcp_original_range(server, &mut mcp, attachment, original).await;
}

async fn reject_missing_attachment_versions(mcp: &mut Mcp, attachment: &str) {
    for version in [json!(0), Value::Null] {
        let denied = mcp.exchange(attachment_call(1, "attachment_read", json!({
            "project_id":PROJECT,"attachment_id":attachment,"representation":"original","object_version":version,
        }))).await;
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["structuredContent"]["error"]["code"],
            "INVALID_INPUT"
        );
    }
}

fn attachment_call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
}

async fn check_mcp_original_range(
    server: &Assembly,
    mcp: &mut Mcp,
    attachment: &str,
    original: &Value,
) {
    let read = mcp.exchange(attachment_call(2, "attachment_read", json!({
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
        .exchange(attachment_call(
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
