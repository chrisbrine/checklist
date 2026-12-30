pub(crate) use checklist_difftest_support::identity as identity_fixture;

use checklist_domain::identity::Permission;
use checklist_store_media_decisions::Method;
use checklist_store_runtime::media_decisions::MediaDecisions;
use identity_fixture::{
    Fixture, Key, PROJECT, RECOVERY_TEST_KEY, machine_approval, native_binding,
};
use serde_json::{Value, json};
use sqlx::PgPool;

#[checklist_test_pg::pg_test]
async fn worker_catalog_publishes_exact_items_without_owner_selection() {
    let fixture = Fixture::new().await;
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0]
        .capabilities
        .insert("media_round_publish".into());
    let machine = fixture
        .enroll_approved_machine("media-catalog", &key, approval)
        .await;
    let mut binding = native_binding();
    binding.capabilities.insert("media_round_publish".into());
    let worker = fixture.agent(&key, &machine, &binding).await;
    let reply = catalog(&fixture, &worker.access_token).await;
    let tools = reply["result"]["tools"].as_array().expect("worker tools");
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "media_publication_preview")
    );
    let publish = tools
        .iter()
        .find(|tool| tool["name"] == "media_round_publish")
        .expect("enrolled worker publication tool");
    let schema = &publish["inputSchema"];
    assert!(schema["properties"].get("selection").is_none());
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("items"))
    );
}

async fn catalog(fixture: &Fixture, access: &str) -> Value {
    let origin = checklist_domain::identity::Origin::parse("https://identity.example").unwrap();
    let registry = fixture.registry(origin);
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(
        checklist_api::base::limits::TRANSIENT_BYTES,
    ));
    let router = registry
        .protect_mcp(registry.routers().mcp)
        .layer(axum::Extension(permits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let protocol = checklist_client::commands::mcp::PROTOCOL;
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{
        "io.modelcontextprotocol/protocolVersion":protocol,
        "io.modelcontextprotocol/clientInfo":{"name":"media fixture","version":"1"},
        "io.modelcontextprotocol/clientCapabilities":{}
    }}});
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(endpoint)
        .header("mcp-protocol-version", protocol)
        .header("mcp-method", "tools/list")
        .header("accept", "application/json, text/event-stream")
        .timeout(std::time::Duration::from_secs(10))
        .bearer_auth(access)
        .body(request.to_string())
        .header("content-type", "application/json")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let reply: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    server.abort();
    reply
}

const CONTRACT: &str = include_str!("../../../../../contracts/media-round-deletion.schema.json");

#[checklist_test_pg::pg_test]
async fn completed_deletion_pages_more_than_two_hundred_file_outcomes() {
    let fixture = Fixture::new().await;
    let round_id = "round-paging";
    seed_receipt(&fixture.pool, round_id).await;
    let service = MediaDecisions::new(
        fixture.store.clone(),
        fixture.service.clone(),
        RECOVERY_TEST_KEY,
        1,
    );
    let access = &fixture.owner.access_token;
    let mut args = json!({"round_id":round_id,"limit":200});
    let first = service
        .read(access, Method::DeletionGet, PROJECT, &args)
        .await
        .unwrap();
    assert_eq!(first["has_more"], true);
    assert_eq!(first["files"].as_array().unwrap().len(), 200);
    assert_eq!(first["files"][199]["representation"], "fixture-199");
    args["cursor"] = first["next_cursor"].clone();
    let last = service
        .read(access, Method::DeletionGet, PROJECT, &args)
        .await
        .unwrap();
    assert_eq!(last["has_more"], false);
    assert!(last.get("next_cursor").is_none());
    assert_eq!(last["files"].as_array().unwrap().len(), 5);
    assert_eq!(last["files"][0]["representation"], "fixture-200");
    let contract: Value = serde_json::from_str(CONTRACT).unwrap();
    let validator =
        jsonschema::draft202012::new(&json!({"$defs":contract["$defs"],"$ref":"#/$defs/summary"}))
            .unwrap();
    for page in [first, last] {
        validator.validate(&page).unwrap();
    }
}

async fn seed_receipt(pool: &PgPool, round: &str) {
    let summary = json!({
        "deleted":true,"project_id":PROJECT,"round_id":round,"actor":"fixture",
        "actor_kind":"owner","reason":"Paging fixture","counts":{"media_round":1},
        "byte_deletion_receipt_id":"paging-receipt",
    });
    sqlx::query(
        "WITH round AS (
            INSERT INTO checklist.media_records(id,project_id,revision,family,state,details)
            VALUES ($2,$1,1,'media_round','tombstone','{}')
            RETURNING id
         ), receipt AS (
            INSERT INTO checklist.storage_jobs
                (id,project_id,media_round_id,cause,revision,kind,state,item_count,details)
            SELECT 'paging-receipt',$1,round.id,'media_round_delete',1,'archive_cleanup','completed',205,$3 FROM round
            RETURNING id
         ) INSERT INTO checklist.storage_job_items(job_id,section,ordinal,descriptor)
         SELECT receipt.id,'files',i,jsonb_build_object('representation','fixture-' || i::text)
         FROM receipt CROSS JOIN generate_series(0,204) i",
    )
    .bind(PROJECT)
    .bind(round)
    .bind(summary)
    .execute(pool)
    .await
    .unwrap();
}
