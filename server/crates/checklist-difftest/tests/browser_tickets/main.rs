//! PostgreSQL integration suite for `checklist-store-ticket-browser` and CL-914 (CL-864 T1).

#[path = "../browser_support/mod.rs"]
mod browser_support;
pub use browser_support::{fixtures, net, reader, seed};
#[path = "../browser_reader_m2/seed.rs"]
pub mod m2_seed;

mod archived_and_bulk;
#[path = "../browser_support/checked_reads.rs"]
mod checked_reads;
mod freshness;
mod helpers;
mod step;
mod trash_and_media;
mod triages_and_epics;

use axum::http::StatusCode;
use fixtures::Fixture;
use helpers::{assert_parity, get_browser, setup_seeded, start_env};
use net::Http;
use serde_json::Value;

#[tokio::test]
async fn moved_ticket_browser_reads_preserve_parity_and_visible_note_filtering() {
    let f = setup_seeded().await;
    seed_hidden_notes(&f).await;
    let env = start_env(f).await;

    assert_moved_routes_parity(&env.http, &env.f, &env.reader, &env.sel).await;
    assert_visible_note_rule(&env.http, &env.reader, &env.sel).await;
    assert_history_query_guards(&env.http, &env.f, &env.reader, &env.sel).await;

    // The archived list has a row only with an archived project.
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(fixtures::OTHER_PROJECT)
        .execute(&env.f.pool)
        .await
        .unwrap();
    for (address, _) in checked_reads::examples("browser_tickets", &env.sel) {
        let reply = helpers::get_owner_web(&env.http, &env.f, &address).await;
        let text = reply.to_string();
        let is_empty = ["rows", "projects", "units"].map(|list| format!("\"{list}\":[]"));
        assert!(
            !is_empty.iter().any(|list| text.contains(list)),
            "{address} is empty"
        );
    }
}

async fn assert_moved_routes_parity(http: &Http, f: &Fixture, reader: &reader::Reader, sel: &str) {
    for path in [
        "/v1/tickets".to_owned(),
        format!("/v1/projects/{sel}/tickets?text=First"),
        format!("/v1/projects/{sel}/triages"),
        format!("/v1/projects/{sel}/triages?triage_id=triage"),
        format!("/v1/projects/{sel}/epics"),
        format!("/v1/projects/{sel}/tickets/ticket-one"),
        format!("/v1/projects/{sel}/tickets/ticket-one/attempts"),
        format!("/v1/projects/{sel}/tickets/ticket-one/review"),
        format!("/v1/projects/{sel}/tickets/ticket-one/relations"),
        format!("/v1/projects/{sel}/tickets/ticket-one/attachments"),
        format!("/v1/projects/{sel}/history?task_id=ticket-one"),
        format!("/v1/projects/{sel}/history?triage_id=triage"),
    ] {
        let reply = assert_parity(http, f, reader, &path).await;
        assert_eq!(reply["data"]["schema_version"], 1, "{path}");
    }
}

async fn assert_visible_note_rule(http: &Http, reader: &reader::Reader, sel: &str) {
    let history = get_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/history?task_id=ticket-one"),
    )
    .await;
    let rows = history["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "owner-note");
    let text = history.to_string();
    for secret in [
        "PRIVATE_INVALID",
        "PRIVATE_EPIC",
        "PRIVATE_ORPHAN",
        "PRIVATE_TRASHED",
        "Agent recipient text",
    ] {
        assert!(!text.contains(secret), "leaked {secret} in ticket history");
    }
}

async fn assert_history_query_guards(http: &Http, f: &Fixture, reader: &reader::Reader, sel: &str) {
    for bad in [
        format!("/v1/projects/{sel}/history"),
        format!("/v1/projects/{sel}/history?task_id=ticket-one&triage_id=triage"),
    ] {
        let b = http
            .browser_request(&http.gateway, reqwest::Method::GET, &bad, reader)
            .send()
            .await
            .unwrap();
        assert_eq!(b.status(), StatusCode::BAD_REQUEST, "browser {bad}");
        let o = http
            .native
            .get(format!("{}/v1/owner/web{bad}", http.url))
            .bearer_auth(&f.owner.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(o.status(), StatusCode::BAD_REQUEST, "owner {bad}");
    }
}

async fn seed_hidden_notes(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,epic_id,conversation_id,
            author,author_kind,origin,kind,effective_audience,body,created_at,details)
         VALUES
            ('project-identity','invalid-note',1,'ticket-one',NULL,'owner-chat','system','system','service','note','all','PRIVATE_INVALID',now(),'{\"canonical_record_invalid\":true}'::jsonb),
            ('project-identity','epic-note',1,NULL,'epic','owner-chat','system','system','service','note','all','PRIVATE_EPIC',now(),'{}'::jsonb),
            ('project-identity','orphan-note',1,NULL,NULL,'owner-chat','system','system','service','note','all','PRIVATE_ORPHAN',now(),'{}'::jsonb),
            ('project-identity','trashed-note',1,'hidden',NULL,'owner-chat','system','system','service','note','all','PRIVATE_TRASHED',now(),'{}'::jsonb);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

#[test]
fn shared_change_families_fixture_is_valid() {
    let raw = include_str!("../../../../../apps/macos/Tests/Shared/change-families.json");
    let parsed: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["cases"].as_array().unwrap().len(), 27);
    assert_eq!(parsed["quiet_families"].as_array().unwrap().len(), 15);
    assert_eq!(parsed["validator_only"].as_object().unwrap().len(), 5);
    assert_eq!(parsed["new_read_families"].as_object().unwrap().len(), 11);
}
