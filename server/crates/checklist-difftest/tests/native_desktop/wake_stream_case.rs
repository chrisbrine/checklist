use super::{
    TRIAGE, assert_exact_legacy_keys, container_case, owner_send, seed_triage_and_orchestrator,
};
use crate::identity_fixture::PROJECT;
use crate::service::{Case, TASK, active_claim};
use checklist_client_transport::sse::Sse;
use checklist_domain::communication::container_relay::{
    CONTAINER_HINT_SSE_LIMIT, WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION, WakeContext,
};
use checklist_store_activity_service::activity::CursorKey;
use serde_json::{Value, json};
use tokio::sync::watch;

async fn open_sse(client: &reqwest::Client, url: &str, token: &str, wake_context: bool) -> Sse {
    let mut req = client
        .get(url)
        .bearer_auth(token)
        .header("accept", "text/event-stream");
    let limit = if wake_context {
        req = req.header(WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION);
        CONTAINER_HINT_SSE_LIMIT
    } else {
        1024
    };
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let mut sse = Sse::new(resp, limit).unwrap();
    assert_eq!(sse.next().await.unwrap().unwrap().event, "ready");
    sse
}

async fn assert_bad_context_headers_rejected(client: &reqwest::Client, url: &str, token: &str) {
    for bad in ["0", "2", "true", ""] {
        let resp = client
            .get(url)
            .bearer_auth(token)
            .header(WAKE_CONTEXT_HEADER, bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "bad header {bad:?}");
    }
    let dup = client
        .get(url)
        .bearer_auth(token)
        .header(WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION)
        .header(WAKE_CONTEXT_HEADER, WAKE_CONTEXT_VERSION)
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 400);
}

async fn serve_hint_router(
    router: axum::Router,
) -> (String, tokio::task::JoinHandle<()>, reqwest::Client) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = format!(
        "http://{}/v1/host/deliveries/hints",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    (url, server, client)
}

#[checklist_test_pg::pg_test]
async fn http_hint_stream_preserves_legacy_clients_and_serves_opted_in_context() {
    let case = container_case().await;
    let (wake_tx, wake_rx) = watch::channel(());
    let router = checklist_server::base::hint_router_for_fixture(
        case.fixture.service.clone(),
        wake_rx,
        None,
        CursorKey::new(1, [7; 32]),
    );
    let (url, server, client) = serve_hint_router(router).await;
    let token = &case.machine.access_token;

    assert_bad_context_headers_rejected(&client, &url, token).await;
    let mut legacy_sse = open_sse(&client, &url, token, false).await;
    let mut rich_sse = open_sse(&client, &url, token, true).await;

    let long_body = format!("Context preview line.\n{}", "x".repeat(1500));
    let note = owner_send(
        &case,
        json!({
            "task_id": TASK, "kind": "note", "body": long_body,
            "recipient": {"kind": "session", "session_id": case.target.session_id},
            "expected_recipient_generation": "1"
        }),
    )
    .await;
    let _ = wake_tx.send(());

    let legacy_frame = legacy_sse.next().await.unwrap().unwrap();
    let legacy: Value = serde_json::from_str(&legacy_frame.data).unwrap();
    assert_exact_legacy_keys(&legacy);
    assert_eq!(legacy["message_id"], note["id"]);
    assert_eq!(legacy["wake"]["ticket_key"], "D-1");

    let rich_frame = rich_sse.next().await.unwrap().unwrap();
    let rich: Value = serde_json::from_str(&rich_frame.data).unwrap();
    let ctx: WakeContext = serde_json::from_value(rich["wake"]["context"].clone()).unwrap();
    assert_eq!(ctx.subject_key.as_deref(), Some("D-1"));
    assert_eq!(ctx.subject_title.as_deref(), Some("Fixture ticket"));
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_note"));
    assert_eq!(ctx.author_display.as_deref(), Some("Owner"));
    assert!(
        ctx.body_excerpt
            .as_deref()
            .unwrap()
            .starts_with("Context preview line.")
    );
    assert!(ctx.body_truncated);
    server.abort();
}

async fn seed_explain_rows(case: &Case) {
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         SELECT $1, 'extra-triage-' || n, 'D-T' || (n + 10), 1, 'Triage ' || n
         FROM generate_series(1, 500) AS n",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT $1, 'extra-epic-' || n, 'D-E' || (n + 10), 1, 'Epic ' || n
         FROM generate_series(1, 500) AS n",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
         SELECT $1, 'extra-msg-' || n, 1, 'system', 'system', 'system', 'note', 'all', 'pad ' || n, clock_timestamp()
         FROM generate_series(1, 500) AS n",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
         SELECT 'extra-sess-' || n, 1, 'claude', 1, 'ended'
         FROM generate_series(1, 500) AS n",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "ANALYZE checklist.events, checklist.deliveries, checklist.messages,
         checklist.tickets, checklist.triages, checklist.epics, checklist.sessions, checklist.projects",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn hints_sql_explain_uses_pk_index_lookups_for_wake_context() {
    let case = container_case().await;
    active_claim(&case, "claude_container").await;
    seed_triage_and_orchestrator(&case).await;
    let (_, start) = case
        .fixture
        .service
        .delivery_hint_page(&case.machine.access_token, None)
        .await
        .unwrap();
    let _ = owner_send(
        &case,
        json!({"triage_id": TRIAGE, "kind": "note", "body": "Explain check triage note."}),
    )
    .await;
    seed_explain_rows(&case).await;
    let head: i64 = sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap();
    let lines: Vec<String> = sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE, BUFFERS) ",
        include_str!("../../../checklist-store-native-service/src/desktop_observations/hints.sql"),
    ))
    .bind(&case.machine.issuer_id)
    .bind(1_i64)
    .bind(start.checkpoint)
    .bind(head)
    .bind(1_i64)
    .fetch_all(&case.fixture.pool)
    .await
    .unwrap();
    let plan = lines.join("\n");
    assert!(plan.contains("messages_pkey"), "{plan}");
    assert!(plan.contains("triages_pkey"), "{plan}");
    assert!(plan.contains("epics_pkey"), "{plan}");
    assert!(plan.contains("sessions_pkey"), "{plan}");
    assert!(!plan.contains("Seq Scan on triages"), "{plan}");
    assert!(!plan.contains("Seq Scan on epics"), "{plan}");
    assert!(!plan.contains("Seq Scan on messages m"), "{plan}");
    assert!(!plan.contains("Seq Scan on sessions a"), "{plan}");
}

#[checklist_test_pg::pg_test]
async fn http_hint_stream_closes_cleanly_on_shutdown_and_rejects_new_connects() {
    let case = container_case().await;
    let (_wake_tx, wake_rx) = watch::channel(());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let router = checklist_server::base::hint_router_for_fixture(
        case.fixture.service.clone(),
        wake_rx,
        Some(shutdown_rx),
        CursorKey::new(1, [9; 32]),
    );
    let (url, server, client) = serve_hint_router(router).await;
    let token = &case.machine.access_token;

    let mut sse = open_sse(&client, &url, token, true).await;
    let _ = shutdown_tx.send(true);
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), sse.next())
        .await
        .expect("hint stream must close promptly on shutdown")
        .expect("shutdown must end stream cleanly without network error");
    assert!(ended.is_none(), "expected clean SSE EOF on shutdown");

    let unauth = client
        .get(&url)
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    let refused = client
        .get(&url)
        .bearer_auth(token)
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 503);
    server.abort();
}
