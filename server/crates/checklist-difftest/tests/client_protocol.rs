#[path = "client_protocol/bootstrap.rs"]
mod bootstrap;
#[path = "client_protocol/fixture.rs"]
mod fixture;
#[path = "client_protocol/recovery.rs"]
mod recovery;
#[path = "client_protocol/stdio.rs"]
mod stdio;

use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use checklist_client::{
    commands::{
        Error, Server,
        events::{Event, Events, Start},
        mcp::{Mcp, PROTOCOL},
        validate_origin,
    },
    transport::Trust,
};
use fixture::{Tls, event_stream, token};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[tokio::test]
async fn only_the_configured_https_origin_and_tls_identity_get_a_credential() {
    let hits = Arc::new(AtomicUsize::new(0));
    let foreign = Tls::spawn(|_| {
        Router::new()
            .route("/steal", post(record_hit))
            .with_state(hits.clone())
    })
    .await;
    let target = Tls::spawn(|_| {
        Router::new()
            .route("/mcp", post(verify_mcp_request))
            .with_state(format!("{}/steal", foreign.origin))
    })
    .await;
    let access = token("agent", "access", 1);
    let make_request = |id| json!({"jsonrpc":"2.0","id":id,"method":"ping"});
    let mut valid = Mcp::new(target.server().session(&target.origin, &access).unwrap());
    assert_eq!(valid.exchange(make_request(1)).await["result"], json!({}));
    assert_eq!(
        valid.exchange(make_request(2)).await["error"]["code"],
        -32000
    );

    assert!(matches!(
        foreign.server().session(&target.origin, &access),
        Err(Error::Invalid(_))
    ));
    assert_eq!(hits.load(Ordering::Relaxed), 0);

    check_tls_identity_and_origin(&target, &foreign, &access).await;
}

async fn record_hit(State(hits): State<Arc<AtomicUsize>>) -> StatusCode {
    hits.fetch_add(1, Ordering::Relaxed);
    StatusCode::OK
}

async fn verify_mcp_request(
    State(destination): State<String>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    assert!(
        headers[header::AUTHORIZATION]
            .to_str()
            .unwrap()
            .starts_with("Bearer agent.access.")
    );
    assert_eq!(headers["mcp-protocol-version"], PROTOCOL);
    assert_eq!(headers["mcp-method"], request["method"].as_str().unwrap());
    assert_eq!(
        request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        PROTOCOL
    );
    if request["id"] == 2 {
        Redirect::temporary(&destination).into_response()
    } else {
        Json(json!({"jsonrpc":"2.0","id":request["id"],"result":{}})).into_response()
    }
}

async fn check_tls_identity_and_origin(target: &Tls, foreign: &Tls, access: &str) {
    let wrong_ca = Server::new(&target.origin, Trust::PemRoots(foreign.roots.as_bytes())).unwrap();
    assert_eq!(
        wrong_ca
            .session(&target.origin, access)
            .unwrap()
            .query("service_info", &[])
            .await,
        Err(Error::Network)
    );
    let wrong_name = target.origin.replace("localhost", "127.0.0.1");
    let server = Server::new(&wrong_name, Trust::PemRoots(target.roots.as_bytes())).unwrap();
    assert_eq!(
        server
            .session(&wrong_name, access)
            .unwrap()
            .query("service_info", &[])
            .await,
        Err(Error::Network)
    );
    assert!(
        target
            .server()
            .session(&target.origin, &token("machine", "access", 2))
            .is_err()
    );

    for invalid in [
        "http://127.0.0.1",
        "https://user@localhost",
        "https://localhost/other",
        "https://localhost:443",
        "https://LOCALHOST",
        "https://localhost?origin=other",
        "https://127.1",
        "https://localhost#fragment",
    ] {
        assert!(validate_origin(invalid).is_err());
    }
}

#[tokio::test]
async fn event_reconnect_uses_only_the_cursor_the_caller_reconciled() {
    let hits = Arc::new(AtomicUsize::new(0));
    let fixture = Tls::spawn(|_| {
        Router::new()
            .route("/v1/events", get(check_event_cursor))
            .with_state(hits.clone())
    })
    .await;
    let session = fixture.session();
    let mut stream = Events::connect(&session, Start::Bootstrap("bootstrap"))
        .await
        .unwrap();
    assert_eq!(
        stream.next().await.unwrap(),
        Some(Event::Ready {
            cursor: "ready-cursor".to_owned()
        })
    );
    assert_eq!(
        stream.next().await.unwrap(),
        Some(Event::Change {
            cursor: "change-cursor".to_owned(),
            data: json!({"revision":"21"})
        })
    );
    assert_eq!(stream.next().await.unwrap(), None);
    let mut stream = Events::connect(&session, Start::Resume("ready-cursor"))
        .await
        .unwrap();
    assert_eq!(stream.next().await.unwrap(), Some(Event::Reset));
    assert_eq!(stream.next().await.unwrap(), None);
    assert!(matches!(
        Events::connect(&session, Start::Current).await,
        Err(Error::Http(StatusCode::UNAUTHORIZED))
    ));
    assert_eq!(hits.load(Ordering::Relaxed), 3);
}

async fn check_event_cursor(
    State(hits): State<Arc<AtomicUsize>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let nth = hits.fetch_add(1, Ordering::Relaxed);
    match nth {
        0 => {
            assert_eq!(uri.query(), Some("cursor=bootstrap"));
            assert!(headers.get("last-event-id").is_none());
            event_stream(
                ": heartbeat\r\nevent: ready\r\nid: ready-cursor\r\ndata: {}\r\n\r\nevent: change\nid: change-cursor\ndata: {\ndata: \"revision\": \"21\"}\n\n",
            )
        }
        1 => {
            assert_eq!(headers["last-event-id"], "ready-cursor");
            assert!(uri.query().is_none());
            event_stream("event: reset\ndata: {}\n\n")
        }
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

#[tokio::test]
async fn conditional_reads_keep_their_authorized_validator_and_honor_no_store() {
    let hits = Arc::new(AtomicUsize::new(0));
    let fixture = Tls::spawn(|_| {
        Router::new()
            .route("/v1/queries/ticket", get(check_ticket_validator))
            .with_state(hits.clone())
    })
    .await;
    let session = fixture.session();
    let query = [
        ("project_id".into(), "project".into()),
        ("task".into(), "CL-1".into()),
    ];
    let mut projection = session.projection("ticket", &query).unwrap();
    for _ in 0..4 {
        assert_eq!(
            projection.refresh().await.unwrap()["data"]["revision"],
            "21"
        );
    }
    projection.invalidate();
    assert!(projection.refresh().await.is_ok());
}

async fn check_ticket_validator(
    State(hits): State<Arc<AtomicUsize>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let nth = hits.fetch_add(1, Ordering::Relaxed);
    assert_eq!(uri.query(), Some("project_id=project&task=CL-1"));
    let tag = "\"21-scope-epoch\"";
    if nth == 1 || nth == 2 {
        assert_eq!(headers[header::IF_NONE_MATCH], tag);
    } else {
        assert!(headers.get(header::IF_NONE_MATCH).is_none());
    }
    if nth == 1 {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::CACHE_CONTROL, "private, no-cache"),
                (header::ETAG, tag),
            ],
        )
            .into_response();
    }
    let policy = if nth == 2 {
        "private, no-cache, no-store"
    } else {
        "private, no-cache"
    };
    (
        [(header::CACHE_CONTROL, policy), (header::ETAG, tag)],
        Json(json!({"data":{"revision":"21"}})),
    )
        .into_response()
}

#[tokio::test]
async fn operation_wait_observes_the_exact_resource_with_a_clamped_time() {
    let fixture = Tls::spawn(|_| {
        Router::new().route(
            "/v1/operations/op-1/wait",
            get(|OriginalUri(uri): OriginalUri| async move {
                assert_eq!(uri.query(), Some("project_id=project-1&wait_seconds=45"));
                Json(json!({"data":{"wait":{"finished":false},"operation_id":"op-1"}}))
            }),
        )
    })
    .await;
    let reply = fixture
        .session()
        .operation("op-1", Some("project-1"), Some(Duration::from_secs(70)))
        .await
        .unwrap();
    assert_eq!(reply["data"]["wait"]["finished"], false);
}

#[tokio::test]
async fn mcp_request_scoped_sse_returns_the_matching_final_response() {
    let fixture = Tls::spawn(|_| {
        Router::new().route("/mcp", post(|headers: HeaderMap, Json(request): Json<Value>| async move {
            assert_eq!(headers["accept"], "application/json, text/event-stream");
            assert_eq!(headers["mcp-method"], "resources/read");
            assert_eq!(headers["mcp-name"], "checklist://projects");
            assert_eq!(request["params"]["uri"], "checklist://projects");
            event_stream(concat!(
                ": heartbeat\r\n",
                "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":\"read\",\"result\":{\"contents\":[]}}\n\n"
            ))
        }))
    }).await;
    let reply = Mcp::new(fixture.session())
        .exchange(json!({
            "jsonrpc":"2.0","id":"read","method":"resources/read",
            "params":{"uri":"checklist://projects"}
        }))
        .await;
    assert_eq!(reply["result"]["contents"], json!([]));
}
