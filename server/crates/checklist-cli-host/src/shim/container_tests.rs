use super::{Channel, container::run_on};
use checklist_client::commands::mcp::channel::{read_value, write_frame};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

const ORIGIN: &str = "https://checklist.example.test";

async fn fake_broker(socket: tokio::net::UnixStream, calls: usize) {
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    assert_eq!(
        read_value(&mut reader).await.unwrap(),
        json!({"origin":ORIGIN})
    );
    write_frame(&mut writer, &json!({"ready":true}))
        .await
        .unwrap();
    for _ in 0..calls {
        let request = read_value(&mut reader).await.unwrap();
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"content":[]}});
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
        let text = lines_in.next_line().await.unwrap().unwrap();
        seen.push(serde_json::from_str::<Value>(&text).unwrap());
    }
    drop(input);
    assert!(lines_in.next_line().await.unwrap().is_none());
    seen
}

/// Serve `requests` on a new container channel and return the lines that came back.
async fn serve(requests: &[(u64, &str)], lines: usize, calls: usize) -> Vec<Value> {
    let (front, back) = tokio::net::UnixStream::pair().unwrap();
    let (provider_in, shim_in) = duplex(64 * 1024);
    let (shim_out, provider_out) = duplex(64 * 1024);
    let channel = Channel::from_container_stream(front, ORIGIN);
    let requests = provider(provider_in, provider_out, requests, lines);
    let shim = run_on(channel, 30, shim_in, shim_out);
    let (seen, served, ()) = tokio::join!(requests, shim, fake_broker(back, calls));
    served.unwrap();
    seen
}

#[tokio::test]
async fn container_channel_asks_for_the_tool_list_once_after_the_first_call() {
    let requests = [(1, "initialize"), (2, "tools/call"), (3, "tools/call")];
    let seen = serve(&requests, 4, 2).await;
    assert_eq!(
        seen[0]["result"]["capabilities"]["tools"],
        json!({"listChanged":true})
    );
    assert!(seen[0]["result"]["capabilities"].get("resources").is_none());
    assert_eq!(seen[1]["id"], 2);
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
    assert_eq!(seen[3]["id"], 3);
}

/// A shim that reconnects after a host restart brings a client that finished
/// `initialize` with the earlier host. The new channel serves it without one.
#[tokio::test]
async fn container_channel_serves_a_client_that_initialized_earlier() {
    let seen = serve(&[(7, "tools/list"), (8, "tools/call")], 3, 2).await;
    assert_eq!(seen[0]["id"], 7);
    assert!(seen[0].get("result").is_some(), "{}", seen[0]);
    assert_eq!(seen[1]["id"], 8);
    assert!(seen[1].get("result").is_some(), "{}", seen[1]);
    assert_eq!(seen[2]["method"], "notifications/tools/list_changed");
}
