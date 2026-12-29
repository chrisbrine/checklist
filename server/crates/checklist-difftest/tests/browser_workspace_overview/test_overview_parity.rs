use crate::fixtures::{Fixture, PROJECT};
use crate::helpers::{
    browser_get, fetch_native_overview, get_error, get_no_store_data, owner_web_get, p1,
};
use crate::net::Http;
use crate::reader;
use crate::seed::{
    insert_open_ticket, insert_project, seed_overview_eligibility_fixture, seed_work_health_fixture,
};
use reqwest::StatusCode;
use serde_json::Value;

pub(crate) async fn run_eligibility_and_cutoff_parity() {
    let fixture = Fixture::new().await;
    seed_overview_eligibility_fixture(&fixture).await;
    let reader = reader::enroll_all(&fixture).await;
    let (http, _run) = Http::start(&fixture).await;

    let since = "2026-12-01T00:00:00Z";
    let native = fetch_native_overview(
        &http,
        &fixture,
        &[
            ("surface", "overview"),
            ("project_id", PROJECT),
            ("since", since),
        ],
    )
    .await;

    let owner_web = shared_groups(&http, &fixture, &reader, Some(since)).await;

    assert_group_totals_match_native(&native, &owner_web);
    assert_reviews_and_cutoff(&owner_web);
    verify_focused_group(&http, &fixture, &reader, &owner_web, ("needs_review", None)).await;
    verify_focused_group(
        &http,
        &fixture,
        &reader,
        &owner_web,
        ("completed_since", Some(since)),
    )
    .await;
    verify_focused_group_cursors(&http, &fixture, &reader).await;
}

pub(crate) async fn run_work_health_parity() {
    let fixture = Fixture::new().await;
    seed_work_health_fixture(&fixture).await;
    sqlx::query(
        "UPDATE checklist.attempts SET health_progress_at = now() - CASE task_id
             WHEN 'stale' THEN interval '30 minutes' ELSE interval '29 minutes' END
         WHERE project_id=$1 AND task_id IN ('stale', 'working')",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let reader = reader::enroll_all(&fixture).await;
    let (http, _run) = Http::start(&fixture).await;

    let native = fetch_native_overview(
        &http,
        &fixture,
        &[("surface", "overview"), ("project_id", PROJECT)],
    )
    .await;
    let owner_web = shared_groups(&http, &fixture, &reader, None).await;

    for group in ["needs_active", "needs_quiet", "needs_recovery"] {
        let expected = native["groups"][group]["total"]
            .as_i64()
            .unwrap()
            .to_string();
        assert_eq!(owner_web["groups"][group]["total"], expected, "{group}");
        assert_order(&native, &owner_web, group);
    }
    assert_work_health_rows(&owner_web);
    for surface in ["needs_active", "needs_quiet", "needs_recovery"] {
        verify_focused_group(&http, &fixture, &reader, &owner_web, (surface, None)).await;
    }
}

async fn fetch_overview_pair(
    http: &Http,
    fixture: &Fixture,
    reader: &reader::Reader,
    surface: &str,
    since: Option<&str>,
    limit: Option<u32>,
) -> (Value, Value) {
    let mut path = format!(
        "/v1/workspace/overview?surface={surface}&project_id={}",
        p1(PROJECT)
    );
    if let Some(max) = limit {
        path.push_str(&format!("&limit={max}"));
    }
    if let Some(cutoff) = since {
        path.push_str(&format!("&since={cutoff}"));
    }
    let owner = get_no_store_data(owner_web_get(http, fixture, &path)).await;
    let browser = get_no_store_data(browser_get(http, reader, &path)).await;
    (owner, browser)
}

async fn verify_focused_group(
    http: &Http,
    fixture: &Fixture,
    reader: &reader::Reader,
    overview: &Value,
    (surface, since): (&str, Option<&str>),
) {
    let (owner, browser) =
        fetch_overview_pair(http, fixture, reader, surface, since, Some(50)).await;
    assert_eq!(owner, browser, "focused {surface} parity");
    assert_eq!(owner["surface"], surface);
    let expected = &overview["groups"][surface];
    assert_eq!(owner["total"], expected["total"], "focused {surface} total");
    let rows = row_ids(&owner["rows"]);
    assert!(!rows.is_empty(), "focused {surface} must return rows");
    assert_eq!(rows, row_ids(&expected["rows"]), "focused {surface} rows");
}

async fn shared_groups(
    http: &Http,
    fixture: &Fixture,
    reader: &reader::Reader,
    since: Option<&str>,
) -> Value {
    let (owner, browser) =
        fetch_overview_pair(http, fixture, reader, "overview", since, None).await;
    assert_eq!(owner["groups"], browser["groups"]);
    let scope = serde_json::json!({"project_id": PROJECT}).to_string();
    let body = serde_json::json!({"data": &owner}).to_string();
    assert!(checklist_web_core::decode_workspace_overview(&body, &scope).is_ok());
    owner
}

fn assert_group_totals_match_native(native: &Value, shared: &Value) {
    assert_eq!(shared["schema_version"], 1);
    assert_eq!(shared["workspace_version"], 1);
    assert_eq!(shared["surface"], "overview");
    for group in [
        "project_counts",
        "needs_pickup",
        "needs_review",
        "recent_reviews",
        "completed_since",
    ] {
        let expected = native["groups"][group]["total"]
            .as_i64()
            .unwrap()
            .to_string();
        assert_eq!(shared["groups"][group]["total"], expected, "group {group}");
        assert_order(native, shared, group);
    }
}

fn row_ids(list: &Value) -> Vec<Value> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect()
}

fn assert_order(native: &Value, shared: &Value, group: &str) {
    assert_eq!(
        row_ids(&native["groups"][group]["rows"]),
        row_ids(&shared["groups"][group]["rows"]),
        "{group} order"
    );
}

fn assert_reviews_and_cutoff(shared: &Value) {
    let reviews = shared["groups"]["recent_reviews"]["rows"]
        .as_array()
        .unwrap();
    assert_eq!(reviews.len(), 3);
    assert_eq!(reviews[0]["id"], "review-4");
    assert_eq!(reviews[0]["key"], "review-ticket");
    assert!(reviews[0].get("actor").is_none());

    let completed_ids: Vec<&str> = shared["groups"]["completed_since"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(completed_ids.contains(&"done-ticket"));
    assert!(completed_ids.contains(&"imported-done"));
    assert!(completed_ids.contains(&"archived-done"));
    assert!(!completed_ids.contains(&"tie-done"));
    assert!(!completed_ids.contains(&"old-done"));
}

fn assert_work_health_rows(shared: &Value) {
    let active = shared["groups"]["needs_active"]["rows"].as_array().unwrap();
    let owner_row = active.iter().find(|r| r["id"] == "owner-work").unwrap();
    assert_eq!(owner_row["attempt"]["state"], "owner");
    assert_eq!(owner_row["attempt"]["handler"], "You");
    for id in ["working", "resource-wait", "accepted-child"] {
        assert!(
            active.iter().any(|r| r["id"] == id),
            "{id} should be active"
        );
    }
    assert!(active.iter().all(|r| r["id"] != "active-review"));
    assert_eq!(shared["groups"]["needs_quiet"]["rows"][0]["id"], "stale");

    let recovery = shared["groups"]["needs_recovery"]["rows"]
        .as_array()
        .unwrap();
    for (id, state) in [("ended", "ended"), ("fenced", "unknown")] {
        let row = recovery.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(row["attempt"]["state"], state);
    }
    let raw = shared.to_string();
    assert!(!raw.contains("attempt_id"));
    assert!(!raw.contains("session_id"));
}

async fn verify_focused_group_cursors(http: &Http, fixture: &Fixture, reader: &reader::Reader) {
    let page1 = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview?surface=needs_pickup&limit=1",
    ))
    .await;
    assert_eq!(page1["surface"], "needs_pickup");
    assert_eq!(page1["has_more"], true);
    let next = page1["next_cursor"].as_str().unwrap().to_owned();

    for bad_path in [
        format!("/v1/workspace/overview?surface=needs_review&limit=1&cursor={next}"),
        format!("/v1/workspace/overview?surface=needs_pickup&limit=50&cursor={next}"),
    ] {
        let (status, code) = get_error(browser_get(http, reader, &bad_path)).await;
        assert_eq!(
            (status, code.as_str()),
            (StatusCode::CONFLICT, "CURSOR_RESET")
        );
    }

    let page2 = get_no_store_data(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview?surface=needs_pickup&limit=1&cursor={next}"),
    ))
    .await;
    assert_ne!(page2["rows"][0]["id"], page1["rows"][0]["id"]);
    let prev = page2["previous_cursor"].as_str().unwrap();
    let back = get_no_store_data(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview?surface=needs_pickup&limit=1&cursor={prev}"),
    ))
    .await;
    assert_eq!(back["rows"][0]["id"], page1["rows"][0]["id"]);

    sqlx::query(
        "UPDATE checklist.tickets SET title = 'Mutated'
         WHERE project_id = $1 AND id = 'pickup-new'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, code) = get_error(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview?surface=needs_pickup&limit=1&cursor={next}"),
    ))
    .await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::CONFLICT, "CURSOR_RESET")
    );
}

pub(crate) async fn run_global_project_ranking() {
    let fixture = Fixture::new().await;
    seed_ranking_projects(&fixture).await;
    let (http, _run) = Http::start(&fixture).await;

    let combined = get_no_store_data(owner_web_get(
        &http,
        &fixture,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    let pc = &combined["groups"]["project_counts"];
    let rows = pc["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 20);
    assert_eq!(pc["has_more"], true);
    assert!(pc["next_cursor"].is_string());
    assert_top_three_ranked(rows);

    let focused = get_no_store_data(owner_web_get(
        &http,
        &fixture,
        "/v1/workspace/overview?surface=project_counts&limit=50",
    ))
    .await;
    let all_rows = focused["rows"].as_array().unwrap();
    assert_top_three_ranked(all_rows);
    assert_eq!(focused["total"], all_rows.len().to_string());
}

async fn seed_ranking_projects(fixture: &Fixture) {
    for n in 1..=22 {
        let id = format!("rank-{n:02}");
        let name = format!("Proj {n}");
        let prefix = format!("R{n}");
        insert_project(fixture, &id, &name, &prefix, false).await;
        let open = if n == 2 || n == 10 { 4 } else { 1 };
        for t in 0..open {
            let tid = format!("t-{t}");
            let key = format!("R{n}-{t}");
            insert_open_ticket(fixture, &id, &tid, &key, "queued", "Open").await;
        }
    }
    insert_project(fixture, "zz-top", "Zulu Top", "ZT", false).await;
    for t in 0..12 {
        let tid = format!("z-{t}");
        let key = format!("ZT-{t}");
        insert_open_ticket(fixture, "zz-top", &tid, &key, "queued", "Top").await;
    }
}

fn assert_top_three_ranked(rows: &[Value]) {
    assert_eq!(rows[0]["project_id"], "zz-top");
    assert_eq!(rows[0]["ticket_count"], "12");
    assert_eq!(rows[1]["project_id"], "rank-02");
    assert_eq!(rows[1]["ticket_count"], "4");
    assert_eq!(rows[2]["project_id"], "rank-10");
    assert_eq!(rows[2]["ticket_count"], "4");
}
