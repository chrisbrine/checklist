use super::{BLOCK, CHUNK, ServerTestChild};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use checklist_api::base::limits::{
    DOCUMENT_FRAME_BYTES, JSON_DEPTH, ORDINARY_FRAME_BYTES, ORDINARY_OUTPUT_BYTES, PART_BYTES,
    STORED_ENVELOPE_BYTES, STORED_ENVELOPE_PARTS,
};
use checklist_server::base::{
    framing::{FrameBudget, FrameError, FrameKind},
    parts::StoredParts,
};
use futures_util::{StreamExt, stream};
use std::{convert::Infallible, sync::Arc, time::Duration};

pub(super) async fn rejects_encoding_and_declared_length_before_reading() {
    let budget = FrameBudget::default();
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::Encoding)
    );
    headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("1048577"));
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    headers.insert(
        header::TRANSFER_ENCODING,
        HeaderValue::from_static("chunked"),
    );
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::Length)
    );
}

pub(super) async fn checks_total_frame_bytes_and_json_depth() {
    let budget = FrameBudget::default();
    let headers = HeaderMap::new();
    for (kind, limit) in [
        (FrameKind::Ordinary, ORDINARY_FRAME_BYTES),
        (FrameKind::Document, DOCUMENT_FRAME_BYTES),
    ] {
        let exact = budget
            .receive(&headers, string_frame(limit), kind)
            .await
            .unwrap();
        assert_eq!(exact.as_bytes().len(), limit);
        drop(exact);
        assert_eq!(
            budget
                .receive(&headers, string_frame(limit + 1), kind)
                .await
                .err(),
            Some(FrameError::TooLarge)
        );
    }

    let nested = |depth| Body::from("[".repeat(depth) + "0" + &"]".repeat(depth));
    assert!(
        budget
            .receive(&headers, nested(JSON_DEPTH), FrameKind::Ordinary)
            .await
            .is_ok()
    );
    assert_eq!(
        budget
            .receive(&headers, nested(JSON_DEPTH + 1), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    let dense = Body::from("[".to_owned() + &"0,".repeat(200_000) + "0]");
    assert_eq!(
        budget
            .receive(&headers, dense, FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    for malformed in ["[}", "{}false", "\"unterminated"] {
        assert_eq!(
            budget
                .receive(&headers, Body::from(malformed), FrameKind::Ordinary)
                .await
                .err(),
            Some(FrameError::Json)
        );
    }
}

pub(super) async fn frame_validation_and_typed_decode_agree_on_escaped_unicode() {
    let budget = FrameBudget::default();
    for (json, valid) in [
        (r#"["\u00E9","\uD83D\uDE00"]"#, true),
        (r#"["\uD800"]"#, false),
        (r#"["\uDC00"]"#, false),
        (r#"["\uD800\u0000"]"#, false),
    ] {
        let typed = axum::Json::<Vec<String>>::from_bytes(json.as_bytes());
        let admitted = budget
            .receive(&HeaderMap::new(), Body::from(json), FrameKind::Ordinary)
            .await;
        assert_eq!(typed.is_ok(), valid, "{json}");
        assert_eq!(admitted.is_ok(), valid, "{json}");
    }

    for json in [r#"{"\uD800": null}"#, r#"{"key":[{"inner":"\uDC00"}]}"#] {
        assert!(matches!(
            budget
                .receive(&HeaderMap::new(), Body::from(json), FrameKind::Ordinary)
                .await,
            Err(FrameError::Json)
        ));
    }
}

pub(super) async fn shared_decoded_bytes_exhaust_before_document_slots() {
    let budget = FrameBudget::default();
    let document = HeaderMap::from_iter([(
        header::CONTENT_LENGTH,
        HeaderValue::from(DOCUMENT_FRAME_BYTES),
    )]);
    let frame = Arc::new(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document,
            )
            .await
            .unwrap(),
    );
    let retained = frame.clone().decode::<String>().unwrap();
    assert_eq!(retained.len(), DOCUMENT_FRAME_BYTES - 2);
    assert!(matches!(
        frame.clone().decode::<String>(),
        Err(FrameError::Busy)
    ));
    drop(frame);
    assert!(matches!(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await,
        Err(FrameError::Busy)
    ));
    let small = HeaderMap::from_iter([(header::CONTENT_LENGTH, HeaderValue::from_static("4"))]);
    let tiny = budget
        .receive(&small, Body::from("null"), FrameKind::Document)
        .await
        .unwrap();
    let other = budget
        .receive(&small, Body::from("null"), FrameKind::Document)
        .await
        .unwrap();
    assert_eq!(tiny.as_bytes(), other.as_bytes());
    drop(retained);
    assert!(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await
            .is_ok()
    );
}

pub(super) fn stored_parts_enforce_count_order_length_digest_and_decode_budget() {
    let budget = FrameBudget::default();
    let sha = parse_hash("74234e98afe7498fb5daf1f36ac2d78acc339464f950703b8c019892f982b90b");
    let begin = |count| StoredParts::begin(budget.clone(), 4, count, sha).unwrap();
    let assembled = begin(2)
        .push(0, b"nu")
        .unwrap()
        .push(1, b"ll")
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(assembled.as_bytes(), b"null");
    assert!(assembled.into_json().is_ok());
    assert!(matches!(begin(2).push(1, b"nu"), Err(FrameError::Length)));
    assert!(matches!(
        begin(2).push(0, b"nu").unwrap().push(0, b"ll"),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(1).push(0, b"nullp"),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(2).push(0, b"nu").unwrap().finish(),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(1).push(0, b"taco").unwrap().finish(),
        Err(FrameError::Length)
    ));
    check_stored_dimensions(&budget, sha);
    check_stored_decode_budget(budget);
}

fn check_stored_dimensions(budget: &FrameBudget, sha: [u8; 32]) {
    assert!(matches!(
        StoredParts::begin(budget.clone(), STORED_ENVELOPE_BYTES + 1, 64, sha),
        Err(FrameError::TooLarge)
    ));
    assert!(matches!(
        StoredParts::begin(budget.clone(), STORED_ENVELOPE_BYTES, 65, sha),
        Err(FrameError::TooLarge)
    ));
}

fn check_stored_decode_budget(budget: FrameBudget) {
    static BLOCK: [u8; PART_BYTES] = [b'x'; PART_BYTES];
    static OVERLONG: [u8; PART_BYTES + 1] = [b'x'; PART_BYTES + 1];
    let hash = parse_hash("a06c26cbac8b80704f420222dae5658b88ff2da96702d12ef7a4223e9361f7c1");
    let full = || {
        StoredParts::begin(
            budget.clone(),
            STORED_ENVELOPE_BYTES,
            STORED_ENVELOPE_PARTS,
            hash,
        )
        .unwrap()
    };
    assert!(matches!(
        full().push(0, &OVERLONG),
        Err(FrameError::TooLarge)
    ));
    let mut assembler = full();
    for ordinal in 0..STORED_ENVELOPE_PARTS {
        assembler = assembler.push(ordinal, &BLOCK).unwrap();
    }
    let assembled = assembler.finish().unwrap();
    assert_eq!(assembled.as_bytes().len(), STORED_ENVELOPE_BYTES);
    assert!(matches!(assembled.into_json(), Err(FrameError::TooLarge)));
}

fn parse_hash(hex: &str) -> [u8; 32] {
    std::array::from_fn(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
}

pub(super) async fn production_router_bounds_projection_and_retains_queued_bytes() {
    let client_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client_addr = client_socket.local_addr().unwrap();
    let operator_addr = operator_socket.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let dep = unavailable.local_addr().unwrap();
    let mut server = ServerTestChild::start(client_addr, operator_addr, dep, dep);
    let url = format!("http://{client_addr}");
    server.wait_live(&url).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    for (path, status) in [
        ("project", StatusCode::OK),
        ("overflow", StatusCode::PAYLOAD_TOO_LARGE),
        ("unbudgeted", StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let response = client
            .post(format!("{url}/fixture/{path}"))
            .body("null")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.bytes().await.unwrap().len(),
            if status.is_success() {
                ORDINARY_OUTPUT_BYTES
            } else {
                0
            }
        );
    }
    server.stop().await;

    check_queued_output_budget().await;
}

async fn check_queued_output_budget() {
    let budget = FrameBudget::default();
    let document = HeaderMap::from_iter([(
        header::CONTENT_LENGTH,
        HeaderValue::from(DOCUMENT_FRAME_BYTES),
    )]);
    let _frame = budget
        .receive(
            &document,
            string_frame(DOCUMENT_FRAME_BYTES),
            FrameKind::Document,
        )
        .await
        .unwrap();
    let held: Vec<_> = (0..31)
        .map(|_| {
            budget
                .project(|output| output.write_all(b"null"))
                .unwrap()
                .into_response()
        })
        .collect();
    assert!(matches!(budget.project(|_| Ok(())), Err(FrameError::Busy)));
    drop(held);
    assert!(budget.project(|_| Ok(())).is_ok());
}

pub(super) async fn bounds_memory_while_peers_stall_and_releases_on_disconnect() {
    let budget = FrameBudget::default();
    let mut waits = Vec::new();
    for _ in 0..4 {
        let (drained, wait) = tokio::sync::oneshot::channel();
        let stream = string_chunks(DOCUMENT_FRAME_BYTES).chain(stream::once(async move {
            let _ = drained.send(());
            std::future::pending().await
        }));
        let budget = budget.clone();
        let task = tokio::spawn(async move {
            budget
                .receive(
                    &HeaderMap::new(),
                    Body::from_stream(stream),
                    FrameKind::Document,
                )
                .await
        });
        waits.push((task, wait));
    }
    for (_, wait) in &mut waits {
        tokio::time::timeout(std::time::Duration::from_secs(4), wait)
            .await
            .expect("fixture finished sending")
            .expect("fixture reached stall");
    }
    assert_eq!(
        budget
            .receive(&HeaderMap::new(), unreadable_body(), FrameKind::Document)
            .await
            .err()
            .map(FrameError::status),
        Some(StatusCode::TOO_MANY_REQUESTS)
    );
    // Leave a window for the external 200 ms process RSS sampler.
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    for (task, _) in waits {
        task.abort();
        let _ = task.await;
    }
    assert!(
        budget
            .receive(
                &HeaderMap::new(),
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await
            .is_ok()
    );
}

fn unreadable_body() -> Body {
    Body::from_stream(stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, Infallible>>> {
            panic!("a refused body was read")
        },
    ))
}

fn string_chunks(size: usize) -> impl futures_util::Stream<Item = Result<Bytes, Infallible>> {
    let payload = size - 2;
    let chunks = (0..payload.div_ceil(CHUNK)).map(move |ordinal| {
        Ok(Bytes::from_static(
            &BLOCK[..CHUNK.min(payload - ordinal * CHUNK)],
        ))
    });
    stream::iter([Ok(Bytes::from_static(b"\""))])
        .chain(stream::iter(chunks))
        .chain(stream::iter([Ok(Bytes::from_static(b"\""))]))
}

fn string_frame(size: usize) -> Body {
    Body::from_stream(string_chunks(size))
}
