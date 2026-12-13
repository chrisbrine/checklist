#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "catalog/attachment_fixture.rs"]
mod attachment_fixture;
#[path = "catalog/communication.rs"]
mod communication;
#[path = "catalog/exceptions.rs"]
mod exceptions;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;
#[path = "catalog/project_wire.rs"]
mod project_wire;
#[path = "catalog/stdio.rs"]
mod stdio;
#[path = "catalog/storage.rs"]
mod storage;
#[path = "catalog/support.rs"]
mod support;

use assembly::{Assembly, binding, json_response, send};
use attachment_fixture::{EVIDENCE_TOOLS, evidence_caller};
use checklist_client::commands::mcp::{Mcp, PROTOCOL};
use checklist_store_identity::Credentials;
use identity_fixture::{Key, OTHER_PROJECT, PROJECT, machine_approval};
use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use support::{
    append_tools, assert_assembled_refusal, catalog_ticket, catalog_tool, direct_catalog,
    list_params, metadata_tool, modern, rpc,
};

const PRIVATE_HOOKS: &[&str] = &["codex_hook_confirm", "codex_hook_pickup"];
const OWNER_ONLY: &[&str] = &[
    "human_request_answer",
    "checklist_orchestrator_set",
    "backup_retention_set",
    "restore_preview",
    "restore_create",
    "clear_file",
    "clear_schedule_apply",
    "media_publication_preview",
    "task_purge_preview",
    "task_purge",
    "export_project",
];
const CAPS: &[&str] = &[
    "settings_read",
    "project_list",
    "task_context",
    "message_send",
    "message_mentions_prepare",
    "attachment_read",
    "attachment_read_release",
    "session_inbox",
    "message_delivery_list",
    "work_claim",
    "work_submit",
    "codex_thread_start",
    "session_attach_task",
    "review_record",
    "review_context",
    "triage_orchestrate",
    "history_list",
    "work_health_get",
];

include!("catalog/deployment.rs");
include!("catalog/scope.rs");
#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled signed command path"
)]
async fn invalid_owner_proof_is_forbidden_without_a_command_receipt() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let wrong_signer = Key::new();
    for (method, args) in [
        (
            "project_edit",
            json!({"expected_revision":1,"name":"Synthetic project edit"}),
        ),
        (
            "task_purge_preview",
            json!({"task_id":"synthetic-task","expected_revision":1}),
        ),
    ] {
        let issued = server.mint(owner).await;
        let envelope = server
            .owner_headers(method, Some(PROJECT), &args, &issued)
            .await;
        let request = assembly::sign(
            server.command(method, Some(PROJECT), &args, owner, &issued),
            owner,
            &envelope,
            &wrong_signer,
        );
        let (_, error) = json_response(request, StatusCode::FORBIDDEN).await;
        assert_eq!(error["error"]["code"], "OWNER_PROOF_REFUSED", "{method}");
        assert!(error.get("command_id").is_none());
        assert!(error.get("command_outcome").is_none());
        let present: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1)")
                .bind(issued.id.to_string())
                .fetch_one(&server.db.pool)
                .await
                .unwrap();
        assert!(!present, "{method}");
    }
}

include!("catalog/receipt_recovery.rs");

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled MCP command admission"
)]
async fn mcp_command_metadata_supplies_the_id_and_refuses_argument_disagreement() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "metadata-command", CAPS))
        .await;
    let recipient = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "metadata-recipient", CAPS),
        )
        .await;
    let admitted = server.mint(&worker).await;
    let disputed = server.mint(&worker).await;
    let conflicting_metadata = uuid::Uuid::new_v4();
    let call = |id, proof, arguments| {
        metadata_message(&server, &worker.access_token, id, proof, arguments)
    };
    let args = json!({"project_id":PROJECT,"body":"Synthetic metadata note",
        "recipient":{"kind":"session","session_id":recipient.issuer_id}});
    let refused = json_response(call(disputed.id, None, args.clone()), StatusCode::OK)
        .await
        .1;
    let refusal = &refused["result"]["structuredContent"];
    assert_eq!(refusal["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    assert_eq!(refusal["command_id"], json!(disputed.id));
    assert_eq!(refusal["command_outcome"], "unknown");
    let first = json_response(
        call(admitted.id, Some(&admitted.proof), args.clone()),
        StatusCode::OK,
    )
    .await
    .1;
    assert_eq!(
        first["result"]["structuredContent"]["command_id"],
        admitted.id.to_string()
    );
    assert_eq!(
        first["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    let replay = json_response(call(admitted.id, None, args.clone()), StatusCode::OK)
        .await
        .1;
    assert_eq!(replay["result"], first["result"]);
    let mut conflict = args;
    conflict["command_id"] = json!(disputed.id);
    let reply = json_response(
        call(conflicting_metadata, Some(&disputed.proof), conflict),
        StatusCode::OK,
    )
    .await
    .1;
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "INVALID_INPUT"
    );
    assert_one_metadata_command(&server, [admitted.id, disputed.id, conflicting_metadata]).await;
}

fn metadata_message(
    server: &Assembly,
    access: &str,
    id: uuid::Uuid,
    proof: Option<&str>,
    arguments: Value,
) -> RequestBuilder {
    metadata_tool(server, access, "message_send", id, proof, arguments)
}

async fn assert_one_metadata_command(server: &Assembly, ids: [uuid::Uuid; 3]) {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.commands
        WHERE command_id=ANY($1)",
    )
    .bind(ids.map(|id| id.to_string()).to_vec())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled HTTPS event stream"
)]
async fn quiet_https_event_stream_delivers_two_heartbeats() {
    let server = Assembly::start().await;
    let mut reply = send(
        server
            .get("/v1/events", &server.db.owner)
            .timeout(std::time::Duration::from_secs(45)),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "text/event-stream");

    let mut wire = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(40), async {
        while wire
            .windows(b": heartbeat\n\n".len())
            .filter(|frame| *frame == b": heartbeat\n\n")
            .count()
            < 2
        {
            let bytes = reply
                .chunk()
                .await
                .unwrap()
                .expect("quiet HTTPS stream closed before its heartbeat");
            wire.extend_from_slice(&bytes);
            assert!(wire.len() < 4096, "the quiet stream must stay bounded");
        }
    })
    .await
    .expect("the quiet HTTPS stream must deliver successive heartbeats");
    assert!(wire.starts_with(b"event: ready\n"));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled project reads"
)]
async fn global_project_reads_refuse_unbounded_grant_coverage() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    sqlx::query(
        "WITH added AS (
           INSERT INTO checklist.projects
             (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
              settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
           SELECT 'coverage-' || n,1,'Coverage fixture','ID','owner_only',1,1,1,1,30,1,1,1
           FROM generate_series(1,2048) n RETURNING id
         )
         INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
         SELECT id,$1,1,'[]' FROM added",
    )
    .bind(&owner.issuer_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (_, reply) = json_response(server.get("/v1/projects", owner), StatusCode::CONFLICT).await;
    assert_eq!(reply["error"]["code"], "CONFLICT");
    json_response(
        server.get(&format!("/v1/projects/{PROJECT}/taxonomy"), owner),
        StatusCode::OK,
    )
    .await;
}

include!("catalog/transport.rs");
#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled broker challenge and enroll routes"
)]
async fn broker_challenge_rejects_copied_binding_without_key() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let binding = binding("worker", "copied-binding", CAPS);
    let (_, challenge) = json_response(
        server
            .request(Method::POST, "/v1/auth/agents/challenge")
            .bearer_auth(&machine.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_string(&binding).unwrap()),
        StatusCode::OK,
    )
    .await;
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let denied = send(server.agent_finish(&machine, &Key::new(), &binding, &envelope)).await;
    assert!(matches!(
        denied.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let admitted = server.enroll(&machine, &key, &binding).await;
    json_response(
        server.get(&format!("/v1/projects/{PROJECT}/settings"), &admitted),
        StatusCode::OK,
    )
    .await;
}

fn legacy(server: &Assembly, bearer: &str, body: &Value) -> RequestBuilder {
    server
        .request(Method::POST, "/mcp")
        .bearer_auth(bearer)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .body(body.to_string())
}

async fn modern_catalog(mcp: &mut Mcp) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::new();
    let mut cursor = Value::Null;
    for _ in 0..16 {
        let out = mcp
            .exchange(rpc(1, "tools/list", list_params(&cursor)))
            .await;
        let next = append_tools(&mut items, &out);
        if next.is_null() {
            return items;
        }
        assert_ne!(next, cursor, "catalog cursor made no progress");
        cursor = next;
    }
    panic!("modern catalog exceeds 16 pages");
}

include!("catalog/comparison.rs");

#[test]
fn catalog_pages_preserve_case_sensitive_names_and_complete_tool_schema() {
    let schema = json!({"name":"message_send","inputSchema":{"type":"object",
        "additionalProperties":false},"annotations":{"readOnlyHint":false}});
    let first = json!({"jsonrpc":"2.0","result":{"tools":[schema],"nextCursor":"page-2"}});
    let last = json!({"jsonrpc":"2.0","result":{"tools":[{"name":"Message_Send"}]}});
    let mut entries = BTreeMap::new();
    assert_eq!(append_tools(&mut entries, &first), "page-2");
    assert!(append_tools(&mut entries, &last).is_null());
    assert_eq!(entries["message_send"], schema);
    assert_eq!(entries.len(), 2);
}
