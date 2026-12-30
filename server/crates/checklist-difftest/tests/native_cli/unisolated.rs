use serde_json::{Value, json};
use std::{os::unix::fs::MetadataExt, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    process::Command,
    time::timeout,
};
use uuid::Uuid;

#[path = "source_dispatch.rs"]
mod source_dispatch;

#[checklist_test_pg::pg_test]
async fn shared_host_socket_has_no_worker_catalog_or_claim_access() {
    let Some(shim) = std::env::var_os("CHECKLIST_5B_SHIM") else {
        eprintln!("shared-host fixture needs the disposable gate's Checklist executable");
        return;
    };
    let Some(root) = std::env::var_os("CHECKLIST_6A_SCRATCH") else {
        eprintln!("shared-host fixture needs the disposable gate's scratch");
        return;
    };
    let socket = Path::new(&root).join(format!("6a-{}.sock", Uuid::new_v4()));
    let sibling = UnixListener::bind(&socket).expect("untrusted sibling fixture socket");
    assert_ne!(
        std::fs::metadata(&socket).unwrap().uid(),
        0,
        "fixture peer must be unprivileged"
    );
    let mut child = spawn_shim(&shim, &socket);
    let input = child.stdin.take().expect("shim input");
    let output = BufReader::new(child.stdout.take().expect("shim output")).lines();
    let steps = [
        ("initialize", json!({"protocolVersion":"2025-11-25"})),
        ("tools/list", json!({})),
        (
            "tools/call",
            json!({"name":"work_claim","arguments":{"task_id":"synthetic-ticket"}}),
        ),
    ];
    timeout(
        Duration::from_secs(8),
        run_unisolated_exchange(sibling, input, output, &steps, &mut child),
    )
    .await
    .expect("shared-host diagnostic deadline");
}

async fn run_unisolated_exchange(
    sibling: UnixListener,
    mut input: tokio::process::ChildStdin,
    mut output: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    steps: &[(&str, Value)],
    child: &mut tokio::process::Child,
) {
    let (mut connected, _) = sibling
        .accept()
        .await
        .expect("shim reached the sibling socket");
    assert_eq!(
        connected.read(&mut [0]).await.expect("observe shim close"),
        0,
        "the shim must refuse the socket's non-root peer before reading a prelude"
    );
    for (id, (method, params)) in steps.iter().enumerate() {
        let request = json!({"id":id,"jsonrpc":"2.0","method":method,"params":params});
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("send fixture MCP request");
        let line = output.next_line().await.expect("read MCP line");
        let reply: Value =
            serde_json::from_str(&line.expect("shim still available")).expect("MCP envelope");
        assert_eq!(reply["id"], id);
        assert_restricted_reply(method, &reply);
    }
    drop(input);
    assert!(child.wait().await.expect("reap shim").success());
}

fn assert_restricted_reply(method: &str, reply: &Value) {
    match method {
        "initialize" => assert!(
            reply["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("verified conversation")
        ),
        "tools/list" => {
            assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 1);
            assert_eq!(reply["result"]["tools"][0]["name"], "service_info");
        }
        _ => {
            assert_eq!(reply["result"]["isError"], true);
            assert_eq!(
                reply["result"]["structuredContent"]["error"]["code"],
                "BROKER_REQUIRED"
            );
        }
    }
}

fn spawn_shim(shim: &std::ffi::OsStr, socket: &Path) -> tokio::process::Child {
    Command::new(shim)
        .env_clear()
        .arg("provider-channel")
        .arg(socket)
        .arg("https://127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("run the shim in the disposable container")
}
