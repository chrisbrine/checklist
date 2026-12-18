use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn test_client() -> Client {
    server_client(&Trust::Platform, false, Some(Duration::from_secs(5))).unwrap()
}

#[test]
fn read_only_mcp_post_and_capacity_bounds() {
    let c = test_client();
    let post = |p, b: &'static str| {
        c.post(format!("http://127.0.0.1:1{p}"))
            .body(b)
            .build()
            .unwrap()
    };
    let tools = r#"{"method":"tools/list"}"#;
    let list = r#"{"method":"tools/call","params":{"name":"task_list"}}"#;
    let create = r#"{"method":"tools/call","params":{"name":"task_create"}}"#;
    assert!(is_read_only_mcp_post(&post("/mcp", tools)));
    assert!(is_read_only_mcp_post(&post("/mcp", list)));
    assert!(!is_read_only_mcp_post(&post("/mcp", create)));
    assert!(!is_read_only_mcp_post(&post(
        "/v1/commands/task_list",
        list
    )));
    let hdr = |n, b: &'static str| {
        c.post("http://127.0.0.1:1/mcp")
            .header("mcp-method", "tools/call")
            .header("mcp-name", n)
            .body(b)
            .build()
            .unwrap()
    };
    assert!(is_retryable_request(&hdr("task_context", "{not-parsed")));
    assert!(is_retryable_request(&hdr("work_submit_prepare", "{")));
    assert!(is_retryable_request(&hdr("work_validate", "{")));
    assert!(is_retryable_request(&hdr("review_prepare_assessment", "{")));
    assert!(!is_retryable_request(&hdr("task_create", "{}")));
    let get = c.get("http://127.0.0.1:1/v1/projects").build().unwrap();
    assert!(is_retryable_request(&get) && !is_retryable_request(&post("/v1/commands/x", "")));
    assert_eq!(bounded_json_capacity(None).unwrap(), 0);
    assert_eq!(bounded_json_capacity(Some(4096)).unwrap(), 4096);
    assert_eq!(
        bounded_json_capacity(Some(FRAME_BYTES as u64)).unwrap(),
        INITIAL_JSON_RESERVE
    );
    assert!(bounded_json_capacity(Some(FRAME_BYTES as u64 + 1)).is_err());
}

#[tokio::test]
async fn read_json_handles_chunked_and_presized_responses() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/test", listener.local_addr().unwrap());
    let server = tokio::spawn(serve_two_chunks(listener));
    let resp = send(test_client().get(url)).await.unwrap();
    assert_eq!(
        read_json(resp).await.unwrap(),
        json!({"part": "two-chunks"})
    );
    server.await.unwrap();
}

async fn serve_two_chunks(listener: TcpListener) {
    let (mut s, _) = listener.accept().await.unwrap();
    let _ = s.read(&mut [0_u8; 1024]).await.unwrap();
    let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 21\r\n\r\n{\"part\":";
    s.write_all(head).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    s.write_all(b"\"two-chunks\"}").await.unwrap();
}

async fn assert_post_ok(client: &Client, url: &str, body: &Value) {
    let req = with_json(client.post(url), body).unwrap();
    let val = read_json(send(req).await.unwrap()).await.unwrap();
    assert_eq!(val, json!({"ok": true}));
    tokio::time::sleep(Duration::from_millis(25)).await;
}

#[tokio::test]
async fn send_retries_read_only_mcp_post_and_skips_write_retry_after_stale_keepalive() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(reply_and_close_twice(listener));
    let client = test_client();
    let read =
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_list"}});
    assert_post_ok(&client, &url, &read).await;
    assert_post_ok(&client, &url, &read).await;
    let write =
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_create"}});
    let w = client
        .post(&url)
        .header("mcp-method", "tools/call")
        .header("mcp-name", "task_create");
    assert_eq!(
        send(with_json(w, &write).unwrap()).await.unwrap_err(),
        Error::Network
    );
    server.await.unwrap();
}

async fn reply_and_close_twice(listener: TcpListener) {
    for _ in 0..2 {
        let (mut s, _) = listener.accept().await.unwrap();
        let _ = s.read(&mut [0_u8; 1024]).await.unwrap();
        let ok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        s.write_all(ok).await.unwrap();
    }
}
