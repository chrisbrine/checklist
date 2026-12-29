use checklist_client::commands::{
    Error,
    events::{self, Sse},
};
use serde::Deserialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use uuid::Uuid;

#[derive(Deserialize)]
struct HintPayload {
    recipient_session_id: Uuid,
    message_id: Uuid,
}

fn decode_hint(data: &str) -> Result<HintPayload, Error> {
    let hint: HintPayload =
        serde_json::from_str(data).map_err(|_| Error::Protocol("invalid delivery hint"))?;
    events::check_delivery_hint_ids(hint.recipient_session_id, hint.message_id)?;
    Ok(hint)
}

#[tokio::test]
async fn next_delivery_hint_validates_checkpoints_ready_and_payload_ids() {
    let cp = "a".repeat(59);
    let recipient = Uuid::new_v4();
    let message = Uuid::new_v4();
    let body = format!(
        "event: ready\nid: {cp}\ndata: {{}}\n\n\
         event: delivery\nid: {cp}\ndata: {{\"recipient_session_id\":\"{recipient}\",\"message_id\":\"{message}\"}}\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut drain = [0u8; 512];
        drop(stream.read(&mut drain).await);
        let len = body.len();
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        drop(stream.shutdown().await);
    });
    let _ = rustls::crypto::ring::default_provider().install_default();
    let resp = reqwest::Client::new()
        .get(format!("http://{addr}/hints"))
        .send()
        .await
        .unwrap();
    let mut sse = Sse::new(resp, 1024).unwrap();
    let first = events::next_delivery_hint(&mut sse, decode_hint)
        .await
        .unwrap()
        .unwrap();
    assert!(first.hint.is_none());
    assert_eq!(first.checkpoint, cp);
    let second = events::next_delivery_hint(&mut sse, decode_hint)
        .await
        .unwrap()
        .unwrap();
    let hint = second.hint.unwrap();
    assert_eq!(hint.recipient_session_id, recipient);
    assert_eq!(hint.message_id, message);
    assert_eq!(second.checkpoint, cp);
    assert!(!events::valid_delivery_hint_checkpoint("short"));
    assert!(events::valid_delivery_hint_checkpoint(&cp));
}
