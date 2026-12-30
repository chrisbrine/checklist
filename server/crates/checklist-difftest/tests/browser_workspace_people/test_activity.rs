//! Integration checks for `/v1/workspace/activity` visibility, search, head-freeze and resets.

use crate::{
    fixtures::{Fixture, PROJECT},
    helpers::{
        ARCHIVED_PROJECT, HIDDEN_PAYLOAD_MARKER, PRIVATE_EVENT_MARKER, assert_status_code,
        browser_json, enroll_single, get_browser, get_browser_inm, get_owner_web, owner_json,
        selector, start_people_fixture,
    },
    net::Http,
    seed_people,
};
use axum::http::StatusCode;
use checklist_domain::protocol::cursor_valid;
use checklist_store_events::publish_transaction;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn workspace_activity_visibility_search_head_freeze_and_cursor_resets() {
    let (f, http, _running) = start_people_fixture().await;

    let reader = enroll_single(
        &f,
        json!(["projects_read", "ticket_detail_read", "events_read"]),
        71,
    )
    .await;

    check_visibility_and_no_store(&f, &http, &reader).await;
    check_text_search_and_no_hidden_fields(&f, &http, &reader).await;
    check_head_freeze_pagination_and_resets(&f, &http, &reader).await;
    check_archived_and_capability_refusals(&f, &http, &reader).await;
}

async fn check_visibility_and_no_store(f: &Fixture, http: &Http, reader: &crate::reader::Reader) {
    let sel = selector(PROJECT);
    let path = format!("/v1/workspace/activity?project_id={sel}");
    let (browser, etag_b) = browser_json(http, reader, &path).await;
    let (owner, etag_o) = owner_json(http, f, &path).await;
    assert!(
        etag_b.is_none() && etag_o.is_none(),
        "activity must omit ETag"
    );

    let inm = get_browser_inm(http, reader, &path, "\"deadbeef\"").await;
    assert_eq!(inm.status(), StatusCode::OK, "activity must never 304");

    let b_data = &browser["data"];
    assert_eq!(b_data["workspace_version"], 1);
    assert_eq!(b_data["surface"], "activity");
    assert!(b_data.get("parent_id").is_none());
    assert_eq!(b_data["total"], "3");
    let b_rows = b_data["rows"].as_array().unwrap();
    assert_eq!(b_rows.len(), 3);
    assert!(b_rows.iter().all(|r| r["task_id"].is_string()));
    assert!(b_rows.iter().all(|r| r.get("seq").is_none()));
    assert!(b_rows.iter().all(|r| r["kind"] != "session_enrolled"));
    assert!(b_rows.iter().all(|r| r["kind"] != "private_audit"));

    assert_owner_rows(&owner["data"], b_rows);
}

fn assert_owner_rows(o_data: &Value, b_rows: &[Value]) {
    let o_total: u64 = o_data["total"].as_str().unwrap().parse().unwrap();
    assert!(
        o_total >= 5,
        "owner must see at least the 5 non-private events"
    );
    let o_rows = o_data["rows"].as_array().unwrap();
    assert!(o_rows.iter().any(|r| r["kind"] == "session_enrolled"));
    assert!(o_rows.iter().all(|r| r["kind"] != "private_audit"));
    let trashed_row = o_rows
        .iter()
        .find(|r| r["data"]["reason"] == "Trashed event should hide")
        .unwrap();
    assert!(
        trashed_row.get("task_id").is_none(),
        "trashed ticket must not link"
    );

    // Equal visible ticket rows match byte-for-byte between owner and browser
    let o_visible: Vec<&Value> = o_rows
        .iter()
        .filter(|r| r.get("task_id").is_some() && r["kind"] != "pre_creation")
        .collect();
    let b_refs: Vec<&Value> = b_rows.iter().collect();
    assert_eq!(b_refs, o_visible);
}

async fn check_text_search_and_no_hidden_fields(
    f: &Fixture,
    http: &Http,
    reader: &crate::reader::Reader,
) {
    let sel = selector(PROJECT);

    for (term, kind) in [
        ("+TICKET+TRANSITIONED+", "ticket_transitioned"),
        ("beta", "review_recorded"),
    ] {
        let path = format!("/v1/workspace/activity?project_id={sel}&text={term}");
        let (browser, _) = browser_json(http, reader, &path).await;
        let (owner, _) = owner_json(http, f, &path).await;
        assert_eq!(browser["data"], owner["data"]);
        assert_eq!(browser["data"]["total"], "1");
        assert_eq!(browser["data"]["rows"][0]["kind"], kind);
    }

    // Private event and hidden payload fields NEVER match search for browser OR owner
    for hidden in [PRIVATE_EVENT_MARKER, HIDDEN_PAYLOAD_MARKER, "HiddenTail905"] {
        let q = format!("/v1/workspace/activity?project_id={sel}&text={hidden}");
        let (b, _) = browser_json(http, reader, &q).await;
        let (o, _) = owner_json(http, f, &q).await;
        assert_eq!(b["data"]["total"], "0", "browser hidden search {hidden}");
        assert_eq!(o["data"]["total"], "0", "owner hidden search {hidden}");
    }
}

async fn check_head_freeze_pagination_and_resets(
    f: &Fixture,
    http: &Http,
    reader: &crate::reader::Reader,
) {
    let sel = selector(PROJECT);
    let base = format!("/v1/workspace/activity?project_id={sel}&limit=2");
    let next = check_head_freeze_pagination(f, http, reader, &base).await;
    check_cursor_resets(f, http, reader, &sel, &base, &next).await;
}

fn first_cursor(p1: &Value) -> String {
    assert_eq!(p1["data"]["total"], "3");
    assert_eq!(p1["data"]["rows"].as_array().unwrap().len(), 2);
    assert_eq!(p1["data"]["has_more"], true);
    assert_eq!(p1["data"]["previous_cursor"], Value::Null);
    let next = p1["data"]["next_cursor"].as_str().unwrap().to_owned();
    assert!(cursor_valid(&next));

    next
}

async fn check_head_freeze_pagination(
    f: &Fixture,
    http: &Http,
    reader: &crate::reader::Reader,
    base: &str,
) -> String {
    let (p1, _) = browser_json(http, reader, base).await;
    let next = first_cursor(&p1);
    // Insert a brand-new event while reader is paging
    let tx = f.pool.begin().await.unwrap();
    let arrival = seed_people::event("task-impl", "ticket_commented", "Live arrival after page 1");
    publish_transaction(tx, vec![arrival], false).await.unwrap();

    // Next page stays frozen on original head: total stays 3, 1 remaining row, no duplicate
    let (p2, _) = browser_json(http, reader, &format!("{base}&cursor={next}")).await;
    assert_eq!(p2["data"]["total"], "3");
    assert_eq!(p2["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(p2["data"]["has_more"], false);
    assert_eq!(p2["data"]["next_cursor"], Value::Null);
    let prev = p2["data"]["previous_cursor"].as_str().unwrap().to_owned();
    assert!(cursor_valid(&prev));

    // Previous cursor returns exact page 1 from frozen head
    let (back, _) = browser_json(http, reader, &format!("{base}&cursor={prev}")).await;
    assert_eq!(back["data"]["rows"], p1["data"]["rows"]);

    // Fresh page 1 sees the new arrival (total = 4)
    let (latest, _) = browser_json(http, reader, base).await;
    assert_eq!(latest["data"]["total"], "4");
    assert_eq!(latest["data"]["rows"][0]["kind"], "ticket_commented");
    next
}

async fn check_cursor_resets(
    f: &Fixture,
    http: &Http,
    reader: &crate::reader::Reader,
    sel: &str,
    base: &str,
    next: &str,
) {
    let cursor = format!("{base}&cursor={next}");
    let reset =
        |resp| assert_status_code(resp, StatusCode::CONFLICT, Some("CURSOR_RESET"), "cursor");
    reset(get_owner_web(http, f, &cursor).await).await;
    let text = format!("{cursor}&text=beta");
    reset(get_browser(http, reader, &text).await).await;
    let limit = format!("/v1/workspace/activity?project_id={sel}&limit=1&cursor={next}");
    reset(get_browser(http, reader, &limit).await).await;
    sqlx::query("UPDATE checklist.installation SET event_window_epoch = event_window_epoch + 1")
        .execute(&f.pool)
        .await
        .unwrap();
    reset(get_browser(http, reader, &cursor).await).await;
}

async fn check_archived_and_capability_refusals(
    f: &Fixture,
    http: &Http,
    reader: &crate::reader::Reader,
) {
    let all = "/v1/workspace/activity";
    let (owner, _) = owner_json(http, f, all).await;
    let (browser, _) = browser_json(http, reader, all).await;
    assert!(!owner["data"].to_string().contains(ARCHIVED_PROJECT));
    assert!(!browser["data"].to_string().contains(ARCHIVED_PROJECT));
    // Under CL-1032 unified project scope, browser sees PROJECT (4) + OTHER_PROJECT (1) = 5;
    // owner additionally includes non-ticket/trashed rows (8) until CL-1034 unifies is_owner().
    assert_eq!(browser["data"]["total"], "5");
    assert_eq!(owner["data"]["total"], "8");
    let explicit = |id| format!("{all}?project_id={}", selector(id));
    let (archived, _) = owner_json(http, f, &explicit(ARCHIVED_PROJECT)).await;
    assert_eq!(archived["data"]["total"], "1");
    let (archived_browser, _) = browser_json(http, reader, &explicit(ARCHIVED_PROJECT)).await;
    assert_eq!(archived_browser["data"]["total"], "0");
    let unknown = get_browser(http, reader, &explicit("unknown-project")).await;
    assert_eq!(unknown.status(), StatusCode::FORBIDDEN);
    check_revoked_reader(f, http, all).await;
}

async fn check_revoked_reader(f: &Fixture, http: &Http, path: &str) {
    let revoked = crate::reader::enroll_all(f).await;
    f.service
        .revoke_browser_reader(&f.operator, revoked.revoke())
        .await
        .unwrap();
    let resp = get_browser(http, &revoked, path).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
