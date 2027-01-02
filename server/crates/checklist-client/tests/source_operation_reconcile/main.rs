//! Integration regressions for `work_source_capture`, `operation_wait`/`operation_get`
//! reconciliation via `/v1/commands/{id}`, recovery guidance, and mid-capture token refresh.

mod driver;
mod edge_cases;
mod harness;
mod interrupted;
mod local_files;
mod refresh_before_capture;
mod report_text;
mod scoped_limits;

use checklist_client::commands::mcp::channel::{SharedEnrollment, SourceCapture};
use harness::{
    FixtureIds, MockHost, MockReply, accepted_op_id, admit_reply, agent_creds, applied_receipt,
    call_shared, capture_call, catalog_reply, enroll_session, mcp_err, start_mock, test_binding,
    ticket_reply,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use uuid::Uuid;

fn op_call(name: &str, id: Uuid) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": name,
        "arguments": {"project_id": "project", "operation_id": id},
    }})
}

#[tokio::test]
async fn source_capture_with_warnings_succeeds_sync_and_async_in_memory() {
    let (sync_ids, async_ids) = (FixtureIds::new(), FixtureIds::new());
    let (release, hold) = mpsc::channel();
    let (origin, reqs) = start_mock(|o| {
        sync_ids
            .enroll_replies(o, 600, 3)
            .into_iter()
            .chain(sync_ids.capture_start())
            .chain([
                sync_ids.published(),
                applied_receipt(sync_ids.reg, "cap-sync", true),
                applied_receipt(sync_ids.reg, "cap-sync", true),
            ])
            .chain(async_ids.async_capture_replies("cap-async"))
            .chain([applied_receipt(async_ids.reg, "cap-async", true)])
            .collect()
    })
    .await;
    let (mut machine, mut session) =
        enroll_session(&origin, &sync_ids, true, vec![None, Some(hold)]).await;
    let sync = call_shared(
        &mut machine,
        &mut session,
        capture_call(),
        Duration::from_secs(3),
    )
    .await;
    let sdata = &sync["result"]["structuredContent"];
    assert_eq!(sdata["command_outcome"], "succeeded");
    assert_eq!(sdata["data"]["capture_id"], "cap-sync");

    let accepted = call_shared(
        &mut machine,
        &mut session,
        capture_call(),
        Duration::from_millis(400),
    )
    .await;
    release.send(()).unwrap();
    let op_id = accepted_op_id(&accepted);
    let done = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", op_id),
        Duration::from_secs(3),
    )
    .await;
    let wdata = &done["result"]["structuredContent"];
    assert_eq!(wdata["command_outcome"], "succeeded");
    assert_eq!(wdata["wait"]["finished"], true);
    assert_eq!(wdata["data"]["capture_id"], "cap-async");
    let requests = reqs.await.unwrap();
    assert_capture_receipts(&requests, [(sdata, sync_ids.reg), (wdata, async_ids.reg)]);
}

fn assert_capture_receipts(requests: &[harness::HttpReq], results: [(&Value, Uuid); 2]) {
    assert_eq!(requests.len(), 19);
    let registrations = requests
        .iter()
        .filter(|req| req.path == "/v1/commands/source_capture_register");
    assert_eq!(registrations.count(), 2);
    for (result, id) in results {
        assert_eq!(
            result["data"]["warnings"][0]["code"],
            "ACCIDENTAL_TICKET_OUTPUT"
        );
        assert_eq!(result["command_id"], id.to_string());
        assert_eq!(
            result["reconciliation"]["method"],
            "source_capture_register"
        );
        assert_eq!(
            result["data"]["archive_attachment_id"],
            result["data"]["capture_id"]
        );
        assert_eq!(result["data"]["archive_sha256"], "cd".repeat(32));
        let path = format!("/v1/commands/{id}?project_id=project");
        assert_eq!(requests.iter().filter(|req| req.path == path).count(), 1);
    }
}

#[tokio::test]
async fn denied_receipt_withholds_completed_capture_without_registering_again() {
    let ids = FixtureIds::new();
    let (origin, requests) = start_mock(|o| {
        ids.enroll_replies(o, 600, 3)
            .into_iter()
            .chain(ids.capture_start())
            .chain([
                ids.published(),
                applied_receipt(ids.reg, "private-capture", true),
                MockReply::Json("403 Forbidden", json!({"error":{"code":"NOT_AUTHORIZED"}})),
            ])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, vec![]).await;
    let reply = call_shared(
        &mut machine,
        &mut session,
        capture_call(),
        Duration::from_secs(3),
    )
    .await;
    let result = &reply["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["structuredContent"]["error"]["code"],
        "NOT_AUTHORIZED"
    );
    assert!(!result.to_string().contains("private-capture"));
    let seen = requests.await.unwrap();
    assert_eq!(
        seen.last().unwrap().path,
        format!("/v1/commands/{}?project_id=project", ids.reg)
    );
}

fn reconnect_replies(ids: &FixtureIds, origin: &str, other_cmd: Uuid) -> Vec<MockReply> {
    let task_edit = MockReply::Json(
        "200 OK",
        json!({
            "command_id": other_cmd, "command_outcome": "succeeded",
            "data": {"id": "t-1", "revision": 2},
            "reconciliation": {"method": "task_edit", "outcome": "applied"},
        }),
    );
    ids.enroll_replies(origin, 600, 4)
        .into_iter()
        .chain(ids.async_capture_replies("cap-applied"))
        .chain(ids.enroll_replies(origin, 600, 5))
        .chain([
            catalog_reply(),
            mcp_err("NOT_FOUND"),
            applied_receipt(ids.reg, "cap-applied", true),
            mcp_err("NOT_FOUND"),
            applied_receipt(ids.reg, "cap-applied", false),
            mcp_err("NOT_FOUND"),
            task_edit,
        ])
        .collect()
}

#[tokio::test]
async fn operation_wait_and_get_reconcile_after_reconnect_and_reject_non_source() {
    let (ids, other_cmd) = (FixtureIds::new(), Uuid::new_v4());
    let (release, hold) = mpsc::channel();
    let (origin, reqs) = start_mock(|o| reconnect_replies(&ids, o, other_cmd)).await;
    let (mut machine, mut first) = enroll_session(&origin, &ids, false, vec![Some(hold)]).await;
    let accepted = call_shared(
        &mut machine,
        &mut first,
        capture_call(),
        Duration::from_millis(400),
    )
    .await;
    let op_id = accepted_op_id(&accepted);
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(first);

    let mut verify = async |_| Ok(None);
    let src: Arc<dyn SourceCapture> = Arc::new(MockHost::new(false, Vec::new()));
    let mut next = SharedEnrollment::enroll(&machine, &test_binding(), &mut verify, Some(src))
        .await
        .unwrap();
    let waited = call_shared(
        &mut machine,
        &mut next,
        op_call("operation_wait", op_id),
        Duration::from_secs(2),
    )
    .await;
    let wdata = &waited["result"]["structuredContent"];
    assert_eq!(wdata["command_outcome"], "succeeded");
    assert_eq!(wdata["state"], "succeeded");
    assert_eq!(wdata["wait"]["finished"], true);
    assert_eq!(wdata["data"]["capture_id"], "cap-applied");

    let fetched = call_shared(
        &mut machine,
        &mut next,
        op_call("operation_get", op_id),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        fetched["result"]["structuredContent"]["data"]["capture_id"],
        "cap-applied"
    );
    assert!(fetched["result"]["structuredContent"].get("wait").is_none());

    let other = call_shared(
        &mut machine,
        &mut next,
        op_call("operation_get", other_cmd),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        other["result"]["structuredContent"]["error"]["code"],
        "NOT_FOUND"
    );
    let seen = reqs.await.unwrap();
    let cmd_path = format!("/v1/commands/{op_id}?project_id=project");
    assert_eq!(seen.iter().filter(|r| r.path == cmd_path).count(), 2);
}

#[tokio::test]
async fn cache_miss_uncertain_and_missing_reconcile_guide_to_command_status() {
    let (ids, missing_id) = (FixtureIds::new(), Uuid::new_v4());
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 8)
            .into_iter()
            .chain([
                catalog_reply(),
                mcp_err("NOT_FOUND"),
                MockReply::Json(
                    "503 Service Unavailable",
                    json!({"error": {"code": "STORE_UNAVAILABLE"}}),
                ),
                mcp_err("OPERATION_NOT_FOUND"),
                MockReply::Json("404 Not Found", json!({"error": {"code": "NOT_FOUND"}})),
            ])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, Vec::new()).await;
    let args = json!({"command_id": missing_id, "project_id": "project"});
    let uncertain = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", missing_id),
        Duration::from_secs(2),
    )
    .await;
    let udata = &uncertain["result"]["structuredContent"];
    assert_eq!(udata["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    assert_eq!(udata["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(udata["recovery"]["next_action"]["arguments"], args);
    assert_eq!(
        udata["reconciliation"]["next_read"]["tool"],
        "command_status"
    );

    let missing = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_get", missing_id),
        Duration::from_secs(2),
    )
    .await;
    let mdata = &missing["result"]["structuredContent"];
    assert_eq!(mdata["error"]["code"], "OPERATION_NOT_FOUND");
    assert_eq!(mdata["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(mdata["recovery"]["next_action"]["arguments"], args);
    assert!(
        mdata["recovery"]["retry"]["advice"]
            .as_str()
            .unwrap()
            .contains("command_status")
    );
    assert_eq!(reqs.await.unwrap().len(), 7);
}

fn rotated_token_replies(ids: &FixtureIds, origin: &str) -> Vec<MockReply> {
    let (_, mid_creds) = agent_creds(7, 2);
    let (fresh_token, fresh_creds) = agent_creds(9, 600);
    let expected = format!(
        "authorization: bearer {}\r\n",
        fresh_token.to_ascii_lowercase()
    );
    let check_fresh = |body: Value| {
        let hdr = expected.clone();
        MockReply::Check(Box::new(move |r| {
            assert!(
                r.headers.contains(&hdr),
                "stale token on {}: {}",
                r.path,
                r.headers
            );
            ("200 OK", body)
        }))
    };
    ids.enroll_replies(origin, 2, 6)
        .into_iter()
        .chain([
            ids.challenge(origin, "token_refresh", "POST /v1/auth/token/refresh", "agent-1"),
            MockReply::Json("200 OK", mid_creds),
            ticket_reply(),
            admit_reply(ids.reg),
            ticket_reply(),
            ids.challenge(origin, "token_refresh", "POST /v1/auth/token/refresh", "agent-1"),
            MockReply::Json("200 OK", fresh_creds),
            check_fresh(json!({"command_id": ids.res, "command_admission": "fixture-proof"})),
            check_fresh(ids.reserve_recovered()),
            check_fresh(json!({"command_id": ids.commit, "command_admission": "fixture-proof"})),
            check_fresh(json!({"command_id": ids.commit, "command_outcome": "succeeded", "data": ids.object})),
            check_fresh(json!({
                "command_id": ids.reg, "command_outcome": "succeeded",
                "data": {"capture_id": "cap-rotated", "sha256": "ab".repeat(32)},
            })),
            applied_receipt(ids.reg, "cap-rotated", true),
        ])
        .collect()
}

#[tokio::test]
async fn running_capture_picks_up_rotated_token_after_live_session_refresh() {
    let ids = FixtureIds::new();
    let (release, hold) = mpsc::channel();
    let (origin, reqs) = start_mock(|o| rotated_token_replies(&ids, o)).await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, vec![Some(hold)]).await;
    let accepted = call_shared(
        &mut machine,
        &mut session,
        capture_call(),
        Duration::from_millis(400),
    )
    .await;
    let op_id = accepted_op_id(&accepted);
    tokio::time::sleep(Duration::from_millis(750)).await;
    let wake = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        release.send(()).unwrap();
    });
    let done = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", op_id),
        Duration::from_secs(3),
    )
    .await;
    wake.await.unwrap();
    assert_eq!(
        done["result"]["structuredContent"]["data"]["capture_id"],
        "cap-rotated"
    );
    assert_eq!(reqs.await.unwrap().len(), 15);
}
