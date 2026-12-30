use super::*;
pub(super) async fn serve(socket: TcpStream, acceptor: TlsAcceptor, mock: Arc<Mutex<Mock>>) {
    let Ok(tls) = acceptor.accept(socket).await else {
        return;
    };
    let service = service_fn(move |req: Request<Incoming>| {
        let mock = mock.clone();
        async move {
            let (parts, body) = req.into_parts();
            let bytes = Limited::new(body, 65536)
                .collect()
                .await
                .ok()
                .map(|b| b.to_bytes())
                .unwrap_or_default();
            let fields = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let conflict = parts
                .headers
                .get("last-event-id")
                .is_some_and(|id| id == "expired");
            let reply = mock.lock().expect("fixture").route(parts, fields);
            let mut builder = Response::builder().header("Cache-Control", "no-store");
            let (mime, body) = match reply {
                Ok(Some(value)) => ("application/json", value.to_string()),
                Ok(None) if conflict => {
                    builder = builder.status(409);
                    ("application/json", r#"{"error":{"code":"CURSOR_RESET"}}"#.into())
                }
                Ok(None) => (
                    "text/event-stream",
                    concat!("event: ready\nid: smoke\ndata: {}\n\n",
                           "event: change\nid: next\ndata: {\"project_id\":\"desktop-smoke\",\"entity_kind\":\"request\",\"kind\":\"human_request_created\",\"entity_id\":\"ask\"}\n\n").into(),
                ),
                Err(_) => {
                    builder = builder.status(403);
                    ("application/json", "{}".into())
                }
            };
            Ok::<_, Infallible>(
                builder
                    .header("Content-Type", mime)
                    .body(Full::new(Bytes::from(body)))
                    .unwrap(),
            )
        }
    });
    let _ = http1::Builder::new()
        .serve_connection(TokioIo::new(tls), service)
        .await;
}
