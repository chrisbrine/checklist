//! CL-710: the container host's supervisor recheck runs off the conversation channel's
//! single-thread Tokio runtime with a hard wall bound and fail-closed refusal handling.

use super::*;
use crate::{RECHECK_BOUND, supervisor::tests::TestGate};
use std::{
    sync::{Mutex, PoisonError},
    time::Instant as StdInstant,
};

type FrontIo = (
    BufReader<tokio::io::ReadHalf<DuplexStream>>,
    tokio::io::WriteHalf<DuplexStream>,
);

/// The message names the code, says that the call was not sent and ends with `next_step`, and the
/// structured advice refers to that step.
pub(super) fn assert_not_sent(reply: &Value, code: &str, next_step: &str) {
    let message = reply["result"]["content"][0]["text"].as_str().unwrap();
    let start = format!("{code}: Checklist did not send this call");
    assert!(
        message.starts_with(&start) && message.ends_with(next_step),
        "{message}"
    );
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], code);
    assert_eq!(data["write_outcome"], "rejected_before_execution");
    let recovery = &data["recovery"];
    assert_eq!(recovery["affected"]["resource"], "channel");
    let advice = recovery["retry"]["advice"].as_str().unwrap();
    assert!(
        advice.contains("Follow the next step in the message"),
        "{advice}"
    );
}

async fn assert_first_call_enters(io: &mut FrontIo, gate: &TestGate) {
    let first = send_and_read(io, &request(1, "tools/call", Some(A)))
        .await
        .unwrap();
    assert_eq!(first["result"]["conversation"], A);
    gate.wait_entered().await;
}

async fn run_with_supervisor<F, Fut>(supervisor: Supervisor, client: F)
where
    F: FnOnce(FrontIo) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut host = Fake {
        supervisor: Some(supervisor),
        ..Fake::default()
    };
    let (front, back) = duplex(64 * 1024);
    let driver = async move {
        let io = connect_front(front).await;
        client(io).await;
    };
    tokio::join!(driver, serve_duplex(&mut host, back));
}

async fn connect_front(front: DuplexStream) -> FrontIo {
    let (reader, mut writer) = tokio::io::split(front);
    let mut reader = BufReader::new(reader);
    write_frame(&mut writer, &json!({"origin":ORIGIN}))
        .await
        .unwrap();
    assert_eq!(
        read_value(&mut reader).await.unwrap(),
        json!({"ready":true})
    );
    (reader, writer)
}

async fn send_and_read((reader, writer): &mut FrontIo, req: &Value) -> Option<Value> {
    write_frame(writer, req).await.ok()?;
    read_value(reader).await.ok()
}

async fn serve_duplex(host: &mut Fake, back: DuplexStream) {
    let (back_reader, mut back_writer) = tokio::io::split(back);
    let mut back_reader = BufReader::new(back_reader);
    serve(host, ORIGIN, &mut back_reader, &mut back_writer)
        .await
        .unwrap();
}

async fn wait_latched_failure(supervisor: &Supervisor) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while supervisor.is_verified_nonblocking().is_ok() {
        assert!(
            Instant::now() < deadline,
            "supervisor did not latch failure"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// CL-710 acceptance 1: stall the supervisor recheck for > 3 s on a single-thread
/// Tokio runtime and prove MCP calls on the same channel complete without waiting.
#[tokio::test(flavor = "current_thread")]
async fn a_three_second_stalled_recheck_does_not_block_mcp_calls_on_the_same_channel() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let stall_started = Arc::new(Mutex::new(None::<StdInstant>));
    let started_ref = Arc::clone(&stall_started);
    let supervisor = Supervisor::new(
        move || {
            started_ref
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(StdInstant::now);
            probe.wait_until_released(Duration::from_millis(3100));
            Ok(())
        },
        RECHECK_BOUND,
        true,
    );
    supervisor.age_verified_by(RECHECK_BOUND / 2);
    run_with_supervisor(supervisor, |mut io| async move {
        assert_first_call_enters(&mut io, &gate).await;

        let start = StdInstant::now();
        let second = send_and_read(&mut io, &request(2, "tools/call", Some(A)))
            .await
            .unwrap();
        assert_eq!(second["result"]["conversation"], A);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(!gate.is_finished());

        gate.wait_finished().await;
        let stalled = stall_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap()
            .elapsed();
        assert!(stalled >= Duration::from_secs(3), "{stalled:?}");
        let third = send_and_read(&mut io, &request(3, "tools/call", Some(A)))
            .await
            .unwrap();
        assert_eq!(third["result"]["conversation"], A);
        gate.release();
    })
    .await;
}

/// CL-710 acceptance 2a: a failed off-thread recheck on an unverified channel closes
/// the channel before any enroll or exchange with the exact refusal code.
#[tokio::test(flavor = "current_thread")]
async fn an_unverified_failed_recheck_closes_before_dispatch() {
    let mut host = Fake {
        supervisor: Some(Supervisor::new(
            || Err(Refusal::ExtraHolder),
            RECHECK_BOUND,
            false,
        )),
        ..Fake::default()
    };
    assert_recheck_closed_before_dispatch(&mut host, "EXTRA_HOLDER").await;
}

/// CL-710 acceptance 2a: a background recheck failure closes a verified channel on the
/// next call with the exact refusal code.
#[tokio::test(flavor = "current_thread")]
async fn a_background_failed_recheck_closes_the_channel_on_next_call() {
    let supervisor = Supervisor::new(|| Err(Refusal::UnknownProcess), RECHECK_BOUND, true);
    supervisor.age_verified_by(RECHECK_BOUND / 2);
    let observed = supervisor.clone();
    run_with_supervisor(supervisor, |mut io| async move {
        let _ = send_and_read(&mut io, &request(1, "tools/call", Some(A))).await;
        wait_latched_failure(&observed).await;
        let closed = send_and_read(&mut io, &request(2, "tools/call", Some(A)))
            .await
            .unwrap();
        assert!(closed.to_string().contains("UNKNOWN_PROCESS"), "{closed}");
        assert!(
            send_and_read(&mut io, &request(3, "tools/call", Some(A)))
                .await
                .is_none()
        );
    })
    .await;
}

fn gated_supervisor(bound: Duration, verified: bool) -> (Arc<TestGate>, Supervisor) {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(3));
            Ok(())
        },
        bound,
        verified,
    );
    (gate, supervisor)
}

/// CL-710 acceptance 2b: an overdue recheck on an unverified channel closes before
/// dispatch with `HOST_UNAVAILABLE` and ignores late `Ok(())`.
#[tokio::test(flavor = "current_thread")]
async fn an_overdue_unverified_recheck_closes_before_dispatch() {
    let (gate, supervisor) = gated_supervisor(Duration::from_millis(120), false);
    let mut host = Fake {
        supervisor: Some(supervisor.clone()),
        ..Fake::default()
    };
    assert_recheck_closed_before_dispatch(&mut host, "HOST_UNAVAILABLE").await;
    gate.release();
    gate.wait_finished().await;
    assert_eq!(
        supervisor.is_verified_nonblocking(),
        Err(Refusal::Unavailable)
    );
}

/// CL-710 acceptance 2b: an overdue background recheck on a verified channel closes
/// the channel on the next call and ignores late `Ok(())`.
#[tokio::test(flavor = "current_thread")]
async fn an_overdue_verified_recheck_closes_and_ignores_late_success() {
    let bound = Duration::from_millis(120);
    let (gate, supervisor) = gated_supervisor(bound, true);
    supervisor.age_verified_by(bound / 2);
    let observed = supervisor.clone();
    run_with_supervisor(supervisor, |mut io| async move {
        assert_first_call_enters(&mut io, &gate).await;
        tokio::time::sleep(bound + Duration::from_millis(40)).await;
        let closed = send_and_read(&mut io, &request(2, "tools/call", Some(A)))
            .await
            .unwrap();
        assert!(closed.to_string().contains("HOST_UNAVAILABLE"), "{closed}");
        assert!(
            send_and_read(&mut io, &request(3, "tools/call", Some(A)))
                .await
                .is_none()
        );
        gate.release();
        gate.wait_finished().await;
        assert_eq!(
            observed.is_verified_nonblocking(),
            Err(Refusal::Unavailable)
        );
    })
    .await;
}

/// While one channel awaits a stalled off-thread recheck, another channel on the same
/// single-thread Tokio runtime serves MCP calls and cancellation finishes without waiting.
#[tokio::test(flavor = "current_thread")]
async fn concurrent_call_and_cancel_proceed_while_stalled_recheck_runs_off_thread() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let mut stalled_host = Fake {
        supervisor: Some(Supervisor::new(
            move || {
                probe.wait_until_released(Duration::from_secs(4));
                Ok(())
            },
            RECHECK_BOUND,
            false,
        )),
        ..Fake::default()
    };
    let mut other_host = Fake::default();
    let (front_stalled, back_stalled) = duplex(64 * 1024);
    let client_and_concurrent = async move {
        let (mut reader, mut writer) = connect_front(front_stalled).await;
        write_frame(&mut writer, &request(1, "tools/call", Some(A)))
            .await
            .unwrap();
        gate.wait_entered().await;

        let start = StdInstant::now();
        let other_replies = drive(&mut other_host, vec![request(10, "tools/call", Some(B))]).await;
        assert_eq!(other_replies[0]["result"]["conversation"], B);

        write_frame(&mut writer, &cancel_request(&json!(1)))
            .await
            .unwrap();
        let cancelled = read_value(&mut reader).await.unwrap();
        assert_eq!(cancelled["error"]["code"], REQUEST_CANCELLED);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(!gate.is_finished());
        gate.release();
    };
    tokio::join!(
        client_and_concurrent,
        serve_duplex(&mut stalled_host, back_stalled)
    );
}

/// Regression for CL-710/CL-701: an enrolling `service_info` call lasting longer than the
/// supervisor recheck bound refreshes discovery before `finalize_call`, avoiding false
/// `STALE_GUIDANCE` or empty-catalog `CATALOG_CHANGED`.
#[tokio::test(flavor = "current_thread")]
async fn long_call_past_recheck_bound_refreshes_discovery_without_false_stale_guidance() {
    let tools = vec![json!({"name":"task_get","inputSchema":{"type":"object"}})];
    let bound = Duration::from_millis(80);
    let mut host = Fake {
        stored: tools.clone(),
        discovered: vec![tools],
        supervisor: Some(Supervisor::new(|| Ok(()), bound, true)),
        exchange_delay: Some(bound + Duration::from_millis(40)),
        ..Fake::default()
    };
    let mut service_info = request(2, "tools/call", Some(A));
    service_info["params"]["name"] = json!("service_info");
    let replies = drive(
        &mut host,
        vec![request(1, "tools/list", None), service_info],
    )
    .await;
    assert!(
        replies[1]["result"]["structuredContent"]
            .get("tool_catalog")
            .is_none(),
        "current catalog after >bound call must not emit false guidance: {}",
        replies[1]
    );
    assert!(
        !list_changes::marked(&replies[1]),
        "unchanged catalog after >bound call must not emit CATALOG_CHANGED: {}",
        replies[1]
    );
}
