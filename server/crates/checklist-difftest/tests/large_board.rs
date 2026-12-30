//! CL-695 large-board server regressions: live `ticket_category_counters`,
//! keyset forward/backward equivalence, `?ids=` row-delta reads, `facets=none`,
//! browser SSE ticket delta fields, and index-backed query plans. CL-715 `compact_*`:
//! compact and named `task_list` rows read only the values they need.

#[path = "large_board/alloc_meter.rs"]
mod alloc_meter;
#[path = "large_board/compact_measure.rs"]
mod compact_measure;
#[path = "large_board/compact_oracle.rs"]
mod compact_oracle;
#[path = "large_board/compact_plan.rs"]
mod compact_plan;
#[path = "large_board/compact_reads.rs"]
mod compact_reads;
#[path = "large_board/compact_seed.rs"]
mod compact_seed;
#[path = "large_board/delta.rs"]
mod delta;
pub use checklist_difftest_support::identity as fixtures;
#[path = "scenario_support/generic_plan.rs"]
mod generic_plan;
pub use checklist_difftest_support::browser::net as net;
pub use checklist_difftest_support::browser::reader as reader;
pub use checklist_difftest_support::browser::seed as seed;
#[path = "large_board/wire_meter.rs"]
mod wire_meter;

use axum::http::StatusCode;
use checklist_domain::{browser_selector, identity::encode_secret};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_project_service::projects::ticket_page;
use checklist_store_projects::ReadState;
use checklist_store_runtime::identity::BrowserPeer;
use fixtures::{Fixture, Key, OTHER_PROJECT, PROJECT};
use net::{Http, body};
use reader::{LOGIN, ORIGIN, Reader, approve_projects, pair};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

const CAPTURE_FENCE: &str = include_str!(
    "../../checklist-store-project-service/src/projects/ticket_page/capture_fence.sql"
);
const FAST_BOARD: &str =
    include_str!("../../checklist-store-workspace-queries/src/ticket_page/fast_board.sql");

type CounterRow = (String, String, String, i64);

async fn assert_counters_exact(pool: &PgPool) {
    let actual: Vec<CounterRow> = sqlx::query_as(
        "SELECT project_id, bucket, status_category, ticket_count FROM checklist.ticket_category_counters \
         WHERE project_id = $1 AND ticket_count > 0 ORDER BY project_id, bucket, status_category",
    )
    .bind(PROJECT)
    .fetch_all(pool)
    .await
    .unwrap();
    let oracle: Vec<CounterRow> = sqlx::query_as(
        "SELECT project_id, bucket, status_category, count(*)::bigint FROM ( \
             SELECT t.project_id, \
                    checklist.ticket_counter_bucket(t.trashed, t.archived, checklist.ticket_counter_category(t.readiness, s.category)) AS bucket, \
                    checklist.ticket_counter_category(t.readiness, s.category) AS status_category \
             FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id \
             WHERE t.project_id = $1 AND NOT t.purged \
         ) q GROUP BY project_id, bucket, status_category ORDER BY project_id, bucket, status_category",
    )
    .bind(PROJECT)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(actual, oracle);
}

#[checklist_test_pg::pg_test]
async fn ticket_category_counters_stay_exact_across_mutations_and_status_changes() {
    let f = Fixture::new().await;
    seed::seed_tickets(&f).await;
    assert_counters_exact(&f.pool).await;
    let seed_sql = format!(
        "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         VALUES ('{PROJECT}', 'st-done', 1, 'Done', 'done', 90),
                ('{PROJECT}', 'st-active', 1, 'Active', 'active', 10)
         ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets
            (project_id, id, revision, key, title, epic_id, status_id, readiness, sort_order, archived, trashed, purged)
         VALUES
            ('{PROJECT}', 'c-draft', 1, 'ID-101', 'Draft', 'epic', 'ready', 'draft', 1, false, false, false),
            ('{PROJECT}', 'c-done', 1, 'ID-102', 'Done', 'epic', 'st-done', 'ready', 2, false, false, false),
            ('{PROJECT}', 'c-arch', 1, 'ID-103', 'Arch', 'epic', 'st-active', 'ready', 3, true, false, false),
            ('{PROJECT}', 'c-trash', 1, 'ID-104', 'Trash', 'epic', 'st-active', 'ready', 4, false, true, false);"
    );
    sqlx::raw_sql(AssertSqlSafe(seed_sql))
        .execute(&f.pool)
        .await
        .unwrap();
    assert_counters_exact(&f.pool).await;
    for stmt in [
        format!(
            "UPDATE checklist.tickets SET readiness='ready' WHERE project_id='{PROJECT}' AND id='c-draft'"
        ),
        format!(
            "UPDATE checklist.tickets SET status_id='st-active' WHERE project_id='{PROJECT}' AND id='c-draft'"
        ),
        format!(
            "UPDATE checklist.tickets SET archived=false WHERE project_id='{PROJECT}' AND id='c-arch'"
        ),
        format!(
            "UPDATE checklist.tickets SET trashed=false WHERE project_id='{PROJECT}' AND id='c-trash'"
        ),
        format!(
            "UPDATE checklist.tickets SET purged=true WHERE project_id='{PROJECT}' AND id='c-done'"
        ),
        format!(
            "UPDATE checklist.statuses SET category='blocked' WHERE project_id='{PROJECT}' AND id='st-active'"
        ),
        format!("DELETE FROM checklist.tickets WHERE project_id='{PROJECT}' AND id='c-trash'"),
    ] {
        sqlx::query(AssertSqlSafe(stmt))
            .execute(&f.pool)
            .await
            .unwrap();
        assert_counters_exact(&f.pool).await;
    }
}

#[checklist_test_pg::pg_test]
async fn keyset_paging_delta_reads_and_sse_ticket_deltas_work_end_to_end() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    seed_extra_board_rows(&f.pool).await;
    verify_native_keyset_and_delta(&f).await;
    let reader = enroll_browser(&f).await;
    let (http, _running) = Http::start(&f).await;
    verify_browser_paging_and_delta(&http, &reader).await;
    verify_browser_sse_ticket_deltas(&f, &http, &reader).await;
}

async fn seed_extra_board_rows(pool: &PgPool) {
    let sql = format!(
        "INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         VALUES ('{PROJECT}', 'st-act', 1, 'Active', 'active', 1),
                ('{PROJECT}', 'st-rev', 1, 'Review', 'review', 2)
         ON CONFLICT DO NOTHING;
         INSERT INTO checklist.epics (project_id, id, revision, key, name)
         VALUES ('{PROJECT}', 'ep-1', 1, 'ID-E2', 'Scale') ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets
            (project_id, id, revision, key, title, status_id, readiness, sort_order, epic_id, archived, trashed, purged)
         VALUES
            ('{PROJECT}', 'kb-1', 2, 'ID-10', 'First Active', 'st-act', 'ready', 1, 'ep-1', false, false, false),
            ('{PROJECT}', 'kb-2', 3, 'ID-11', 'Second Active', 'st-act', 'ready', 2, 'ep-1', false, false, false),
            ('{PROJECT}', 'kb-3', 4, 'ID-12', 'Review Item', 'st-rev', 'ready', 1, 'ep-1', false, false, false),
            ('{PROJECT}', 'kb-4', 5, 'ID-13', 'Draft Item', 'ready', 'draft', 1, 'ep-1', false, false, false),
            ('{PROJECT}', 'kb-trash', 6, 'ID-14', 'Trashed', 'st-act', 'ready', 9, 'ep-1', false, true, false);"
    );
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap();
}

fn task_ids(data: &Value) -> Vec<String> {
    data["tickets_page"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn walk_native_pages(
    tx: &mut PgConnection,
    view: &Value,
    state: &ReadState<'_>,
) -> (Vec<String>, Option<String>) {
    let mut walked = Vec::new();
    let mut cursor: Option<String> = None;
    let mut second_prev: Option<String> = None;
    for page_idx in 0..20 {
        let mut args = json!({"view": view, "limit": 2});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (data, _) = ticket_page::page(tx, Some(PROJECT), &args, state)
            .await
            .unwrap();
        let tp = &data["tickets_page"];
        if page_idx == 1 {
            second_prev = tp["previous_cursor"].as_str().map(str::to_owned);
            assert!(tp["statuses"].as_array().unwrap().is_empty());
        }
        walked.extend(task_ids(&data));
        cursor = tp["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    (walked, second_prev)
}

fn owner_read_state<'a>(
    binding: &str,
    key: &'a [u8; 32],
    grants: &'a [(String, i64)],
) -> ReadState<'a> {
    ReadState {
        binding: json!(binding),
        key,
        owner: true,
        grants,
    }
}

fn default_board_view() -> Value {
    json!({
        "surface": "tickets", "status_filter": "all", "tag_filter": "all",
        "group_by": "status", "order_by": "manual"
    })
}

async fn verify_native_keyset_and_delta(f: &Fixture) {
    let key = [7u8; 32];
    let grants = [(PROJECT.to_owned(), 1_i64)];
    let state = owner_read_state("cl695-test", &key, &grants);
    let view = default_board_view();
    let mut tx = f.pool.begin().await.unwrap();
    let (all_data, _) = ticket_page::page(
        &mut tx,
        Some(PROJECT),
        &json!({"view": view, "limit": 50}),
        &state,
    )
    .await
    .unwrap();
    let expected = task_ids(&all_data);
    assert!(expected.len() >= 6);
    let (walked, second_prev) = walk_native_pages(&mut tx, &view, &state).await;
    assert_eq!(walked, expected);

    let back_args = json!({"view": view, "limit": 2, "cursor": second_prev.unwrap()});
    let (back, _) = ticket_page::page(&mut tx, Some(PROJECT), &back_args, &state)
        .await
        .unwrap();
    assert_eq!(task_ids(&back), expected[..2]);

    let delta_args = json!({"view": view, "ids": ["kb-2", "kb-trash", "missing"]});
    let (delta, _) = ticket_page::page(&mut tx, Some(PROJECT), &delta_args, &state)
        .await
        .unwrap();
    assert_eq!(task_ids(&delta), vec!["kb-2"]);
    assert!(
        delta["tickets_page"]["statuses"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(delta["tickets_page"]["has_more"], false);
    tx.commit().await.unwrap();
}

async fn verify_browser_paging_and_delta(http: &Http, reader: &Reader) {
    let proj = browser_selector::encode(PROJECT).unwrap();
    let get = |path: &str| http.browser_request(&http.gateway, Method::GET, path, reader);
    let filter = encode_secret(
        br#"{"view":{"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"status","order_by":"manual"}}"#,
    );
    let p1 = body(get(&format!(
        "/v1/projects/{proj}/tickets?limit=2&filter={filter}&facets=none"
    )))
    .await;
    assert!(
        p1["data"]["tickets_page"]["facets"]["epics"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let next = p1["data"]["tickets_page"]["next_cursor"].as_str().unwrap();
    let p2 = body(get(&format!(
        "/v1/projects/{proj}/tickets?limit=2&filter={filter}&cursor={next}"
    )))
    .await;
    assert!(
        p2["data"]["tickets_page"]["facets"]["statuses"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        p2["data"]["tickets_page"]["units"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let delta = body(get(&format!(
        "/v1/projects/{proj}/tickets?ids=kb-1,kb-3,kb-trash,missing&facets=none&filter={filter}"
    )))
    .await;
    let units = delta["data"]["tickets_page"]["units"].as_array().unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(units[0]["ticket"]["id"], "kb-1");
    assert_eq!(units[1]["ticket"]["id"], "kb-3");
    assert_eq!(delta["data"]["tickets_page"]["has_more"], false);

    let bad = get(&format!(
        "/v1/projects/{proj}/tickets?ids=kb-1&cursor={next}"
    ))
    .send()
    .await
    .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

fn task_event(entity_id: &str) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(PROJECT.into()),
        actor: "tester".into(),
        kind: "task_updated".into(),
        entity_kind: Some("task".into()),
        entity_id: Some(entity_id.into()),
        entity_revision: Some(2),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    }
}

async fn verify_browser_sse_ticket_deltas(f: &Fixture, http: &Http, reader: &Reader) {
    let get = |path: &str| http.browser_request(&http.gateway, Method::GET, path, reader);
    let bootstrap = body(get("/v1/workspace/bootstrap")).await;
    let ev_cursor = bootstrap["event_cursor"].as_str().unwrap();
    let events = vec![task_event("kb-1"), task_event("nonexistent-secret")];
    finish_transaction(f.pool.begin().await.unwrap(), events, false)
        .await
        .unwrap();
    let mut stream = get("/v1/events")
        .header("Last-Event-ID", ev_cursor)
        .send()
        .await
        .unwrap();
    let mut buf = String::new();
    while !buf.contains("event: ready\n") {
        let chunk = stream.chunk().await.unwrap().unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    let frames: Vec<Value> = buf
        .split("\n\n")
        .filter(|frame| frame.starts_with("event: change\n"))
        .map(|frame| {
            let line = frame
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .unwrap();
            serde_json::from_str(line).unwrap()
        })
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[0]["tickets"],
        json!([{"id": "kb-1", "revision": "2"}])
    );
    assert!(frames[1].get("tickets").is_none());
}

async fn enroll_browser(f: &Fixture) -> Reader {
    let (issuer, key, session) = (
        Uuid::new_v4().to_string(),
        Key::new(),
        encode_secret(&[42; 16]),
    );
    let scope = json!([
        {"project_id": PROJECT, "capabilities": ["projects_read", "tickets_read", "events_read"]},
        {"project_id": OTHER_PROJECT, "capabilities": ["projects_read", "events_read"]}
    ]);
    let approval = approve_projects(f, &issuer, &key, scope).await;
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let credentials = pair(f, &approval, &issuer, &key, peer).await;
    Reader {
        credentials,
        key,
        session,
    }
}

#[checklist_test_pg::pg_test]
async fn cl695_plans_use_counter_tables_and_keyset_indexes() {
    let f = Fixture::new().await;
    let mut conn = f.pool.acquire().await.unwrap();
    generic_plan::install(&mut conn).await;
    let fence_str = generic_plan::explain(&mut conn, CAPTURE_FENCE).await;
    assert!(fence_str.contains("event_fence_counters"), "{fence_str}");
    assert!(
        !fence_str.contains("\"Relation Name\":\"events\""),
        "{fence_str}"
    );

    let board_sql = FAST_BOARD
        .replace("/*OP*/", ">")
        .replace("/*DIR*/", "ASC")
        .replace("/*NULLS*/", "NULLS FIRST");
    let board_str = generic_plan::explain(&mut conn, &board_sql).await;
    assert!(
        board_str.contains("ticket_category_counters"),
        "{board_str}"
    );
    assert!(
        board_str.contains("tickets_board_status_order_idx"),
        "{board_str}"
    );
}

#[path = "large_board/event_fences.rs"]
mod suite_event_fences;
