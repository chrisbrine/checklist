//! CL-592: a reader with more than 32 live projects reads its whole project
//! list, bootstrap, live events and cross-project pages, up to the
//! authorization-read ceiling; a long project list pages by bytes.

use super::fixtures::{Fixture, PROJECT};
use super::net::{Http, body};
use super::reader::{self, Reader};
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};
use checklist_domain::protocol::PAGE_BYTES;
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_identity::browser::BrowserGrantChange;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Insert live projects (with their fences) in one round trip each.
pub(super) async fn seed_projects(f: &Fixture, ids: &[String], names: &[String]) {
    sqlx::query(
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         SELECT id,1,name,'PP','owner_only',1,1,1,1,30,1,1,1 FROM unnest($1::text[],$2::text[]) AS s(id,name)",
    )
    .bind(ids)
    .bind(names)
    .execute(&f.pool)
    .await
    .unwrap();
    for sql in [
        "INSERT INTO checklist.project_work_fences SELECT id FROM unnest($1::text[]) id",
        "INSERT INTO checklist.project_removal_fences (project_id) SELECT id FROM unnest($1::text[]) id",
    ] {
        sqlx::query(sql).bind(ids).execute(&f.pool).await.unwrap();
    }
}

/// Grant the reader every capability on `ids` through the operator command.
pub(super) async fn grant_all(f: &Fixture, reader: &Reader, ids: &[String]) {
    let mut scope = reader.set_scope(1);
    scope.projects = ids
        .iter()
        .map(|id| BrowserGrantChange {
            project_id: id.clone(),
            capabilities: BrowserCapability::ALL.to_vec(),
            expected_generation: None,
        })
        .collect();
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
}

fn project_ids(value: &Value) -> Vec<String> {
    value["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|project| project["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn seed_ticket(f: &Fixture, project: &str) {
    for sql in [
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
           VALUES ($1,'ready',1,'Ready','queued',1)",
        "INSERT INTO checklist.epics (project_id,id,key,revision,name) VALUES ($1,'epic','PP-E1',1,'Epic')",
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
           VALUES ($1,'many-ticket','PP-1',1,'epic','ready','Beyond thirty-two','ready')",
    ] {
        sqlx::query(sql).bind(project).execute(&f.pool).await.unwrap();
    }
}

fn change(project: &str) -> EventDraft {
    EventDraft {
        id: uuid::Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        entity_id: Some("many-ticket".into()),
        actor: "fixture".into(),
        kind: "fixture_update".into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    }
}

/// Forty granted projects: the list, bootstrap, the cross-project ticket page
/// and the live stream all include the 41st project the reader sees.
#[tokio::test]
async fn reader_with_more_than_32_projects_reads_every_surface() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let ids: Vec<String> = (0..40).map(|n| format!("many-{n:04}")).collect();
    seed_projects(&f, &ids, &ids).await;
    let last = ids.last().unwrap().as_str();
    seed_ticket(&f, last).await;
    grant_all(&f, &reader, &ids).await;
    let (http, _running) = Http::start(&f).await;
    let get = |path: &str| http.browser_request(&http.gateway, Method::GET, path, &reader);
    let listed = body(get("/v1/projects")).await;
    let listed_ids = project_ids(&listed["data"]);
    assert!(listed_ids.len() > 40 && listed_ids.contains(&PROJECT.to_owned()));
    assert!(ids.iter().all(|id| listed_ids.contains(id)), "{listed}");
    assert_eq!(listed["data"]["has_more"], false);
    assert!(listed["data"]["next_cursor"].is_null());
    let bootstrap = body(get("/v1/workspace/bootstrap")).await;
    assert_eq!(project_ids(&bootstrap["data"]), listed_ids);
    assert_eq!(bootstrap["events_covered"], true);
    let cursor = bootstrap["event_cursor"].as_str().unwrap().to_owned();
    let tickets = body(get("/v1/tickets")).await;
    assert!(tickets.to_string().contains("many-ticket"), "{tickets}");
    let requests = get("/v1/workspace?surface=requests").send().await.unwrap();
    assert_eq!(requests.status(), StatusCode::OK);
    finish_transaction(f.pool.begin().await.unwrap(), vec![change(last)], false)
        .await
        .unwrap();
    let mut stream = get("/v1/events")
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let frame = stream.chunk().await.unwrap().unwrap();
    let text = std::str::from_utf8(&frame).unwrap();
    assert!(text.contains(r#""project_id":"many-0039""#), "{text}");
}

/// A reader holding the full bound (2,048 projects) with the longest IDs and
/// names reads them all over byte-bounded pages; a list that changes between
/// pages answers CURSOR_RESET instead of skipping or repeating projects.
#[tokio::test]
async fn reader_at_the_bound_pages_its_whole_project_list() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let held = visible_count(&f, &reader).await;
    let ids: Vec<String> = (0..BROWSER_PROJECT_LIMIT - held)
        .map(|n| format!("{n:04}{}", "x".repeat(508)))
        .collect();
    let names = vec!["\u{1F4CB}".repeat(256); ids.len()];
    seed_projects(&f, &ids, &names).await;
    grant_all(&f, &reader, &ids).await;
    let (http, _running) = Http::start(&f).await;
    let get = |path: &str| http.browser_request(&http.gateway, Method::GET, path, &reader);
    let mut seen = BTreeSet::new();
    let mut cursors = Vec::new();
    let mut page = list_page(&http, &reader, "/v1/projects", &mut seen).await;
    while let Some(next) = page["next_cursor"].as_str().map(str::to_owned) {
        let path = format!("/v1/projects?cursor={next}");
        page = list_page(&http, &reader, &path, &mut seen).await;
        cursors.push(next);
    }
    assert!(
        !cursors.is_empty(),
        "5 MiB of projects needs more than one page"
    );
    assert_eq!(seen.len(), BROWSER_PROJECT_LIMIT);
    let bootstrap = body(get("/v1/workspace/bootstrap")).await;
    assert_eq!(bootstrap["data"]["has_more"], true);
    assert_eq!(bootstrap["events_covered"], true);
    sqlx::query("UPDATE checklist.projects SET name='Renamed' WHERE id=$1")
        .bind(&ids[0])
        .execute(&f.pool)
        .await
        .unwrap();
    let stale = format!("/v1/projects?cursor={}", cursors[0]);
    let reset = get(&stale).send().await.unwrap();
    assert_eq!(reset.status(), StatusCode::CONFLICT);
    let error: Value = serde_json::from_str(&reset.text().await.unwrap()).unwrap();
    assert_eq!(error["error"]["code"], "CURSOR_RESET");
}

/// One project list page within the page cap; its projects are new to `seen`
/// and `has_more` agrees with its cursor.
async fn list_page(http: &Http, reader: &Reader, path: &str, seen: &mut BTreeSet<String>) -> Value {
    let response = http
        .browser_request(&http.gateway, Method::GET, path, reader)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = response.text().await.unwrap();
    assert!(text.len() <= PAGE_BYTES);
    let page: Value = serde_json::from_str(&text).unwrap();
    let data = page["data"].clone();
    assert!(project_ids(&data).into_iter().all(|id| seen.insert(id)));
    assert_eq!(data["has_more"], data["next_cursor"].is_string());
    data
}

/// How many projects the reader already sees before the test seeds more.
async fn visible_count(f: &Fixture, reader: &Reader) -> usize {
    let (_tx, read) = f
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    read.grants().len()
}
