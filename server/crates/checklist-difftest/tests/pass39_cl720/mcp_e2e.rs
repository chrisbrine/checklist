//! Full HTTP and MCP end-to-end tests for CL-720 anchored `changes_list` and continuations.

use super::harness::{Cl720Env, TimedEvent, append_timed_event};
use super::runtime_wiring::{seed_post_snapshot_events, seed_task_triage_fixtures};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use crate::suite_pass39_cl720::server;
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use serde_json::{Value, json};

pub(super) async fn mcp_and_http_anchored_changes_and_continuations() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_mcp_fixtures(&env).await;
    let (origin, roots, handle) = server::start(&env.fixture).await;
    let mut mcp = open_mcp(&origin, &roots, &env.worker_a.access_token);
    let http = open_http(&roots);

    verify_published_schema(&mut mcp).await;
    let snaps =
        fetch_mcp_and_http_snapshots(&mut mcp, &http, &origin, &env.worker_a.access_token).await;
    verify_cursorless_and_http_anchors(&mut mcp, &http, &origin, &env.worker_a.access_token).await;

    seed_post_snapshot_events(&env, "task-mcp", "triage-mcp").await;
    redeem_mcp_continuations(&mut mcp, &snaps).await;
    verify_unscoped_my_work_without_changes_list(&env, &origin, &roots).await;
    handle.abort();
}

struct McpSnapshots {
    my_work: Value,
    task_ctx: Value,
    ticket_resume: Value,
    triage_resume: Value,
    http_ctx: Value,
}

fn open_mcp(origin: &str, roots: &str, token: &str) -> Mcp {
    let srv = Server::new(origin, Trust::PemRoots(roots.as_bytes())).unwrap();
    let sess = srv.session(origin, token).unwrap();
    Mcp::new(sess)
}

fn open_http(roots: &str) -> reqwest::Client {
    let cert = reqwest::Certificate::from_pem(roots.as_bytes()).unwrap();
    reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(cert)
        .build()
        .unwrap()
}

async fn mcp_call(mcp: &mut Mcp, tool: &str, arguments: Value, expect_error: bool) -> Value {
    let reply = mcp
        .exchange(json!({
            "jsonrpc": "2.0",
            "id": 720,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }))
        .await;
    let res = &reply["result"];
    assert_eq!(res["isError"] == true, expect_error, "{tool}: {reply}");
    res["structuredContent"].clone()
}

async fn http_get(client: &reqwest::Client, url: &str, token: &str) -> Value {
    let resp = client.get(url).bearer_auth(token).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK, "{url}");
    let body = resp.bytes().await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["data"].clone()
}

async fn verify_published_schema(mcp: &mut Mcp) {
    let list = mcp
        .exchange(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let cl = tools
        .iter()
        .find(|t| t["name"] == "changes_list")
        .expect("changes_list published in tools/list");
    assert_eq!(
        cl["inputSchema"]["properties"]["start_from"]["enum"],
        json!([
            "current_snapshot",
            "latest_checkpoint",
            "last_resume",
            "beginning_of_history"
        ])
    );
}

async fn fetch_mcp_and_http_snapshots(
    mcp: &mut Mcp,
    http: &reqwest::Client,
    origin: &str,
    token: &str,
) -> McpSnapshots {
    let my_work = mcp_call(mcp, "my_work", json!({"project_id": PROJECT}), false).await;
    let task_ctx = mcp_call(
        mcp,
        "task_context",
        json!({"project_id": PROJECT, "task_id": "task-mcp"}),
        false,
    )
    .await;
    let ticket_resume = mcp_call(
        mcp,
        "work_resume",
        json!({"project_id": PROJECT, "task_id": "task-mcp"}),
        false,
    )
    .await;
    let triage_resume = mcp_call(
        mcp,
        "work_resume",
        json!({"project_id": PROJECT, "triage_id": "triage-mcp"}),
        false,
    )
    .await;
    let ctx_url = format!("{origin}/v1/projects/{PROJECT}/tickets/task-mcp/context");
    let http_ctx = http_get(http, &ctx_url, token).await;
    for (reply, origin_name) in [
        (&my_work, "my_work"),
        (&task_ctx, "task_context"),
        (&ticket_resume, "work_resume"),
        (&triage_resume, "work_resume"),
        (&http_ctx, "task_context"),
    ] {
        let cont = &reply["changes_continuation"];
        assert_eq!(cont["available"], true, "{origin_name}: {reply}");
        assert_eq!(cont["origin"], origin_name, "{cont}");
        assert!(cont["cursor"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(!cont.to_string().contains("\"seq\""));
    }
    McpSnapshots {
        my_work,
        task_ctx,
        ticket_resume,
        triage_resume,
        http_ctx,
    }
}

async fn verify_cursorless_and_http_anchors(
    mcp: &mut Mcp,
    http: &reqwest::Client,
    origin: &str,
    token: &str,
) {
    let default_feed = mcp_call(
        mcp,
        "changes_list",
        json!({"project_id": PROJECT, "task_id": "task-mcp"}),
        false,
    )
    .await;
    assert_eq!(default_feed["anchor"]["resolved"], "current_snapshot");
    assert_eq!(default_feed["anchor"]["default_applied"], true);
    assert_eq!(default_feed["count"], 0, "{default_feed}");

    let hist_url = format!(
        "{origin}/v1/queries/changes_list?project_id={PROJECT}&task_id=task-mcp&start_from=beginning_of_history"
    );
    let hist = http_get(http, &hist_url, token).await;
    assert_eq!(hist["anchor"]["resolved"], "beginning_of_history");
    assert_eq!(
        hist["anchor"]["pre_creation_project_history_excluded"],
        true
    );
    assert!(
        !hist.to_string().contains("policy_updated"),
        "October project policy event must stay excluded from December ticket history: {hist}"
    );

    let missing_resume = mcp_call(
        mcp,
        "changes_list",
        json!({"project_id": PROJECT, "task_id": "task-mcp", "start_from": "last_resume"}),
        true,
    )
    .await;
    assert_eq!(missing_resume["error"]["code"], "ANCHOR_UNAVAILABLE");
    assert_eq!(
        missing_resume["error"]["details"]["reason"],
        "missing_resume_position"
    );
}

async fn redeem_mcp_continuations(mcp: &mut Mcp, snaps: &McpSnapshots) {
    for (reply, origin_name, expected_kind) in [
        (&snaps.my_work, "my_work", "work_submitted"),
        (&snaps.task_ctx, "task_context", "work_submitted"),
        (&snaps.ticket_resume, "work_resume", "work_submitted"),
        (&snaps.triage_resume, "work_resume", "triage_member_added"),
        (&snaps.http_ctx, "task_context", "work_submitted"),
    ] {
        let resume_args = reply["changes_continuation"]["resume_arguments"].clone();
        let page = mcp_call(mcp, "changes_list", resume_args, false).await;
        assert_eq!(page["anchor"]["resolved"], "last_resume", "{page}");
        assert_eq!(page["anchor"]["cursor_origin"], origin_name, "{page}");
        assert_eq!(page["count"], 1, "{origin_name}: {page}");
        assert_eq!(page["changes"][0]["kind"], expected_kind, "{page}");
    }
}

async fn seed_mcp_fixtures(env: &Cl720Env) {
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: PROJECT,
            entity_kind: "project",
            actor: &env.worker_a.issuer_id,
            kind: "policy_updated",
            occurred_at: "2026-10-05T09:00:00Z",
            payload: json!({"reason": "October project policy"}),
        },
    )
    .await;
    seed_task_triage_fixtures(
        env,
        ("task-mcp", "CL-950", "December MCP Continuation Task"),
        ("att-mcp", "triage-mcp", "CL-T95"),
    )
    .await;
}

async fn verify_unscoped_my_work_without_changes_list(env: &Cl720Env, origin: &str, roots: &str) {
    let limited = env
        .enroll_worker_without_changes_list("cl720-no-changes")
        .await;
    let mut mcp = open_mcp(origin, roots, &limited.access_token);
    for args in [json!({}), json!({"project_id": PROJECT})] {
        let reply = mcp_call(&mut mcp, "my_work", args.clone(), false).await;
        let cont = &reply["changes_continuation"];
        assert_eq!(cont["available"], false, "args={args}: {reply}");
        assert_eq!(cont["reason"], "changes_list_unavailable", "{cont}");
        assert!(cont["cursor"].is_null(), "{cont}");
        assert_eq!(cont["origin"], "my_work", "{cont}");
        assert_eq!(cont["retention"], "client_retained_last_received", "{cont}");
    }
    let denied = mcp_call(&mut mcp, "changes_list", json!({"scope": "my_work"}), true).await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");
}
