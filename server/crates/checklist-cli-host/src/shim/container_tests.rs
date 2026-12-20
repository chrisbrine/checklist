use super::{
    Channel,
    container::{Connect, run_diagnostics_on, run_on, serve_connections, socket_pairs},
};
use checklist_client::commands::mcp::{
    CATALOG_CHANGED,
    channel::{read_value, write_frame},
};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex,
};
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};
use tokio::time::{Duration, Instant, sleep_until, timeout};

const ORIGIN: &str = "https://checklist.example.test";
const LINE_WAIT: Duration = Duration::from_secs(10);

/// Read the shim's hello on a broker connection and admit it.
async fn admitted(socket: UnixStream) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    assert_eq!(
        read_value(&mut reader).await.unwrap(),
        json!({"origin":ORIGIN})
    );
    write_frame(&mut writer, &json!({"ready":true}))
        .await
        .unwrap();
    (reader, writer)
}

/// A broker that answers `tools/list` with a list and each call with `isError`, and,
/// when marked, adds the mark of a changed tool list.
async fn fake_broker(socket: UnixStream, replies: &[(bool, bool)]) {
    let (mut reader, mut writer) = admitted(socket).await;
    for (error, marked) in replies {
        let request = read_value(&mut reader).await.unwrap();
        let result = if request["method"] == "tools/list" {
            json!({"tools":[]})
        } else {
            json!({"content":[],"isError":error})
        };
        let mut reply = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        if *marked {
            reply[CATALOG_CHANGED] = json!(true);
        }
        write_frame(&mut writer, &reply).await.unwrap();
    }
}

fn line(id: u64, method: &str) -> String {
    let params = match method {
        "initialize" => json!({"protocolVersion":"2025-11-25"}),
        _ => json!({"name":"service_info","arguments":{}}),
    };
    format!(
        "{}\n",
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
    )
}

/// The provider side: the requests, then `lines` lines back, then end of output.
async fn provider(
    mut input: DuplexStream,
    output: DuplexStream,
    requests: &[(u64, &str)],
    lines: usize,
) -> Vec<Value> {
    for (id, method) in requests {
        input.write_all(line(*id, method).as_bytes()).await.unwrap();
    }
    let mut lines_in = BufReader::new(output).lines();
    let mut seen = Vec::new();
    while seen.len() < lines {
        // A missing line fails the test instead of holding it open.
        let next = timeout(LINE_WAIT, lines_in.next_line()).await;
        let text = next
            .unwrap_or_else(|_| panic!("line {} did not arrive: {seen:?}", seen.len()))
            .unwrap()
            .unwrap();
        seen.push(serde_json::from_str::<Value>(&text).unwrap());
    }
    drop(input);
    assert!(lines_in.next_line().await.unwrap().is_none());
    seen
}

/// Serve `requests` on a new container channel and return the lines that came back.
async fn serve(requests: &[(u64, &str)], lines: usize, replies: &[(bool, bool)]) -> Vec<Value> {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let (provider_in, shim_in) = duplex(64 * 1024);
    let (shim_out, provider_out) = duplex(64 * 1024);
    let requests = provider(provider_in, provider_out, requests, lines);
    let shim = run_on(connect, 30, shim_in, shim_out);
    let broker = async { fake_broker(backs.recv().await.unwrap(), replies).await };
    let (seen, served, ()) = tokio::join!(requests, shim, broker);
    served.unwrap();
    seen
}

#[tokio::test]
async fn container_channel_asks_for_the_tool_list_after_a_marked_reply_only() {
    let requests = [(1, "initialize"), (2, "tools/call"), (3, "tools/call")];
    let seen = serve(&requests, 4, &[(false, true), (false, false)]).await;
    assert_eq!(
        seen[0]["result"]["capabilities"]["tools"],
        json!({"listChanged":true})
    );
    assert!(seen[0]["result"]["capabilities"].get("resources").is_none());
    assert_eq!(seen[1]["id"], 2);
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
    assert_eq!(seen[3]["id"], 3);
}

#[tokio::test]
async fn container_channel_sends_one_notice_for_each_marked_reply_and_strips_the_mark() {
    let requests = [(1, "tools/call"), (2, "tools/call"), (3, "tools/call")];
    let replies = [(true, true), (false, false), (false, true)];
    let seen = serve(&requests, 5, &replies).await;
    assert_eq!(seen[0]["result"]["isError"], true);
    assert_eq!(seen[1]["method"], "notifications/tools/list_changed");
    assert_eq!(seen[2]["id"], 2);
    assert_eq!(seen[3]["id"], 3);
    assert_eq!(seen[4]["method"], "notifications/tools/list_changed");
    assert!(seen.iter().all(|line| line.get(CATALOG_CHANGED).is_none()));
}

/// The Mac broker in Local mode never marks its replies. Its channel still asks for
/// the tool list once, after the first successful call, and not after a list.
#[tokio::test]
async fn unmarked_channel_asks_for_the_tool_list_after_the_first_successful_call() {
    let requests = [
        (1, "tools/list"),
        (2, "tools/call"),
        (3, "tools/call"),
        (4, "tools/call"),
    ];
    let replies = [
        (false, false),
        (true, false),
        (false, false),
        (false, false),
    ];
    let seen = serve(&requests, 5, &replies).await;
    assert_eq!(seen[0]["id"], 1);
    assert_eq!(seen[1]["result"]["isError"], true);
    assert_eq!(seen[2]["id"], 3);
    assert_eq!(seen[3]["method"], "notifications/tools/list_changed");
    assert_eq!(seen[4]["id"], 4);
}

/// A shim that reconnects after a host restart brings a client that finished
/// `initialize` with the earlier host. The new channel serves it without one.
#[tokio::test]
async fn container_channel_serves_a_client_that_initialized_earlier() {
    let replies = [(false, false), (false, true)];
    let seen = serve(&[(7, "tools/list"), (8, "tools/call")], 3, &replies).await;
    assert_eq!(seen[0]["id"], 7);
    assert!(seen[0].get("result").is_some(), "{}", seen[0]);
    assert_eq!(seen[1]["id"], 8);
    assert!(seen[1].get("result").is_some(), "{}", seen[1]);
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
}

#[tokio::test]
async fn threadless_container_discovers_only_local_diagnostics() {
    let (provider_in, shim_in) = duplex(4096);
    let (shim_out, provider_out) = duplex(4096);
    let requests = [(1, "initialize"), (2, "tools/list"), (3, "tools/call")];
    let client = provider(provider_in, provider_out, &requests, 3);
    let (seen, served) = tokio::join!(client, run_diagnostics_on(shim_in, shim_out));
    served.unwrap();
    assert!(seen[0]["result"]["protocolVersion"].is_string());
    let tools = seen[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "service_info");
    assert_eq!(seen[2]["result"]["structuredContent"]["connected"], false);
}

#[tokio::test]
async fn shared_container_rejects_duplicate_thread_metadata_before_the_broker() {
    let (connect, _backs) = socket_pairs(ORIGIN, true);
    let (mut provider_in, shim_in) = duplex(4096);
    let (shim_out, provider_out) = duplex(4096);
    let client = async move {
        provider_in.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":{"threadId":"11111111-2222-4333-8444-555555555555","threadId":"66666666-7777-4888-8999-aaaaaaaaaaaa"}}}"#).await.unwrap();
        provider_in.write_all(b"\n").await.unwrap();
        let reply = read_value(&mut BufReader::new(provider_out)).await.unwrap();
        assert_eq!(reply["error"]["code"], -32700);
    };
    let ((), served) = tokio::join!(client, run_on(connect, 30, shim_in, shim_out));
    served.unwrap();
}

/// CL-638: an ordinary container channel gets no conversation-proof steps; a channel
/// that still needs a proof (Mac pending or a shared Codex channel) does.
#[tokio::test]
async fn initialize_shows_proof_steps_only_on_a_channel_that_needs_them() {
    let instructions = |channel: Option<&Channel>| {
        let request = json!({"params":{"protocolVersion":"2025-11-25"}});
        let reply = super::initialize(&request, json!(1), &mut false, channel, false).unwrap();
        reply["result"]["instructions"].as_str().unwrap().to_owned()
    };
    let (socket, _peer) = tokio::net::UnixStream::pair().unwrap();
    let mut channel = Channel::from_container_stream(socket, ORIGIN, false);
    assert!(!instructions(Some(&channel)).contains("checklist_conversation_proof"));
    assert!(!instructions(None).contains("checklist_conversation_proof"));
    channel.shared_proof = true;
    assert!(instructions(Some(&channel)).contains("checklist_conversation_proof"));
    channel.shared_proof = false;
    channel.pending_proof = true;
    assert!(instructions(Some(&channel)).contains("checklist_conversation_proof"));
}

async fn next(lines: &mut Lines<BufReader<DuplexStream>>) -> Value {
    let line = timeout(LINE_WAIT, lines.next_line()).await;
    serde_json::from_str(&line.expect("a line in time").unwrap().unwrap()).unwrap()
}

/// CL-742: a reply that is ready only at the end of its 2 s request window (the broker
/// never answered) still reaches a client that reads after that deadline, through a pipe
/// too small for it, and the channel keeps serving. Before CL-742 the write used the
/// expired request deadline, so the shim ended with `Elapsed` and closed the transport.
#[tokio::test]
async fn a_late_reply_reaches_a_client_that_reads_after_the_request_deadline() {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let (mut provider_in, shim_in) = duplex(4096);
    let (shim_out, provider_out) = duplex(64);
    let start = Instant::now();
    let broker = async move {
        let (mut reader, _writer) = admitted(backs.recv().await.unwrap()).await;
        assert_eq!(read_value(&mut reader).await.unwrap()["id"], 1);
        assert!(
            read_value(&mut reader).await.is_err(),
            "the shim drops the pair"
        );
    };
    let client = async move {
        provider_in
            .write_all(line(1, "tools/call").as_bytes())
            .await
            .unwrap();
        sleep_until(start + Duration::from_millis(2500)).await;
        let mut lines = BufReader::new(provider_out).lines();
        let late = next(&mut lines).await;
        assert!(late.to_string().contains("CHECKLIST_UNAVAILABLE"), "{late}");
        provider_in
            .write_all(line(2, "ping").as_bytes())
            .await
            .unwrap();
        assert_eq!(
            next(&mut lines).await,
            json!({"jsonrpc":"2.0","id":2,"result":{}})
        );
        drop(provider_in);
        assert!(lines.next_line().await.unwrap().is_none());
    };
    let shim = run_on(connect, 2, shim_in, shim_out);
    let (served, (), ()) = tokio::join!(shim, client, broker);
    served.unwrap();
}

/// CL-742: after a lost broker exchange the front end answers that call with
/// `CHECKLIST_UNAVAILABLE`, serves the next call on a new broker connection and asks the
/// client to list the tools again. Before CL-742 every later call got `BROKER_REQUIRED`.
#[tokio::test]
async fn container_channel_connects_again_after_a_lost_broker_exchange() {
    let (connect, mut backs) = socket_pairs(ORIGIN, false);
    let (mut provider_in, shim_in) = duplex(4096);
    let (shim_out, provider_out) = duplex(64 * 1024);
    let brokers = async move {
        let (mut first, _writer) = admitted(backs.recv().await.unwrap()).await;
        assert_eq!(read_value(&mut first).await.unwrap()["id"], 1);
        fake_broker(backs.recv().await.unwrap(), &[(false, false)]).await;
        assert!(
            read_value(&mut first).await.is_err(),
            "the lost pair is closed"
        );
    };
    let client = async move {
        let mut lines = BufReader::new(provider_out).lines();
        provider_in
            .write_all(line(1, "tools/call").as_bytes())
            .await
            .unwrap();
        let lost = next(&mut lines).await;
        assert!(lost.to_string().contains("CHECKLIST_UNAVAILABLE"), "{lost}");
        provider_in
            .write_all(line(2, "tools/call").as_bytes())
            .await
            .unwrap();
        let served = next(&mut lines).await;
        assert_eq!(
            (served["id"].clone(), served["result"]["isError"].clone()),
            (json!(2), json!(false))
        );
        assert_eq!(
            next(&mut lines).await["method"],
            "notifications/tools/list_changed"
        );
        drop(provider_in);
        assert!(lines.next_line().await.unwrap().is_none());
    };
    let shim = run_on(connect, 2, shim_in, shim_out);
    let (served, (), ()) = tokio::join!(shim, client, brokers);
    served.unwrap();
}

/// Take a new connection whose front end sends `id` first.
async fn queue(connect: &mut Connect, id: u8) -> std::io::Result<Channel> {
    let mut front = connect()?;
    front.output.write_u8(id).await?;
    Ok(front)
}

/// CL-742: the broker side serves only the newest waiting connection (the front end
/// dropped the older ones), goes on while `serve` allows it and ends when it does not.
#[tokio::test]
async fn the_broker_side_serves_the_newest_connection_until_the_channel_ends() {
    let (mut connect, connections) = socket_pairs(ORIGIN, false);
    let mut fronts = Vec::new();
    for id in 0..3 {
        fronts.push(queue(&mut connect, id).await.unwrap());
    }
    let mut served = Vec::new();
    let brokers = serve_connections(connections, async |mut connection: UnixStream| {
        served.push(connection.read_u8().await?);
        fronts.push(queue(&mut connect, 3).await?);
        Ok(served.len() < 2)
    });
    timeout(LINE_WAIT, brokers).await.unwrap().unwrap();
    assert_eq!(served, [2, 3]);
}
