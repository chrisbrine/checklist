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

#[tokio::test]
async fn mixed_grants_ignore_only_hidden_work_changes() {
    let (f, http, _running) = start_people_fixture().await;
    let reader = enroll_projects(
        &f,
        json!([
            {"project_id":PROJECT,"capabilities":["projects_read","agents_read","tickets_read"]},
            {"project_id":OTHER_PROJECT,"capabilities":["projects_read","agents_read"]}
        ]),
        91,
    )
    .await;
    let mut pages = Vec::new();
    for path in [
        "/v1/agents/roster?view=work&limit=1",
        "/v1/agents?view=work&limit=1",
    ] {
        let (first, _) = browser_json(&http, &reader, path).await;
        let other = &first["data"]["rows"][0];
        assert_eq!(other["project_id"], OTHER_PROJECT);
        assert!(!other.to_string().contains("\"work\""));
        pages.push(continuation(path, &first, "next_cursor"));
    }
    ticket_change(&f, OTHER_PROJECT, "outside").await;
    for path in &pages {
        let (second, _) = browser_json(&http, &reader, path).await;
        assert_eq!(second["data"]["rows"][0]["project_id"], PROJECT);
    }
    ticket_change(&f, PROJECT, "task-impl").await;
    for path in &pages {
        reset(get_browser(&http, &reader, path).await).await;
    }
}

#[tokio::test]
async fn quiet_transition_resets_roster_and_sessions_without_an_event() {
    let (f, http, _running) = start_people_fixture().await;
    let (reader, _) = enroll_agent_pair(&f, 93).await;
    let roster = "/v1/agents/roster?view=work&limit=1";
    let sessions = "/v1/agents?view=work&limit=1";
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

#[tokio::test]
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
