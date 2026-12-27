//! Starter integration suite for `checklist-store-ticket-browser` (CL-864 T0 / CL-913; T1 expands).

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use axum::http::StatusCode;
use checklist_domain::browser_selector;
use fixtures::{Fixture, PROJECT};
use net::{Http, body};
use reader::{LOGIN, ORIGIN, Reader};
use reqwest::Method;
use serde_json::Value;

#[tokio::test]
async fn moved_ticket_browser_reads_preserve_parity_and_visible_note_filtering() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    seed_browser_fixture(&f).await;

    let reader = reader::enroll_all(&f).await;
    let (http, _running) = Http::start(&f).await;
    let sel = browser_selector::encode(PROJECT).unwrap();

    assert_moved_routes_parity(&http, &f, &reader, &sel).await;
    assert_visible_note_rule(&http, &reader, &sel).await;
    assert_t0_query_guards_and_legacy_shapes(&http, &f, &reader, &sel).await;
}

async fn seed_browser_fixture(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,details)
             VALUES ('project-identity','triage','ID-T1',1,'Triage','{\"purpose\":\"Work\"}');
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
             VALUES ('project-identity','member',1,'triage','ticket-one',now());
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,trashed)
             VALUES ('project-identity','hidden','ID-9',1,'epic','ready','PRIVATE_MARKER','ready',true);
         INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
             VALUES ('project-identity','visible-link',1,'ticket-one','ticket-two','dependency',true,'active');
         INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
             VALUES ('project-identity','manifest',1,'ticket-one',decode(repeat('2b',32),'hex'),1,now());
         UPDATE checklist.tickets SET current_manifest_id='manifest' WHERE project_id='project-identity' AND id='ticket-one';
         INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
             VALUES ('project-identity','gate',1,'ticket-one','manifest','review','pending',now());
         INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
             VALUES ('project-identity','attempt',1,'ticket-one','implementation','released',now(),'{\"progress\":\"Checkpoint\"}');
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,details)
             VALUES ('project-identity','image',2,'ticket-one','Image','managed','available',decode(repeat('ab',32),'hex'),10,'{\"content_type\":\"image/png\"}');
         INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at)
             VALUES ('project-identity','owner-chat',1,true,now()),('project-identity','agent-chat',1,false,now());
         INSERT INTO checklist.messages(project_id,id,revision,task_id,epic_id,conversation_id,
            author,author_kind,origin,kind,effective_audience,body,created_at,details)
         VALUES
            ('project-identity','owner-note',1,'ticket-one',NULL,'owner-chat','system','system','service','note','all','Owner-visible note',now(),'{}'::jsonb),
            ('project-identity','private-note',1,'ticket-one',NULL,'agent-chat','system','system','service','note','holder','Agent recipient text',now(),'{}'::jsonb),
            ('project-identity','invalid-note',1,'ticket-one',NULL,'owner-chat','system','system','service','note','all','PRIVATE_INVALID',now(),'{\"canonical_record_invalid\":true}'::jsonb),
            ('project-identity','epic-note',1,NULL,'epic','owner-chat','system','system','service','note','all','PRIVATE_EPIC',now(),'{}'::jsonb),
            ('project-identity','orphan-note',1,NULL,NULL,'owner-chat','system','system','service','note','all','PRIVATE_ORPHAN',now(),'{}'::jsonb),
            ('project-identity','trashed-note',1,'hidden',NULL,'owner-chat','system','system','service','note','all','PRIVATE_TRASHED',now(),'{}'::jsonb);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn assert_moved_routes_parity(http: &Http, f: &Fixture, reader: &Reader, sel: &str) {
    let routes = [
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
    ];
    for path in routes {
        let browser = body(http.browser_request(&http.gateway, Method::GET, &path, reader)).await;
        let owner = body(
            http.native
                .get(format!("{}/v1/owner/web{path}", http.url))
                .bearer_auth(&f.owner.access_token),
        )
        .await;
        assert_eq!(browser, owner, "browser vs owner-web parity on {path}");
        assert_eq!(browser["data"]["schema_version"], 1, "{path}");
    }
}

async fn assert_visible_note_rule(http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/history?task_id=ticket-one");
    let history = body(http.browser_request(&http.gateway, Method::GET, &path, reader)).await;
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

async fn assert_t0_query_guards_and_legacy_shapes(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    for bad in [
        "/v1/projects?state=archived".to_owned(),
        format!("/v1/projects/{sel}/history"),
        format!("/v1/projects/{sel}/history?task_id=ticket-one&triage_id=triage"),
        format!("/v1/projects/{sel}/history?triage_id=triage"),
    ] {
        let b = http
            .browser_request(&http.gateway, Method::GET, &bad, reader)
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

    let project = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("/v1/projects/{sel}"),
        reader,
    ))
    .await;
    assert!(project["data"]["item"].get("default_view").is_none());

    let att = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("/v1/projects/{sel}/tickets/ticket-one/attachments"),
        reader,
    ))
    .await;
    let row = &att["data"]["rows"][0];
    for key in [
        "revision",
        "size",
        "description",
        "kept",
        "cleaned_at",
        "is_reference",
        "added_at",
    ] {
        assert!(row.get(key).is_none(), "legacy attachment leaked {key}");
    }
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
