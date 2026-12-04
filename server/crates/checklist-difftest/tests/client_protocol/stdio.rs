use super::{bootstrap::DeadlineFixture, fixture::Tls};
use axum::{Json, Router, http::HeaderMap, routing::post};
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream as StdUnixStream, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader},
    net::UnixStream,
    sync::oneshot,
    time::{sleep, timeout},
};

const SAMPLES: usize = 100;
const TEST_FD: i32 = 198;

unsafe extern "C" {
    fn dup2(old: i32, new: i32) -> i32;
}

struct Shim {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Shim {
    fn start(binary: &std::path::Path, origin: &str, socket: Option<&StdUnixStream>) -> Self {
        Self::start_with_args(binary, origin, socket, &[])
    }

    fn start_with_args(
        binary: &std::path::Path,
        origin: &str,
        socket: Option<&StdUnixStream>,
        args: &[&str],
    ) -> Self {
        // Native discovery rejects this user-owned socket on every platform.
        // Inject it only in the standalone fixture using the same shim engine.
        let injected = socket.map(|_| injected_binary());
        let mut command = Command::new(injected.as_deref().unwrap_or(binary));
        command
            .args(["--server", origin, "mcp"])
            .args(args)
            .env_remove("CHECKLIST_BROKER_FD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(socket) = socket {
            command.env("CHECKLIST_BROKER_FD", TEST_FD.to_string());
            let fd = socket.as_raw_fd();
            assert_ne!(fd, TEST_FD);
            // SAFETY: pre_exec calls dup2 only. The source is kept open until spawn.
            unsafe {
                command.pre_exec(move || {
                    if dup2(fd, TEST_FD) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().expect("start freshly built test shim");
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn exchange(&mut self, request: &Value) -> Value {
        self.send(request);
        self.reply(&request["id"])
    }

    fn reply(&mut self, id: &Value) -> Value {
        let mut line = String::new();
        assert_ne!(
            self.output.read_line(&mut line).unwrap(),
            0,
            "shim returned no reply"
        );
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(&response["id"], id);
        response
    }

    fn send(&mut self, request: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
    }

    fn finish(&mut self) {
        self.input.take();
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "shim exited with {status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("shim did not exit after the local client closed stdin");
    }

    fn rss_kib(&self) -> usize {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &self.child.id().to_string()])
            .output()
            .expect("sample test shim RSS");
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub(super) fn binary() -> PathBuf {
    let path = std::env::var_os("CHECKLIST_5B_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let current = std::env::current_exe().unwrap();
            current
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("checklist")
        });
    assert!(
        path.is_file(),
        "build the Checklist binary or set CHECKLIST_5B_SHIM: {}",
        path.display()
    );
    path
}

fn injected_binary() -> PathBuf {
    let path = std::env::var_os("CHECKLIST_5B_TEST_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            binary()
                .with_file_name("examples")
                .join("checklist-stdio-fixture")
        });
    assert!(
        path.is_file(),
        "build the production-linked synthetic shim and set CHECKLIST_5B_TEST_SHIM: {}",
        path.display()
    );
    path
}

fn initialize(version: &str) -> Value {
    json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{
        "protocolVersion":version,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}
    }})
}

#[test]
fn unsupported_native_context_only_shows_diagnostics() {
    let mut shim = Shim::start(&binary(), "https://example.test", None);
    let reply = shim.exchange(&initialize("2025-03-26"));
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    let tools = shim.exchange(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "service_info");
    let refused = shim.exchange(
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"message_send","arguments":{}
        }}),
    );
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "BROKER_REQUIRED"
    );
    shim.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_shim_forwards_to_https_and_measures_added_round_trip_time() {
    let fixture = forwarding_fixture().await;
    let (child, broker) = StdUnixStream::pair().unwrap();
    let mut shim = Shim::start(&binary(), &fixture.origin, Some(&child));
    drop(child);
    broker.set_nonblocking(true).unwrap();
    let (reader, writer) = UnixStream::from_std(broker).unwrap().into_split();
    let transport = Mcp::new(fixture.session());
    let broker = tokio::spawn(forward_broker(
        reader,
        writer,
        fixture.origin.clone(),
        transport,
    ));

    let init = shim.exchange(&initialize("2025-11-25"));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    shim.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let list = json!({"jsonrpc":"2.0","id":"catalog","method":"tools/list"});
    let reply = shim.exchange(&list);
    assert_eq!(reply["result"]["tools"][0]["name"], "service_info");
    let mut direct = Mcp::new(fixture.session());
    direct.exchange(list).await;

    let timing = measure_round_trips(&mut shim, &mut direct).await;
    shim.finish();
    timeout(Duration::from_secs(5), broker)
        .await
        .unwrap()
        .unwrap();
    print_round_trip_stats(timing);
}

async fn forwarding_fixture() -> Tls {
    Tls::spawn(|_| Router::new().route("/mcp", post(
        |headers: HeaderMap, Json(request): Json<Value>| async move {
            assert!(headers["authorization"].to_str().unwrap().starts_with("Bearer agent.access."));
            assert_eq!(headers["mcp-method"], request["method"].as_str().unwrap());
            let result = if request["method"] == "tools/list" {
                json!({"tools":[{"name":"service_info","annotations":{"readOnlyHint":true}}]})
            } else {
                assert_eq!(headers["mcp-name"], "service_info");
                let data = json!({"connected":true});
                json!({"structuredContent":data,"content":[{"type":"text","text":data.to_string()}]})
            };
            Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
        }
    ))).await
}

async fn forward_broker(
    reader: tokio::net::unix::OwnedReadHalf,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    origin: String,
    mut transport: Mcp,
) {
    let mut lines = AsyncBufReader::new(reader).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(hello, json!({"origin":origin}));
    writer.write_all(b"{\"ready\":true}\n").await.unwrap();
    while let Some(line) = lines.next_line().await.unwrap() {
        let reply = transport
            .exchange(serde_json::from_str(&line).unwrap())
            .await;
        writer
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    }
}

struct RoundTripSamples {
    idle_rss: Vec<usize>,
    direct_times: Vec<i128>,
    shim_times: Vec<i128>,
    added_times: Vec<i128>,
}

async fn measure_round_trips(shim: &mut Shim, direct: &mut Mcp) -> RoundTripSamples {
    let call = |id| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "name":"service_info","arguments":{}
        }})
    };
    for id in 0..10 {
        assert_eq!(direct.exchange(call(id)).await, shim.exchange(&call(id)));
    }
    let mut idle_rss = Vec::new();
    for _ in 0..10 {
        idle_rss.push(shim.rss_kib());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut direct_times = Vec::new();
    let mut shim_times = Vec::new();
    let mut added_times = Vec::new();
    for id in 0..SAMPLES {
        let request = call(id);
        let start = Instant::now();
        let local = shim.exchange(&request);
        let shim_time = start.elapsed().as_micros() as i128;
        let start = Instant::now();
        let remote = direct.exchange(request).await;
        let direct_time = start.elapsed().as_micros() as i128;
        shim_times.push(shim_time);
        direct_times.push(direct_time);
        added_times.push(shim_time - direct_time);
        assert_eq!(local, remote);
    }
    RoundTripSamples {
        idle_rss,
        direct_times,
        shim_times,
        added_times,
    }
}

fn print_round_trip_stats(samples: RoundTripSamples) {
    let RoundTripSamples {
        idle_rss,
        mut direct_times,
        mut shim_times,
        mut added_times,
    } = samples;
    let (direct_p50, direct_p95) = stats(&mut direct_times);
    let (shim_p50, shim_p95) = stats(&mut shim_times);
    let (added_p50, added_p95) = stats(&mut added_times);
    println!(
        "5B shim samples={SAMPLES} idle_rss_kib_min={} idle_rss_kib_max={} direct_us_p50={direct_p50} direct_us_p95={direct_p95} stdio_us_p50={shim_p50} stdio_us_p95={shim_p95} paired_added_us_p50={added_p50} paired_added_us_p95={added_p95}",
        idle_rss.iter().min().unwrap(),
        idle_rss.iter().max().unwrap(),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_reports_the_announced_command_when_the_broker_dies_after_dispatch() {
    broker_disconnect(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_keeps_a_supplied_replay_id_if_the_broker_dies_before_confirming_dispatch() {
    broker_disconnect(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_carries_the_original_call_deadline_through_the_initial_handshake() {
    let (child, broker) = StdUnixStream::pair().unwrap();
    let mut shim = Shim::start_with_args(
        &binary(),
        "https://example.test",
        Some(&child),
        &["--tool-timeout-secs", "5"],
    );
    drop(child);
    broker.set_nonblocking(true).unwrap();
    let socket = AsyncBufReader::new(UnixStream::from_std(broker).unwrap());
    let command = uuid::Uuid::new_v4();
    let host = tokio::spawn(check_initial_deadline(socket, command));

    shim.exchange(&initialize("2025-11-25"));
    let reply = shim.exchange(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"message_send","arguments":{"body":"synthetic message"}
        }}),
    );
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
    assert_unknown(&reply, command);
    shim.finish();
}

async fn check_initial_deadline(mut socket: AsyncBufReader<UnixStream>, command: uuid::Uuid) {
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"origin":"https://example.test"})
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    let ready_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    socket.write_all(b"{\"ready\":true}\n").await.unwrap();
    line.clear();
    socket.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    let deadline = request["broker_deadline_ms"]
        .as_u64()
        .expect("shim call deadline");
    let remaining = u128::from(deadline).saturating_sub(ready_at.as_millis());
    assert!((1_000..3_900).contains(&remaining), "{remaining} ms left");

    let notice = json!({"id":request["id"],"dispatch_command_id":command});
    socket
        .write_all(format!("{notice}\n").as_bytes())
        .await
        .unwrap();
    line.clear();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({
            "id":request["id"], "acknowledged_command_id":command
        })
    );
    // Keep the connection open without a reply so the shim reaches its deadline.
    line.clear();
    assert_eq!(
        socket.read_line(&mut line).await.unwrap(),
        0,
        "expected the shim to close the broker channel after the deadline; got {line:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_slow_initial_handshake_and_catalog_do_not_extend_the_deadline() {
    let handshake = Duration::from_secs(20);
    let catalog = Duration::from_secs(41);
    let (mut shim, fixture, host) = start_deadline_shim(handshake, catalog).await;
    let request = write_call(2);
    let started = Instant::now();
    shim.send(&request);
    timeout(handshake + Duration::from_secs(5), fixture.notified())
        .await
        .expect("broker requested the catalog after its slow handshake");
    let catalog_started = Instant::now();
    let reply = shim.reply(&request["id"]);
    let elapsed = started.elapsed();
    // Leave the original broker and TLS fixture up past the delayed catalog.
    sleep((catalog + Duration::from_millis(250)).saturating_sub(catalog_started.elapsed())).await;
    assert_eq!(fixture.attempts.load(Ordering::Relaxed), 0);
    assert!(elapsed < Duration::from_secs(60), "reply after {elapsed:?}");
    println!("5B 20s handshake + 41s catalog: reply after {elapsed:?}, zero writes");
    let error = &reply["error"];
    assert_eq!(error["code"], -32000);
    assert_eq!(
        error["message"],
        "Checklist broker request timed out before dispatch."
    );
    shim.finish();
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_cancellation_during_catalog_prevents_write_and_keeps_the_channel() {
    let (mut shim, fixture, host) =
        start_deadline_shim(Duration::ZERO, Duration::from_secs(2)).await;
    let request = write_call(2);
    shim.send(&request);
    timeout(Duration::from_secs(5), fixture.notified())
        .await
        .unwrap();
    shim.send(&cancel(&request["id"]));

    // The cancelled request produces no stdio reply. A fresh catalog request
    // must still reach the same verified broker.
    let reply = shim.exchange(&json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}));
    assert_eq!(reply["result"]["tools"][0]["name"], "fixture_write");
    assert_eq!(fixture.attempts.load(Ordering::Relaxed), 0);
    shim.finish();
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
}

async fn start_deadline_shim(
    handshake_delay: Duration,
    catalog_delay: Duration,
) -> (Shim, DeadlineObservation, tokio::task::JoinHandle<()>) {
    let fixture = DeadlineFixture::start(catalog_delay).await;
    let observation = DeadlineObservation {
        attempts: fixture.attempts.clone(),
        catalog_started: fixture.catalog_started.clone(),
    };
    let (child, broker) = StdUnixStream::pair().unwrap();
    let mut shim = Shim::start(&binary(), fixture.origin(), Some(&child));
    drop(child);
    broker.set_nonblocking(true).unwrap();
    let (reader, mut writer) = UnixStream::from_std(broker).unwrap().into_split();
    let mut reader = AsyncBufReader::new(reader);
    let origin = fixture.origin().to_owned();
    let host = tokio::spawn(async move {
        let mut hello = String::new();
        reader.read_line(&mut hello).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&hello).unwrap(),
            json!({"origin":origin})
        );
        sleep(handshake_delay).await;
        fixture.serve(&mut reader, &mut writer).await.unwrap();
    });
    shim.exchange(&initialize("2025-11-25"));
    (shim, observation, host)
}

struct DeadlineObservation {
    attempts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    catalog_started: std::sync::Arc<tokio::sync::Notify>,
}

impl DeadlineObservation {
    async fn notified(&self) {
        self.catalog_started.notified().await;
    }
}

fn write_call(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":"fixture_write","arguments":{}
    }})
}

fn cancel(id: &Value) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}})
}

async fn broker_disconnect(replay: bool) {
    let (child, broker) = StdUnixStream::pair().unwrap();
    let mut shim = Shim::start(&binary(), "https://example.test", Some(&child));
    drop(child);
    broker.set_nonblocking(true).unwrap();
    let (reader, writer) = UnixStream::from_std(broker).unwrap().into_split();
    let command = uuid::Uuid::new_v4();
    let (ack, dispatched) = oneshot::channel();
    let (finish, cancelled) = oneshot::channel();
    let broker = tokio::spawn(disconnect_broker(
        reader, writer, command, replay, ack, cancelled,
    ));

    shim.exchange(&initialize("2025-11-25"));
    let mut args = json!({"project_id":"project-1","body":"synthetic message"});
    if replay {
        args["command_id"] = json!(command);
    }
    let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"message_send","arguments":args
    }});
    shim.send(&request);
    if !replay {
        timeout(Duration::from_secs(5), dispatched)
            .await
            .unwrap()
            .unwrap();
        shim.send(&cancel(&request["id"]));
        finish.send(()).unwrap();
    }
    let reply = shim.reply(&request["id"]);
    broker.await.unwrap();
    assert_unknown(&reply, command);
    args["command_id"] = json!(command);
    let retry = shim.exchange(
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"message_send","arguments":args
        }}),
    );
    assert_unknown(&retry, command);
    let receipt = shim.exchange(
        &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"command_status","arguments":{"command_id":command}
        }}),
    );
    let data = &receipt["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "BROKER_REQUIRED");
    assert!(data.get("command_outcome").is_none());
    shim.finish();
}

async fn disconnect_broker(
    reader: tokio::net::unix::OwnedReadHalf,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    command: uuid::Uuid,
    replay: bool,
    ack: oneshot::Sender<()>,
    cancelled: oneshot::Receiver<()>,
) {
    let mut lines = AsyncBufReader::new(reader).lines();
    assert!(lines.next_line().await.unwrap().is_some());
    writer.write_all(b"{\"ready\":true}\n").await.unwrap();
    let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(request["params"]["name"], "message_send");
    if replay {
        assert_eq!(request["params"]["arguments"]["command_id"], json!(command));
    } else {
        assert!(request["params"]["arguments"].get("command_id").is_none());
        let dispatch = json!({"id":request["id"],"dispatch_command_id":command});
        writer
            .write_all(format!("{dispatch}\n").as_bytes())
            .await
            .unwrap();
        let acknowledgment: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            acknowledgment,
            json!({
                "id":request["id"], "acknowledged_command_id":command
            })
        );
        ack.send(()).unwrap();
        cancelled.await.unwrap();
    }
    // The original upstream attempt may have committed before the channel broke.
}

fn assert_unknown(reply: &Value, command: uuid::Uuid) {
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    assert_eq!(data["command_id"], json!(command));
    assert_eq!(data["command_outcome"], "unknown");
}

fn stats(times: &mut [i128]) -> (i128, i128) {
    times.sort_unstable();
    (
        times[times.len().div_ceil(2) - 1],
        times[(times.len() * 95).div_ceil(100) - 1],
    )
}
