//! Regression tests for CL-804 Wave 2 review findings:
//! non-source receipt isolation, expired source-capture receipt handling,
//! and mid-flight 401 retry around `prepare_source_upload` after token rotation.

use crate::harness::{
    FixtureIds, MockReply, accepted_op_id, admit_reply, agent_creds, applied_receipt, call_shared,
    capture_call, catalog_reply, enroll_session, mcp_err, read_http, start_mock, ticket_reply,
    write_http,
};
use crate::op_call;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::{TcpListener, TcpStream},
    sync::Notify,
};
use uuid::Uuid;

#[tokio::test]
async fn non_source_receipt_unavailable_and_expired_never_masquerade_as_source_ops() {
    let (ids, unavail_cmd, expired_cmd) = (FixtureIds::new(), Uuid::new_v4(), Uuid::new_v4());
    let task_unavail = json!({
        "command_id": unavail_cmd,
        "error": {"code": "RECEIPT_UNAVAILABLE", "details": {"reason": "output_busy", "retryable": true}},
        "reconciliation": {"method": "task_edit", "outcome": "uncertain", "definitive": false},
    });
    let task_expired = json!({
        "command_id": expired_cmd,
        "error": {"code": "COMMAND_RESULT_EXPIRED", "message": "Command result expired.", "details": {}},
        "reconciliation": {"method": "task_edit", "outcome": "expired", "definitive": false},
    });
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 11)
            .into_iter()
            .chain([
                catalog_reply(),
                mcp_err("NOT_FOUND"),
                MockReply::Json("409 Conflict", task_unavail),
                mcp_err("NOT_FOUND"),
                MockReply::Json("410 Gone", task_expired),
            ])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, Vec::new()).await;

    let first = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", unavail_cmd),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(first["result"]["isError"], true);
    assert_eq!(
        first["result"]["structuredContent"]["error"]["code"],
        "NOT_FOUND"
    );
    assert!(
        first["result"]["structuredContent"]
            .get("waiting_reason")
            .is_none()
    );

    let second = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_get", expired_cmd),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(second["result"]["isError"], true);
    assert_eq!(
        second["result"]["structuredContent"]["error"]["code"],
        "NOT_FOUND"
    );
    assert_eq!(reqs.await.unwrap().len(), 7);
}

#[tokio::test]
async fn expired_source_capture_receipt_keeps_unknown_outcome_without_failed_state() {
    let (ids, cmd) = (FixtureIds::new(), Uuid::new_v4());
    let expired = json!({
        "command_id": cmd,
        "error": {
            "code": "COMMAND_RESULT_EXPIRED",
            "message": "The receipt body expired.",
            "details": {"reason": "expired"},
        },
        "reconciliation": {"method": "source_capture_register", "outcome": "expired", "definitive": false},
    });
    let (origin, reqs) = start_mock(|o| {
        ids.enroll_replies(o, 600, 12)
            .into_iter()
            .chain([
                catalog_reply(),
                mcp_err("NOT_FOUND"),
                MockReply::Json("410 Gone", expired),
            ])
            .collect()
    })
    .await;
    let (mut machine, mut session) = enroll_session(&origin, &ids, false, Vec::new()).await;
    let reply = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", cmd),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(reply["result"]["isError"], true);
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "COMMAND_RESULT_EXPIRED");
    assert_eq!(data["write_outcome"], "unknown");
    assert_eq!(data["recovery"]["retry"]["retryable"], false);
    assert_eq!(
        data["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert!(
        data.get("state").is_none(),
        "expired must not stamp state=failed: {data}"
    );
    assert!(
        data.get("wait").is_none(),
        "expired must not stamp wait.finished: {data}"
    );
    assert!(data.get("operation_id").is_none());
    assert_eq!(reqs.await.unwrap().len(), 5);
}

struct RotationState {
    ids: FixtureIds,
    origin: String,
    fresh_hdr: String,
    fresh_creds: Value,
    refreshes: AtomicUsize,
    admits: AtomicUsize,
    reserve_hit: Notify,
    refreshed: Notify,
}

async fn handle_rotation_req(st: Arc<RotationState>, sock: TcpStream) {
    let mut stream = BufReader::new(sock);
    let req = read_http(&mut stream).await;
    let (status, body, wake_after) = route_rotation(&st, &req.path, &req.headers).await;
    write_http(stream.get_mut(), status, &body).await;
    drop(stream);
    if wake_after {
        tokio::time::sleep(Duration::from_millis(60)).await;
        st.refreshed.notify_one();
    }
}

async fn route_rotation(
    st: &RotationState,
    path: &str,
    headers: &str,
) -> (&'static str, Value, bool) {
    match path {
        "/v1/auth/agents/challenge" => {
            let r = st.ids.challenge(
                &st.origin,
                "agent_enroll",
                "POST /v1/auth/agents/enroll",
                "fixture-machine",
            );
            let (s, v) = mock_json(r);
            (s, v, false)
        }
        "/v1/auth/agents/enroll" => ("200 OK", agent_creds(12, 2).1, false),
        "/v1/auth/token/challenge" => {
            let r = st.ids.challenge(
                &st.origin,
                "token_refresh",
                "POST /v1/auth/token/refresh",
                "agent-1",
            );
            let (s, v) = mock_json(r);
            (s, v, false)
        }
        "/v1/auth/token/refresh" => {
            if st.refreshes.fetch_add(1, Ordering::SeqCst) == 0 {
                ("200 OK", agent_creds(13, 2).1, false)
            } else {
                ("200 OK", st.fresh_creds.clone(), true)
            }
        }
        "/v1/projects/project/tickets/task?source_attempt=true" => {
            let (s, v) = mock_json(ticket_reply());
            (s, v, false)
        }
        "/v1/command-admissions" => {
            let (s, v) = route_admit(st, headers).await;
            (s, v, false)
        }
        _ => route_capture_tail(st, path, headers),
    }
}

fn route_capture_tail(
    st: &RotationState,
    path: &str,
    headers: &str,
) -> (&'static str, Value, bool) {
    let (s, v) = match path {
        "/v1/projects/project/uploads" => {
            assert!(
                headers.contains(&st.fresh_hdr),
                "stale token on upload reserve"
            );
            ("200 OK", st.ids.reserve_recovered())
        }
        p if p.ends_with("/commit") => {
            assert!(headers.contains(&st.fresh_hdr), "stale token on commit");
            mock_json(st.ids.published())
        }
        "/v1/commands/source_capture_register" => {
            assert!(headers.contains(&st.fresh_hdr), "stale token on register");
            mock_json(applied_receipt(st.ids.reg, "cap-upload-401-retry", true))
        }
        p if p.starts_with("/v1/commands/") => {
            mock_json(applied_receipt(st.ids.reg, "cap-upload-401-retry", true))
        }
        other => panic!("unexpected path in rotation test: {other}"),
    };
    (s, v, false)
}

async fn route_admit(st: &RotationState, headers: &str) -> (&'static str, Value) {
    match st.admits.fetch_add(1, Ordering::SeqCst) {
        0 => mock_json(admit_reply(st.ids.reg)),
        1 => {
            st.reserve_hit.notify_one();
            st.refreshed.notified().await;
            (
                "401 Unauthorized",
                json!({"error": {"code": "NOT_AUTHORIZED"}}),
            )
        }
        2 => {
            assert!(
                headers.contains(&st.fresh_hdr),
                "stale token on retried reserve admit"
            );
            mock_json(admit_reply(st.ids.res))
        }
        _ => {
            assert!(
                headers.contains(&st.fresh_hdr),
                "stale token on commit admit"
            );
            mock_json(admit_reply(st.ids.commit))
        }
    }
}

fn mock_json(reply: MockReply) -> (&'static str, Value) {
    match reply {
        MockReply::Json(s, v) => (s, v),
        MockReply::Check(_) => unreachable!("expected static json mock reply"),
    }
}

async fn accept_loop(listener: TcpListener, state: Arc<RotationState>) {
    while let Ok((sock, _)) = listener.accept().await {
        tokio::spawn(handle_rotation_req(Arc::clone(&state), sock));
    }
}

#[tokio::test]
async fn prepare_source_upload_retries_once_on_401_after_live_token_rotation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fresh_tok, fresh_creds) = agent_creds(14, 600);
    let state = Arc::new(RotationState {
        ids: FixtureIds::new(),
        origin: origin.clone(),
        fresh_hdr: format!(
            "authorization: bearer {}\r\n",
            fresh_tok.to_ascii_lowercase()
        ),
        fresh_creds,
        refreshes: AtomicUsize::new(0),
        admits: AtomicUsize::new(0),
        reserve_hit: Notify::new(),
        refreshed: Notify::new(),
    });
    let server = tokio::spawn(accept_loop(listener, Arc::clone(&state)));
    let (mut machine, mut session) = enroll_session(&origin, &state.ids, false, Vec::new()).await;
    let accepted = call_shared(
        &mut machine,
        &mut session,
        capture_call(),
        Duration::from_millis(300),
    )
    .await;
    let op_id = accepted_op_id(&accepted);
    state.reserve_hit.notified().await;
    let done = call_shared(
        &mut machine,
        &mut session,
        op_call("operation_wait", op_id),
        Duration::from_secs(4),
    )
    .await;
    server.abort();
    assert_eq!(
        done["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    assert_eq!(
        done["result"]["structuredContent"]["data"]["capture_id"],
        "cap-upload-401-retry"
    );
    assert!(state.admits.load(Ordering::SeqCst) >= 4);
}
