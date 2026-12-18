//! Live isolated-server execution of quick start, setup, claim, comment, and bulk membership
//! examples plus refusal guidance checks for CL-662.

use super::{
    examples_bulk::{ExpectRecovery, assert_refusal_recovery, run_bulk_membership_examples},
    harness::{SkillCatalogEnv, TASK_CORE},
};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn run(env: &SkillCatalogEnv) {
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    run_quick_start_examples(env, &mut mcp_a).await;
    run_setup_examples(env, &mut mcp_a).await;
    run_claim_and_checkpoint_examples(env, &mut mcp_a).await;
    run_comment_and_mention_examples(env, &mut mcp_a, &mut mcp_b).await;
    run_bulk_membership_examples(env, &mut mcp_a).await;
}

/// (a) Quick start: `project_resolve`, `service_info`, `my_work`, `task_context` (by key & ID)
/// plus `INVALID_INPUT` on `workspace_path` and `NOT_FOUND` with `details.field` on unknown key.
async fn run_quick_start_examples(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    verify_resolve_and_service_info(env, mcp).await;
    verify_task_context_and_not_found(env, mcp).await;
}

async fn verify_resolve_and_service_info(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    let resolved = env.ok(mcp, "project_resolve", json!({})).await;
    assert_eq!(resolved["state"], "registered", "{resolved}");
    assert_eq!(resolved["project_id"], PROJECT, "{resolved}");

    let bad_ws = env
        .err(
            mcp,
            "project_resolve",
            json!({"workspace_path": "/workspaces/checklist"}),
        )
        .await;
    assert_eq!(bad_ws["error"]["code"], "INVALID_INPUT", "{bad_ws}");
    assert_eq!(
        bad_ws["error"]["details"]["field"], "workspace_path",
        "{bad_ws}"
    );

    let info = env.ok(mcp, "service_info", json!({})).await;
    assert_eq!(
        info["caller"]["session_id"], env.worker_a.issuer_id,
        "{info}"
    );
    let work = env.ok(mcp, "my_work", json!({})).await;
    assert!(work.is_object(), "{work}");
}

async fn verify_task_context_and_not_found(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    let ctx_by_key = env
        .ok(
            mcp,
            "task_context",
            json!({"project_id": PROJECT, "task_id": "P36-1"}),
        )
        .await;
    assert_eq!(ctx_by_key["task"]["id"], TASK_CORE, "{ctx_by_key}");
    assert_eq!(ctx_by_key["next_action"], "claim_work", "{ctx_by_key}");

    let unknown = env
        .err(
            mcp,
            "task_context",
            json!({"project_id": PROJECT, "task_id": "P36-9999"}),
        )
        .await;
    assert_eq!(unknown["error"]["code"], "NOT_FOUND", "{unknown}");
    assert_eq!(unknown["error"]["details"]["field"], "task_id", "{unknown}");
}

/// (b) Setup: `project_create` (no `project_id`/`root_path`/`command_id`) + container folder bind
/// (`project_workspace_bind` backing route) + fresh conversation `project_resolve` -> `registered`,
/// plus `COMMAND_ADMISSION_REQUIRED` when a caller injects a client UUID `command_id` on a new write.
async fn run_setup_examples(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    let new_project = create_project_and_verify_client_uuid_refusal(env, mcp).await;
    bind_folder_and_verify_fresh_resolve(env, &new_project).await;
}

async fn create_project_and_verify_client_uuid_refusal(
    env: &SkillCatalogEnv,
    mcp: &mut Mcp,
) -> String {
    let create_args = json!({
        "name": "Pass 36 Setup Project",
        "key_prefix": "P36S",
        "icon": "folder",
        "accent": "teal"
    });
    let mut bad_args = create_args.clone();
    bad_args["command_id"] = json!(Uuid::new_v4());
    let (status, client_id_err) = env
        .raw_http_mcp(&env.worker_a, "project_create", bad_args, json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{client_id_err}");
    assert_eq!(client_id_err["isError"], true, "{client_id_err}");
    assert_refusal_recovery(
        &client_id_err["structuredContent"],
        ExpectRecovery {
            code: "COMMAND_ADMISSION_REQUIRED",
            write_outcome: "unknown",
            retryable: false,
            intent_policy: "reconcile_original_intent",
            next_tool: Some("command_status"),
        },
    );

    let created = env.ok(mcp, "project_create", create_args).await;
    assert_eq!(created["command_outcome"], "succeeded", "{created}");
    assert_eq!(created["data"]["caller_access"], true, "{created}");
    created["data"]["id"].as_str().unwrap().to_owned()
}

async fn bind_folder_and_verify_fresh_resolve(env: &SkillCatalogEnv, new_project: &str) {
    let folder_path = "/workspaces/pass36-setup-project";
    let bind_req = json!({
        "fallback": env.base_binding,
        "folder": {"path": folder_path, "identity": [36, 662], "container": "a".repeat(64)},
        "bind": {
            "project_id": new_project,
            "session_id": env.worker_a.issuer_id,
            "generation": env.worker_a.issuer_generation.parse::<i64>().unwrap(),
            "configured": []
        }
    });
    let (bind_status, bound) = env.folder_bind(&bind_req).await;
    assert_eq!(bind_status, StatusCode::OK, "{bound}");
    assert_eq!(env.folder_bind(&bind_req).await.0, StatusCode::OK);

    let mut fresh_binding = env.base_binding.clone();
    fresh_binding.conversation = Uuid::new_v4().to_string();
    let (_, resolved) = env
        .folder_bind(&json!({
            "fallback": fresh_binding,
            "folder": {"path": folder_path, "identity": [36, 662], "container": "a".repeat(64)},
            "bind": Value::Null
        }))
        .await;
    let bound_binding: BrokerBinding =
        serde_json::from_value(resolved["data"]["binding"].clone()).unwrap();
    let fresh_creds = env
        .fixture
        .agent(&env.machine_key, &env.machine, &bound_binding)
        .await;
    let mut fresh_mcp = env.mcp(&fresh_creds);
    let fresh_res = env.ok(&mut fresh_mcp, "project_resolve", json!({})).await;
    assert_eq!(fresh_res["state"], "registered", "{fresh_res}");
    assert_eq!(fresh_res["project_id"], new_project, "{fresh_res}");
}

/// (c) Claim & checkpoint: `work_claim` with broker-signed `file_scopes` + `direction_cursor`,
/// `work_checkpoint` setting and clearing `waiting_for_resource`, plus stale revision refusal.
async fn run_claim_and_checkpoint_examples(env: &SkillCatalogEnv, mcp: &mut Mcp) {
    let (rev, cur) = verify_claim_revision_refusals(env, mcp).await;
    verify_scoped_claim_and_checkpoints(env, mcp, rev, &cur).await;
}

async fn verify_claim_revision_refusals(env: &SkillCatalogEnv, mcp: &mut Mcp) -> (i64, String) {
    let ctx = env
        .ok(
            mcp,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_CORE}),
        )
        .await;
    let rev = ctx["task"]["revision"].as_i64().unwrap();
    let cur = ctx["direction_cursor"].as_str().unwrap().to_owned();

    let stale = env
        .err(
            mcp,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_CORE, "expected_revision": rev + 9
            }),
        )
        .await;
    assert_refusal_recovery(
        &stale,
        ExpectRecovery {
            code: "REVISION_CONFLICT",
            write_outcome: "stale_inputs",
            retryable: true,
            intent_policy: "new_intent_after_change",
            next_tool: Some("task_context"),
        },
    );

    let missing_rev = env
        .err(
            mcp,
            "task_edit",
            json!({
                "project_id": PROJECT, "task_id": TASK_CORE, "patch": {"title": "No revision"}
            }),
        )
        .await;
    assert_refusal_recovery(
        &missing_rev,
        ExpectRecovery {
            code: "REVISION_REQUIRED",
            write_outcome: "rejected_before_execution",
            retryable: true,
            intent_policy: "new_intent_after_change",
            next_tool: Some("task_context"),
        },
    );
    (rev, cur)
}

async fn verify_scoped_claim_and_checkpoints(
    env: &SkillCatalogEnv,
    mcp: &mut Mcp,
    rev: i64,
    cur: &str,
) {
    let claimed = env
        .scoped_claim_mcp(&env.worker_a, TASK_CORE, rev, cur, "src/parser.rs")
        .await;
    let att_id = claimed["data"]["id"].as_str().unwrap();
    let tok = claimed["data"]["claim_token"].as_str().unwrap();

    let cp1 = env
        .ok(
            mcp,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
                "progress": "Waiting on shared build lock", "direction_cursor": cur,
                "waiting_for_resource": "warm-target-lock"
            }),
        )
        .await;
    assert_eq!(cp1["command_outcome"], "succeeded", "{cp1}");
    let next_cur = cp1["data"]["direction_cursor"].as_str().unwrap();

    let cp2 = env
        .ok(
            mcp,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
                "progress": "Lock acquired, continuing work", "direction_cursor": next_cur
            }),
        )
        .await;
    assert_eq!(cp2["command_outcome"], "succeeded", "{cp2}");
}

/// (d) Comment: `session_list`, `MENTION_PREPARATION_REQUIRED` refusal, `message_mentions_prepare`,
/// `message_send` with `mention_target`, `session_inbox`, and `message_ack`.
async fn run_comment_and_mention_examples(env: &SkillCatalogEnv, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    send_prepared_mention_note(env, mcp_a).await;
    ack_worker_inbox_delivery(env, mcp_b).await;
}

async fn send_prepared_mention_note(env: &SkillCatalogEnv, mcp_a: &mut Mcp) {
    let sessions = env
        .ok(
            mcp_a,
            "session_list",
            json!({"project_id": PROJECT, "task_id": TASK_CORE}),
        )
        .await;
    assert!(sessions["sessions"].is_array(), "{sessions}");

    let mention_body = format!(
        "P36-1 \"Pass 36 Core Example Ticket\" please inspect @{}",
        env.worker_b.issuer_id
    );
    verify_unprepared_mention_refusal(env, mcp_a, &mention_body).await;
    let prepared = env
        .ok(
            mcp_a,
            "message_mentions_prepare",
            json!({
                "project_id": PROJECT, "task_id": TASK_CORE, "body": mention_body
            }),
        )
        .await;
    assert_eq!(prepared["data"]["state"], "prepared", "{prepared}");
    let token = prepared["data"]["mention_target"].as_str().unwrap();

    let sent = env
        .ok(
            mcp_a,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_CORE,
                "body": mention_body, "mention_target": token
            }),
        )
        .await;
    assert_eq!(sent["command_outcome"], "succeeded", "{sent}");
    let deliveries = sent["data"]["deliveries"].as_array().unwrap();
    assert!(
        deliveries
            .iter()
            .any(|d| d["recipient_session_id"] == env.worker_b.issuer_id),
        "expected delivery to worker_b: {sent}"
    );
}

async fn verify_unprepared_mention_refusal(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    mention_body: &str,
) {
    let unprepared = env
        .err(
            mcp_a,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_CORE, "body": mention_body
            }),
        )
        .await;
    assert_refusal_recovery(
        &unprepared,
        ExpectRecovery {
            code: "MENTION_PREPARATION_REQUIRED",
            write_outcome: "terminal_failure",
            retryable: false,
            intent_policy: "new_intent_after_change",
            next_tool: Some("session_inbox"),
        },
    );
}

async fn ack_worker_inbox_delivery(env: &SkillCatalogEnv, mcp_b: &mut Mcp) {
    let inbox = env
        .ok(
            mcp_b,
            "session_inbox",
            json!({"project_id": PROJECT, "task_id": TASK_CORE}),
        )
        .await;
    let items = inbox["items"]
        .as_array()
        .or_else(|| inbox["deliveries"].as_array())
        .unwrap();
    let delivery_id = items
        .iter()
        .find_map(|item| {
            item["deliveries"]
                .as_array()
                .and_then(|ds| ds.first())
                .and_then(|d| d["id"].as_str().or_else(|| d["delivery_id"].as_str()))
                .or_else(|| item["delivery_id"].as_str())
                .or_else(|| item["id"].as_str())
        })
        .unwrap_or_else(|| panic!("worker_b inbox delivery missing: {inbox}"));

    let ack = env
        .ok(
            mcp_b,
            "message_ack",
            json!({"project_id": PROJECT, "delivery_id": delivery_id}),
        )
        .await;
    assert_eq!(ack["command_outcome"], "succeeded", "{ack}");
}
