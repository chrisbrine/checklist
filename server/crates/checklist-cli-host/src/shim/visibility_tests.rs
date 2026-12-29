//! CL-723: verify shim `initialize` delivers shared instructions once, suppresses
//! obsolete challenge-proof guidance on container Codex and post-binding channels, and
//! keeps `tools/list` free of repeated instruction blocks.

use super::initialize;
use crate::shim::{
    Channel,
    container::{run_on, socket_pairs},
    stream::{LocalStream, split_stream, stream_pair},
    to_stderr,
};
use checklist_client::commands::mcp::{
    CATALOG_CHANGED,
    channel::{read_value, write_frame},
    instructions::session_instructions,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::time::{Duration, timeout};

const ORIGIN: &str = "https://checklist.example.test";
const WAIT: Duration = Duration::from_secs(10);

fn init_reply(channel: Option<&Channel>, reconnects: bool) -> Value {
    let req = json!({"params":{"protocolVersion":"2025-11-25"}});
    initialize(&req, json!(1), &mut false, channel, reconnects).unwrap()
}

#[tokio::test]
async fn container_codex_and_ordinary_channels_suppress_obsolete_proof_instructions() {
    for shared_codex in [false, true] {
        let (sock, _peer) = stream_pair().unwrap();
        let channel = Channel::from_container_stream(sock, ORIGIN, shared_codex);
        let reply = init_reply(Some(&channel), false);
        let text = reply["result"]["instructions"].as_str().unwrap();
        assert_eq!(text.len(), 726, "shared_codex={shared_codex}");
        assert!(!text.contains("checklist_conversation_proof"));
        assert_eq!(
            reply["result"]["capabilities"]["tools"],
            json!({"listChanged": true})
        );
    }
}

#[tokio::test]
async fn only_pending_before_binding_and_shared_challenge_channels_include_proof_steps() {
    let (sock, _peer) = stream_pair().unwrap();
    let mut channel = Channel::from_verified_stream(sock, ORIGIN);
    assert_eq!(
        init_reply(Some(&channel), false)["result"]["instructions"],
        session_instructions(false)
    );

    channel.pending_proof = true;
    assert_eq!(
        init_reply(Some(&channel), false)["result"]["instructions"],
        session_instructions(true)
    );
    channel.pending_proof = false;
    assert_eq!(
        init_reply(Some(&channel), false)["result"]["instructions"],
        session_instructions(false)
    );

    channel.shared_proof = true;
    channel.challenge_proof = true;
    assert_eq!(
        init_reply(Some(&channel), false)["result"]["instructions"],
        session_instructions(true)
    );
}

async fn mock_shared_broker(sock: LocalStream) {
    let (r, mut w) = split_stream(sock);
    let mut r = BufReader::new(r);
    assert_eq!(read_value(&mut r).await.unwrap(), json!({"origin": ORIGIN}));
    write_frame(&mut w, &json!({"ready": true})).await.unwrap();

    let list1 = read_value(&mut r).await.unwrap();
    let pre = json!({"jsonrpc":"2.0","id":list1["id"],"result":{"tools":[
        {"name":"service_info","description":"Work: Status.","inputSchema":{"type":"object"}}
    ]}});
    write_frame(&mut w, &pre).await.unwrap();

    let call = read_value(&mut r).await.unwrap();
    let mut reply = json!({"jsonrpc":"2.0","id":call["id"],"result":{"isError":false,
        "content":[{"type":"text","text":"{}"}],"structuredContent":{}}});
    reply[CATALOG_CHANGED] = json!(true);
    write_frame(&mut w, &reply).await.unwrap();

    let list2 = read_value(&mut r).await.unwrap();
    let post = json!({"jsonrpc":"2.0","id":list2["id"],"result":{"tools":[
        {"name":"service_info","description":"Work: Status.","inputSchema":{"type":"object"}},
        {"name":"task_context","description":"Work: Read ticket.","inputSchema":{"type":"object"}}
    ]}});
    write_frame(&mut w, &post).await.unwrap();
}

async fn run_codex_client(mut client_in: DuplexStream, client_out: DuplexStream) -> Vec<Value> {
    let frames = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"service_info","arguments":{},"_meta":{"threadId":"11111111-2222-4333-8444-555555555555"}
        }}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}),
    ];
    for frame in frames {
        client_in
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }
    drop(client_in);
    let mut lines = BufReader::new(client_out).lines();
    let mut seen = Vec::new();
    while let Some(line) = timeout(WAIT, lines.next_line()).await.unwrap().unwrap() {
        seen.push(serde_json::from_str::<Value>(&line).unwrap());
    }
    seen
}

#[tokio::test]
async fn shared_codex_stdio_delivers_instructions_once_and_notifies_catalog_changes() {
    let (connect, mut backs) = socket_pairs(ORIGIN, true);
    let (client_in, shim_in) = duplex(64 * 1024);
    let (shim_out, client_out) = duplex(64 * 1024);

    let broker = async move { mock_shared_broker(backs.recv().await.unwrap()).await };
    let (seen, served, ()) = tokio::join!(
        run_codex_client(client_in, client_out),
        run_on(connect, (30, to_stderr()), shim_in, shim_out),
        broker
    );
    served.unwrap();
    assert_eq!(seen.len(), 5);
    assert_eq!(
        seen[0]["result"]["instructions"],
        session_instructions(false)
    );
    assert_eq!(seen[1]["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(seen[3]["method"], "notifications/tools/list_changed");
    let post_tools = seen[4]["result"]["tools"].as_array().unwrap();
    assert_eq!(post_tools.len(), 2);
    for tool in post_tools {
        let desc = tool["description"].as_str().unwrap();
        assert!(!desc.contains("Checklist coordinates project-scoped"));
        assert!(!desc.contains("checklist_conversation_proof"));
    }
}
