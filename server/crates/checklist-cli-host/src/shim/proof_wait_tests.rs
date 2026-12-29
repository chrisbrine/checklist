//! CL-820: the front end with a broker that marks the refusal of a call that waits.

use crate::shim::{
    container::{run_on, socket_pairs},
    container_tests::next,
    stream::LocalStream,
};
use checklist_client::commands::mcp::{
    PROOF_PENDING,
    channel::{read_value, write_frame},
    tool_error,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex},
    time::{Instant, sleep},
};

const ORIGIN: &str = "https://checklist.example.test";

type Output = Lines<BufReader<DuplexStream>>;

fn call(id: u64, tool: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":tool,"arguments":{"command_id":"11111111-2222-4333-8444-555555555555"}}})
}

fn sent(id: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,"content":[{"type":"text","text":"sent"}]}})
}

fn unproved(id: &Value) -> Value {
    tool_error(id.clone(), "NO_SESSION_ID", "NO_SESSION_ID: not sent", None)
}

/// What the front end reported: the code, the time that the call waited, and the reason.
type Reports = Vec<(String, Duration, String)>;

/// `count` calls without a proof were reported with this reason, and each waited `at_least` that long.
fn assert_reported(reports: &Reports, count: usize, reason: &str, at_least: Duration) {
    assert_eq!(reports.len(), count, "{reports:?}");
    for (code, waited, why) in reports {
        assert_eq!((code.as_str(), why.as_str()), ("NO_SESSION_ID", reason));
        assert!(*waited >= at_least, "{waited:?}");
    }
}

const NO_ROOM: &str = "the channel has no room for one more call that waits for its proof";

/// Answer each request until the front end leaves. A `late` call gets its proof at its look with
/// number `proved`; before that, its refusal carries the mark. A `slow` call takes 600 ms, and
/// each look for a `heavy` one takes 60 ms and finds nothing.
/// Returns the tool of every request, in order.
async fn broker(socket: LocalStream, proved: usize) -> Vec<String> {
    let mut socket = BufReader::new(socket);
    read_value(&mut socket).await.unwrap();
    let ready = json!({"ready":true});
    write_frame(&mut socket, &ready).await.unwrap();
    let mut asked = Vec::new();
    while let Ok(request) = read_value(&mut socket).await {
        // A cancel that comes during a look needs no reply of its own.
        if request.get("cancel_request_id").is_some() {
            continue;
        }
        let (id, tool) = (&request["id"], request["params"]["name"].as_str());
        asked.push(tool.unwrap().to_owned());
        let mut reply = sent(id);
        let looks = asked.iter().filter(|asked| *asked == "late").count();
        if tool == Some("heavy") {
            sleep(Duration::from_millis(60)).await;
        }
        let large = request["params"]["_meta"]["late"] == true;
        if large || tool == Some("heavy") || tool == Some("late") && looks != proved {
            reply = unproved(id);
            reply[PROOF_PENDING] = json!(true);
        }
        if tool == Some("slow") {
            sleep(Duration::from_millis(600)).await;
        }
        write_frame(&mut socket, &reply).await.unwrap();
    }
    asked
}

/// Serve `client` on a front end whose calls have `window` seconds, and return what the broker saw
/// and what the front end reported.
async fn serve(
    window: u32,
    proved: usize,
    client: impl AsyncFnOnce(DuplexStream, Output),
) -> (Vec<String>, Reports) {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let ((provider_in, shim_in), (shim_out, provider_out)) = (duplex(65536), duplex(65536));
    let reports = Arc::new(Mutex::new(Reports::new()));
    let seen = Arc::clone(&reports);
    let report = Box::new(move |code: &str, waited, reason: &str| {
        seen.lock()
            .unwrap()
            .push((code.into(), waited, reason.into()));
    });
    let shim = run_on(connect, (window, report), shim_in, shim_out);
    let client = client(provider_in, BufReader::new(provider_out).lines());
    let broker = async { broker(backs.recv().await.unwrap(), proved).await };
    let (served, (), asked) = tokio::join!(shim, client, broker);
    served.unwrap();
    let taken = std::mem::take(&mut *reports.lock().unwrap());
    (asked, taken)
}

async fn send(input: &mut DuplexStream, frame: &Value) {
    input
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
}

async fn cancel(input: &mut DuplexStream, id: u64) {
    let params = json!({"requestId":id});
    let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":params});
    send(input, &cancel).await;
}

/// The next line says that the tool list changed.
async fn list_changed(lines: &mut Output) {
    let method = &next(lines).await["method"];
    assert_eq!(method, "notifications/tools/list_changed");
}

/// Read to the end of the output, so that a line too many fails the test.
async fn end(input: DuplexStream, mut lines: Output) {
    drop(input);
    assert_eq!(lines.next_line().await.unwrap(), None);
}

async fn one_late_and_two_others(mut input: DuplexStream, mut lines: Output) {
    for (id, tool) in [(1, "late"), (2, "other"), (3, "other")] {
        send(&mut input, &call(id, tool)).await;
    }
    for (id, text) in [(2, "sent"), (3, "sent"), (1, "sent")] {
        let mut reply = next(&mut lines).await;
        if reply["method"] == "notifications/tools/list_changed" {
            reply = next(&mut lines).await;
        }
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["content"][0]["text"], text);
        assert!(reply.get(PROOF_PENDING).is_none());
    }
    end(input, lines).await;
}

#[tokio::test]
async fn a_late_proof_answers_the_call_and_other_calls_go_on_before_it() {
    let (asked, reports) = serve(30, 4, one_late_and_two_others).await;
    assert_eq!(asked.iter().filter(|tool| *tool == "late").count(), 4);
    assert!(reports.is_empty(), "{reports:?}");
}

async fn one_that_times_out_behind_a_slow_one(mut input: DuplexStream, mut lines: Output) {
    send(&mut input, &call(1, "late")).await;
    sleep(Duration::from_millis(700)).await;
    send(&mut input, &call(2, "slow")).await;
    assert_eq!(next(&mut lines).await["id"], 2);
    list_changed(&mut lines).await;
    let reply = next(&mut lines).await;
    assert_eq!(reply, unproved(&json!(1)));
    end(input, lines).await;
}

/// The time of the call ends while it waits, here behind a slow call. The client gets the
/// refusal, which is certain, and no unknown outcome, although the call names a command.
#[tokio::test]
async fn a_call_whose_time_ends_gets_its_refusal_without_the_mark() {
    let start = Instant::now();
    let (_, reports) = serve(2, 0, one_that_times_out_behind_a_slow_one).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    let reason = "its time ended while other calls ran";
    assert_reported(&reports, 1, reason, Duration::from_secs(1));
}

async fn one_that_is_cancelled(mut input: DuplexStream, mut lines: Output) {
    send(&mut input, &call(1, "late")).await;
    sleep(Duration::from_millis(250)).await;
    cancel(&mut input, 1).await;
    send(&mut input, &call(2, "other")).await;
    assert_eq!(next(&mut lines).await["id"], 2);
    list_changed(&mut lines).await;
    end(input, lines).await;
}

#[tokio::test]
async fn a_cancelled_call_that_waits_is_asked_for_no_more_and_gets_no_reply() {
    let (asked, reports) = serve(30, 0, one_that_is_cancelled).await;
    assert_eq!(asked.last().unwrap(), "other");
    assert!(reports.is_empty(), "{reports:?}");
}

async fn one_and_the_end_of_the_input(mut input: DuplexStream, mut lines: Output) {
    send(&mut input, &call(1, "late")).await;
    drop(input);
    assert_eq!(next(&mut lines).await["id"], 1);
}

/// A client that sends its calls and closes its output still gets each reply.
#[tokio::test]
async fn a_call_that_waits_at_the_end_of_the_input_still_gets_its_reply() {
    serve(30, 3, one_and_the_end_of_the_input).await;
}

async fn one_that_never_gets_its_proof(mut input: DuplexStream, mut lines: Output) {
    send(&mut input, &call(1, "late")).await;
    assert_eq!(next(&mut lines).await, unproved(&json!(1)));
    end(input, lines).await;
}

/// Nothing else runs. The front end refuses the call when no time is left for one more look.
#[tokio::test]
async fn a_call_without_time_for_one_more_look_is_refused_and_reported() {
    let (_, reports) = serve(2, 0, one_that_never_gets_its_proof).await;
    if cfg!(windows) {
        assert_eq!(reports.len(), 1, "{reports:?}");
        let (code, waited, why) = &reports[0];
        assert_eq!(code, "NO_SESSION_ID");
        assert!(
            matches!(
                why.as_str(),
                "no time was left for one more look for its proof"
                    | "its time ended while other calls ran"
            ),
            "{why}"
        );
        assert!(*waited >= Duration::from_millis(800), "{waited:?}");
    } else {
        let reason = "no time was left for one more look for its proof";
        assert_reported(&reports, 1, reason, Duration::from_millis(800));
    }
}

async fn three_heavy_and_a_new_one(mut input: DuplexStream, mut lines: Output) {
    for id in 1..=3 {
        send(&mut input, &call(id, "heavy")).await;
    }
    sleep(Duration::from_millis(500)).await;
    send(&mut input, &call(4, "other")).await;
    assert_eq!(next(&mut lines).await["id"], 4);
    drop(input);
    list_changed(&mut lines).await;
    let mut refused = Vec::new();
    for _ in 1..=3 {
        refused.push(next(&mut lines).await["id"].as_u64().unwrap());
    }
    refused.sort_unstable();
    assert_eq!(refused, [1, 2, 3]);
}

/// The looks for three calls take longer than the time between two of them, so one of these
/// calls is always due. A new call still gets its turn.
#[tokio::test]
async fn calls_that_wait_and_take_all_the_time_leave_a_turn_to_a_new_call() {
    let (_, reports) = serve(4, 0, three_heavy_and_a_new_one).await;
    assert_eq!(reports.len(), 3, "{reports:?}");
}

async fn seventy_and_a_new_one(mut input: DuplexStream, mut lines: Output) {
    for id in 1..=70 {
        send(&mut input, &call(id, "late")).await;
        sleep(Duration::from_millis(2)).await;
    }
    for id in 65..=70 {
        assert_eq!(next(&mut lines).await["id"], id);
    }
    sleep(Duration::from_secs(2)).await;
    send(&mut input, &call(71, "other")).await;
    assert_eq!(next(&mut lines).await["id"], 71);
    for id in 1..=64 {
        cancel(&mut input, id).await;
    }
    list_changed(&mut lines).await;
    end(input, lines).await;
}

/// 70 calls ask for a proof that never comes. 64 of them wait, the others get their refusal at
/// once. The looks for all of them stay at a bounded rate, and a new call is served.
#[tokio::test]
async fn many_calls_that_wait_take_bounded_places_and_a_bounded_rate() {
    let (asked, reports) = serve(30, 0, seventy_and_a_new_one).await;
    assert_reported(&reports, 6, NO_ROOM, Duration::ZERO);
    let looks = asked.iter().filter(|tool| *tool == "late").count() - 70;
    assert!((40..=200).contains(&looks), "{looks} looks in about 2 s");
}

async fn two_large_ones(mut input: DuplexStream, mut lines: Output) {
    for id in 1..=2 {
        let mut large = call(id, "work_claim");
        large["params"]["arguments"]["text"] = json!("x".repeat(3 * 1024 * 1024));
        large["params"]["_meta"] = json!({"late":true});
        send(&mut input, &large).await;
    }
    assert_eq!(next(&mut lines).await["id"], 2);
    cancel(&mut input, 1).await;
    end(input, lines).await;
}

/// The calls that wait hold no more than one request of the largest size.
#[tokio::test]
async fn a_call_that_is_too_large_to_wait_gets_its_refusal_at_once() {
    let (_, reports) = serve(30, 0, two_large_ones).await;
    assert_reported(&reports, 1, NO_ROOM, Duration::ZERO);
}
