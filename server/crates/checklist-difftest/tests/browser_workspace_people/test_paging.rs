//! Cross-request regressions for visibility, activity windows and the quiet cutoff.
use crate::{
    fixtures::{Fixture, OTHER_PROJECT, PROJECT},
    helpers::{
        assert_status_code, browser_json, enroll_agent_pair, enroll_projects, enroll_single,
        get_browser, get_owner_web, owner_json, selector, start_people_fixture,
    },
    net::Http,
    reader::Reader,
    seed_people::event,
};
use axum::http::StatusCode;
use checklist_store_events::publish_transaction;
use serde_json::{Value, json};

fn continuation(path: &str, page: &Value, direction: &str) -> String {
    let token = page["data"][direction].as_str().unwrap();
    format!("{path}&cursor={token}")
}

async fn next(http: &Http, reader: &Reader, path: &str) -> String {
    continuation(
        path,
        &browser_json(http, reader, path).await.0,
        "next_cursor",
    )
}

async fn reset(resp: reqwest::Response) {
    assert_status_code(
        resp,
        StatusCode::CONFLICT,
        Some("CURSOR_RESET"),
        "stale page",
    )
    .await;
}

async fn ticket_change(f: &Fixture, project: &str, ticket: &str) {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET title='Updated',revision=revision+1 WHERE project_id=$1 AND id=$2")
        .bind(project).bind(ticket).execute(&mut *tx).await.unwrap();
    let mut update = event(ticket, "ticket_updated", "Changed title");
    update.project_id = Some(project.to_owned());
    publish_transaction(tx, vec![update], false).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn unified_reader_resets_cursor_on_visible_work_changes() {
    let (f, http, _running) = start_people_fixture().await;
    let reader = enroll_projects(&f, json!([]), 91).await;
    let mut pages = Vec::new();
    for path in [
        "/v1/agents/roster?view=work&limit=1",
        "/v1/agents?view=work&limit=1",
    ] {
        let (first, _) = browser_json(&http, &reader, path).await;
        let other = &first["data"]["rows"][0];
        assert_eq!(other["project_id"], OTHER_PROJECT);
        pages.push(continuation(path, &first, "next_cursor"));
    }
    ticket_change(&f, OTHER_PROJECT, "outside").await;
    for path in &pages {
        reset(get_browser(&http, &reader, path).await).await;
    }
}

#[checklist_test_pg::pg_test]
async fn quiet_transition_resets_roster_and_sessions_without_an_event() {
    let (f, http, _running) = start_people_fixture().await;
    let (reader, _) = enroll_agent_pair(&f, 93).await;
    let roster = "/v1/agents/roster?view=work&limit=1";
    let sessions = "/v1/agents?view=work&limit=1";
    sqlx::query("UPDATE checklist.sessions SET last_seen=clock_timestamp()-interval '3 hours' WHERE id='sess-other'")
        .execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE checklist.sessions SET last_seen=clock_timestamp()-interval '2 hours'+interval '3 seconds' WHERE id='sess-recent'")
        .execute(&f.pool).await.unwrap();
    let (first, _) = browser_json(&http, &reader, roster).await;
    assert_eq!(first["data"]["rows"][0]["label"], "Nalgrove Worker");
    let computers = continuation(roster, &first, "next_cursor");
    let agents = next(&http, &reader, sessions).await;
    // Wait for the database clock to cross the boundary without a heartbeat.
    sqlx::query("SELECT pg_sleep(greatest(0, extract(epoch FROM last_seen+interval '2 hours'-clock_timestamp()))) FROM checklist.sessions WHERE id='sess-recent'")
        .execute(&f.pool).await.unwrap();
    for path in [computers, agents] {
        reset(get_browser(&http, &reader, &path).await).await;
    }
    let (fresh, _) = browser_json(&http, &reader, roster).await;
    assert_eq!(fresh["data"]["rows"][0]["label"], "Verified Mac");
    let last = continuation(roster, &fresh, "next_cursor");
    assert_eq!(
        browser_json(&http, &reader, &last).await.0["data"]["rows"][0]["id"],
        "unknown"
    );
}

async fn activity_links(http: &Http, reader: &Reader, path: &str, total: &str) -> [String; 2] {
    let (first, _) = browser_json(http, reader, path).await;
    assert_eq!(first["data"]["total"], total);
    let forward = continuation(path, &first, "next_cursor");
    let (second, _) = browser_json(http, reader, &forward).await;
    let back = continuation(path, &second, "previous_cursor");
    [forward, back]
}

async fn trash(f: &Fixture, ticket: &str, trashed: bool) {
    sqlx::query("UPDATE checklist.tickets SET trashed=$1 WHERE project_id=$2 AND id=$3")
        .bind(trashed)
        .bind(PROJECT)
        .bind(ticket)
        .execute(&f.pool)
        .await
        .unwrap();
}

#[checklist_test_pg::pg_test]
async fn activity_trash_and_restore_reset_both_directions_with_rows_remaining() {
    let (f, http, _running) = start_people_fixture().await;
    let reader = enroll_single(
        &f,
        json!(["projects_read", "ticket_detail_read", "events_read"]),
        95,
    )
    .await;
    let path = format!(
        "/v1/workspace/activity?project_id={}&limit=2",
        selector(PROJECT)
    );
    let tx = f.pool.begin().await.unwrap();
    publish_transaction(
        tx,
        vec![event("task-done", "ticket_changed", "Latest visible")],
        false,
    )
    .await
    .unwrap();
    let initial = activity_links(&http, &reader, &path, "4").await;
    let (owner, _) = owner_json(&http, &f, &path).await;
    let owner_next = continuation(&path, &owner, "next_cursor");
    trash(&f, "task-done", true).await;
    for link in &initial {
        reset(get_browser(&http, &reader, link).await).await;
    }
    // Owner audit events remain visible, but their ticket links changed.
    reset(get_owner_web(&http, &f, &owner_next).await).await;
    let reduced = activity_links(&http, &reader, &path, "3").await;
    trash(&f, "task-trashed", false).await;
    // Even swapping equal numbers of visible events must invalidate the page.
    for link in initial.iter().chain(&reduced) {
        reset(get_browser(&http, &reader, link).await).await;
    }
    let swapped = activity_links(&http, &reader, &path, "4").await;
    trash(&f, "task-done", false).await;
    for link in &swapped {
        reset(get_browser(&http, &reader, link).await).await;
    }
}

async fn seed_multipage_browser_activity(f: &Fixture) {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS checklist.events_2025_06 PARTITION OF checklist.events
             FOR VALUES FROM ('2025-06-01 00:00:00+00') TO ('2025-07-01 00:00:00+00');
         CREATE TABLE IF NOT EXISTS checklist.events_2025_07 PARTITION OF checklist.events
             FOR VALUES FROM ('2025-07-01 00:00:00+00') TO ('2025-08-01 00:00:00+00');
         CREATE TABLE IF NOT EXISTS checklist.events_2025_08 PARTITION OF checklist.events
             FOR VALUES FROM ('2025-08-01 00:00:00+00') TO ('2025-09-01 00:00:00+00');
         CREATE TABLE IF NOT EXISTS checklist.events_2025_09 PARTITION OF checklist.events
             FOR VALUES FROM ('2025-09-01 00:00:00+00') TO ('2025-10-01 00:00:00+00');
         WITH items(seq, at, label) AS (VALUES
             (901::bigint, '2025-06-12T08:00:00Z'::timestamptz, 'B-01'),
             (902::bigint, '2025-06-12T08:00:00Z'::timestamptz, 'B-02-tie'),
             (903::bigint, '2025-08-01T00:00:00Z'::timestamptz, 'B-03-edge'),
             (904::bigint, '2025-08-18T12:00:00Z'::timestamptz, 'B-04'),
             (905::bigint, '2025-08-18T12:00:00Z'::timestamptz, 'B-05-tie'),
             (906::bigint, '2025-09-05T09:00:00Z'::timestamptz, 'B-06'),
             (907::bigint, '2025-09-14T15:00:00Z'::timestamptz, 'B-07'),
             (908::bigint, '2025-09-22T19:00:00Z'::timestamptz, 'B-08')
         ), inserted AS (
             INSERT INTO checklist.event_ids(id, seq, occurred_at)
             SELECT gen_random_uuid()::text, seq, at FROM items
             RETURNING id, seq, occurred_at
         )
         INSERT INTO checklist.events(seq, occurred_at, id, project_id, entity_id, actor, kind,
             entity_kind, entity_revision, visibility, payload)
         SELECT inserted.seq, inserted.occurred_at, inserted.id, 'project-identity', 'task-done',
             'fixture', 'ticket_updated', 'task', 1, 'project', jsonb_build_object('reason', items.label)
         FROM inserted JOIN items ON items.seq = inserted.seq;
         UPDATE checklist.installation SET event_head = GREATEST(event_head, 908);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

fn browser_reasons(page: &Value) -> Vec<String> {
    page["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["data"]["reason"].as_str().unwrap().to_owned())
        .collect()
}

async fn walk_browser_forward(http: &Http, reader: &Reader, base: &str, want: &[&[&str]; 4]) -> Value {
    let mut url = base.to_owned();
    let mut last_page = Value::Null;
    for (idx, slice) in want.iter().enumerate() {
        let (page, _) = browser_json(http, reader, &url).await;
        assert_eq!(page["data"]["total"], "8");
        assert_eq!(browser_reasons(&page), *slice);
        assert_eq!(page["data"]["has_more"], idx < 3);
        assert_eq!(page["data"]["previous_cursor"].is_string(), idx > 0);
        if idx < 3 {
            url = continuation(base, &page, "next_cursor");
        } else {
            assert_eq!(page["data"]["next_cursor"], Value::Null);
            last_page = page;
        }
    }
    last_page
}

async fn walk_browser_backward(
    http: &Http,
    reader: &Reader,
    base: &str,
    last_page: &Value,
    want: &[&[&str]; 4],
) {
    let mut back_url = continuation(base, last_page, "previous_cursor");
    for idx in [2usize, 1, 0] {
        let (page, _) = browser_json(http, reader, &back_url).await;
        assert_eq!(page["data"]["total"], "8");
        assert_eq!(browser_reasons(&page), want[idx]);
        assert_eq!(page["data"]["has_more"], true);
        assert!(page["data"]["next_cursor"].is_string());
        if idx > 0 {
            back_url = continuation(base, &page, "previous_cursor");
        } else {
            assert_eq!(page["data"]["previous_cursor"], Value::Null);
            let fwd = continuation(base, &page, "next_cursor");
            assert_eq!(browser_reasons(&browser_json(http, reader, &fwd).await.0), want[1]);
        }
    }
}

async fn verify_browser_roundtrip(http: &Http, reader: &Reader, base: &str) {
    let want: [&[&str]; 4] = [
        &["B-08", "B-07"],
        &["B-06", "B-05-tie"],
        &["B-04", "B-03-edge"],
        &["B-02-tie", "B-01"],
    ];
    let last_page = walk_browser_forward(http, reader, base, &want).await;
    walk_browser_backward(http, reader, base, &last_page, &want).await;
}

#[checklist_test_pg::pg_test]
async fn workspace_people_activity_walks_four_pages_forward_and_backward() {
    let (f, http, _running) = start_people_fixture().await;
    seed_multipage_browser_activity(&f).await;
    let reader = enroll_single(
        &f,
        json!(["projects_read", "ticket_detail_read", "events_read"]),
        96,
    )
    .await;
    let base = format!(
        "/v1/workspace/activity?project_id={}&text=B-0&limit=2",
        selector(PROJECT)
    );
    verify_browser_roundtrip(&http, &reader, &base).await;
}
