//! Integration checks for Received deliveries, ticket status gating and full plain-text reads.

use crate::{
    fixtures::{Fixture, OTHER_PROJECT, PROJECT},
    helpers::{
        browser_json, enroll_agent_pair, find_row, get_browser, get_owner_web, owner_json,
        selector, start_people_fixture,
    },
    net::Http,
};
use axum::http::{StatusCode, header};
use serde_json::Value;

#[tokio::test]
async fn received_distinct_deliveries_ticket_status_truncation_and_privacy() {
    let (f, http, _running) = start_people_fixture().await;
    let (full, agents_only) = enroll_agent_pair(&f, 61).await;

    check_distinct_deliveries_and_parity(&f, &http, &full).await;
    check_reopen_status_transition(&f, &http, &full).await;
    check_received_without_tickets_read(&http, &agents_only).await;
    check_full_text(&f, &http, &full).await;
    check_refusals(&http, &full).await;
}

async fn check_distinct_deliveries_and_parity(
    f: &Fixture,
    http: &Http,
    full: &crate::reader::Reader,
) {
    let sel = selector(PROJECT);
    let path = format!("/v1/agents/sess-working/received?project_id={sel}");
    let (browser, _) = browser_json(http, full, &path).await;
    let (owner, _) = owner_json(http, f, &path).await;
    assert_eq!(browser["data"], owner["data"], "Received parity");

    let rows = browser["data"]["rows"].as_array().unwrap();
    // 5 visible deliveries (del-trashed excluded)
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| r["message_id"] != "msg-trashed"));

    assert_repeated(rows);
    // Done ticket exposes status_category = "done" for History grouping
    let done = find_row(rows, "d:del-done");
    assert_eq!(done["status_category"], "done");
    assert_eq!(done["task_key"], "ID-12");

    // No-ticket message has task_id: null and zero orphan task metadata
    let noticket = find_row(rows, "d:del-noticket");
    assert_eq!(noticket["task_id"], Value::Null);
    assert!(noticket.get("task_key").is_none());
    assert!(noticket.get("task_title").is_none());
    assert!(noticket.get("status_category").is_none());

    // Long message preview is truncated to exact 2048 chars
    let long_row = find_row(rows, "d:del-long");
    assert_eq!(long_row["truncated"], true);
    assert_eq!(
        long_row["text_preview"].as_str().unwrap().chars().count(),
        2048
    );
}

fn assert_repeated(rows: &[Value]) {
    // Repeated deliveries for msg-repeat keep distinct IDs and distinct delivery/ack states
    let d1 = find_row(rows, "d:del-1");
    let d2 = find_row(rows, "d:del-2");
    assert_eq!(d1["message_id"], "msg-repeat");
    assert_eq!(d2["message_id"], "msg-repeat");
    assert_eq!(d1["delivery_state"], "relayed");
    assert_eq!(d1["acknowledged_at"], Value::Null);
    assert_eq!(d2["delivery_state"], "acknowledged");
    assert!(d2["acknowledged_at"].is_string());
    assert_eq!(d1["task_key"], "ID-10");
    assert_eq!(d1["task_title"], "Implement people reads");
    assert_eq!(d1["status_category"], "active");
    assert_eq!(d1["purpose"], "handoff");
    assert_eq!(d1["action_requested"], "Verify copy");
}

async fn check_reopen_status_transition(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    sqlx::query(
        "UPDATE checklist.tickets SET status_id = 'active'
         WHERE project_id = 'project-identity' AND id = 'task-done'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let sel = selector(PROJECT);
    let path = format!("/v1/agents/sess-working/received?project_id={sel}");
    let (reopened, _) = browser_json(http, full, &path).await;
    let row = find_row(reopened["data"]["rows"].as_array().unwrap(), "d:del-done");
    assert_eq!(row["status_category"], "active");
}

async fn check_received_without_tickets_read(http: &Http, agents_only: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let path = format!("/v1/agents/sess-working/received?project_id={sel}");
    let (reply, _) = browser_json(http, agents_only, &path).await;
    let rows = reply["data"]["rows"].as_array().unwrap();
    let d1 = find_row(rows, "d:del-1");
    assert!(d1.get("task_key").is_none());
    assert!(d1.get("task_title").is_none());
    assert!(d1.get("status_category").is_none());
}

async fn check_full_text(f: &Fixture, http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let text_path =
        format!("/v1/agents/sess-working/received?project_id={sel}&message_id=msg-long");
    let b_resp = get_browser(http, full, &text_path).await;
    let o_resp = get_owner_web(http, f, &text_path).await;
    for resp in [&b_resp, &o_resp] {
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        assert!(resp.headers().get(header::ETAG).is_none());
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
    }
    let b_text = b_resp.text().await.unwrap();
    let o_text = o_resp.text().await.unwrap();
    assert_eq!(b_text, o_text);
    assert!(b_text.ends_with("TAIL_BEYOND_2048"));

    // Reading never acknowledges the delivery
    let ack: Option<String> = sqlx::query_scalar(
        "SELECT acknowledged_at::text FROM checklist.deliveries
         WHERE project_id = 'project-identity' AND id = 'del-long'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(ack.is_none(), "reading a message must never acknowledge it");
}

async fn check_refusals(http: &Http, full: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let trashed =
        format!("/v1/agents/sess-working/received?project_id={sel}&message_id=msg-trashed");
    let other_sel = selector(OTHER_PROJECT);
    let foreign = format!("/v1/agents/sess-working/received?project_id={other_sel}");
    let missing = get_browser(http, full, &trashed).await;
    let denied = get_browser(http, full, &foreign).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
}
