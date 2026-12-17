//! CL-694 Part 2: exact invalidation across every mutation/authority/epoch change and
//! end-to-end HTTP gateway + native 304 passthrough tests.

use super::caching_fixture::MeasuredFixture;
use super::caching_part2::{body_json, owner_write, read_rich, rich_spec, send_owner_note};
use super::fixtures::PROJECT;
use super::net::Http;
use super::start_m2_http;
use axum::http::{StatusCode, header};
use checklist_domain::browser_selector;
use checklist_domain::identity::BrowserCapability;
use checklist_store_core::{AuthError, Error};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_identity::browser::{BrowserGrantChange, BrowserScopeChange};
use checklist_store_projects::{Read, ReadError};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserProjection,
        browser_protocol::{ReadKind, ReadQuery},
    },
};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn cl694_part2_exact_invalidation_never_stale_304() {
    let m = MeasuredFixture::new().await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    assert_ticket_invalidation(&m, &key, &selector).await;
    assert_note_and_attachment_invalidation(&m, &key, &selector).await;
    assert_taxonomy_invalidation(&m, &key, &selector).await;
    assert_epic_invalidation(&m, &key, &selector).await;
    assert_project_policy_invalidation(&m, &key, &selector).await;
    assert_scope_and_restart_invalidation(&m, &key, &selector).await;
    assert_epoch_bump_invalidation(&m, &key, &selector).await;
}

async fn assert_ticket_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let tickets_q = ReadQuery::parse(ReadKind::Tickets, None).unwrap();
    let detail_q = ReadQuery::parse(ReadKind::Ticket, None).unwrap();
    let t_before = read_rich(m, key, rich_spec(ReadKind::Tickets, selector, None, &tickets_q, BrowserCapability::TicketsRead, None)).await.unwrap().etag.unwrap();
    let d_before = read_rich(m, key, rich_spec(ReadKind::Ticket, selector, Some(&m.ticket_id), &detail_q, BrowserCapability::TicketDetailRead, None)).await.unwrap().etag.unwrap();

    owner_write(m, "task_create", &json!({"title": "Created ticket", "kind": "work", "epic_id": "epic-cache-1"})).await;
    let after_create = read_rich(m, key, rich_spec(ReadKind::Tickets, selector, None, &tickets_q, BrowserCapability::TicketsRead, Some(&t_before))).await.unwrap();
    assert!(!after_create.not_modified);
    let t_after_create = after_create.etag.unwrap();

    owner_write(m, "task_edit", &json!({"task_id": m.ticket_id, "expected_revision": 1, "patch": {"title": "Edited title"}})).await;
    let d_after_edit = read_rich(m, key, rich_spec(ReadKind::Ticket, selector, Some(&m.ticket_id), &detail_q, BrowserCapability::TicketDetailRead, Some(&d_before))).await.unwrap();
    assert!(!d_after_edit.not_modified && body_json(&d_after_edit.body)["data"]["item"]["summary"]["title"] == "Edited title");
    let d_tag2 = d_after_edit.etag.unwrap();

    sqlx::query("INSERT INTO checklist.statuses (project_id,id,revision,name,category,color,sort_order,retired) VALUES ($1,'status-parked',1,'Parked','parked','gray',3,false)")
        .bind(PROJECT).execute(&m.f.pool).await.unwrap();
    owner_write(m, "task_transition", &json!({"task_id": m.ticket_id, "expected_revision": 2, "action": "park", "status_id": "status-parked"})).await;
    let d_after = read_rich(m, key, rich_spec(ReadKind::Ticket, selector, Some(&m.ticket_id), &detail_q, BrowserCapability::TicketDetailRead, Some(&d_tag2))).await.unwrap();
    let t_after = read_rich(m, key, rich_spec(ReadKind::Tickets, selector, None, &tickets_q, BrowserCapability::TicketsRead, Some(&t_after_create))).await.unwrap();
    assert!(!d_after.not_modified && !t_after.not_modified);
}

async fn assert_note_and_attachment_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let hist_q = ReadQuery::parse(ReadKind::History, Some("task_id=ticket-cache-1")).unwrap();
    let att_q = ReadQuery::parse(ReadKind::Attachments, None).unwrap();
    let h_before = read_rich(m, key, rich_spec(ReadKind::History, selector, None, &hist_q, BrowserCapability::TicketDetailRead, None)).await.unwrap().etag.unwrap();
    let a_before = read_rich(m, key, rich_spec(ReadKind::Attachments, selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, None)).await.unwrap().etag.unwrap();

    send_owner_note(m, "Fresh note").await;
    let h_after = read_rich(m, key, rich_spec(ReadKind::History, selector, None, &hist_q, BrowserCapability::TicketDetailRead, Some(&h_before))).await.unwrap();
    assert!(!h_after.not_modified);

    let mut tx = m.f.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.attachments (project_id,id,revision,task_id,name,mode,availability,sha256,size,details) VALUES ($1,'att-cache-1',1,$2,'spec.txt','managed','available',decode(repeat('cd',32),'hex'),4,'{\"content_type\":\"text/plain\"}')")
        .bind(PROJECT).bind(&m.ticket_id).execute(&mut *tx).await.unwrap();
    finish_transaction(
        tx,
        vec![EventDraft {
            id: Uuid::new_v4(), project_id: Some(PROJECT.into()), entity_id: Some("att-cache-1".into()),
            actor: "owner".into(), kind: "attachment_added".into(), entity_kind: Some("attachment".into()),
            entity_revision: Some(1), visibility: "owner".into(), visibility_key: None,
            owner_proof_id: None, payload: json!({"task_id": m.ticket_id}),
        }],
        false,
    ).await.unwrap();
    let a_after = read_rich(m, key, rich_spec(ReadKind::Attachments, selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, Some(&a_before))).await.unwrap();
    assert!(!a_after.not_modified);
}

async fn assert_taxonomy_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let tax_q = ReadQuery::parse(ReadKind::Taxonomy, None).unwrap();
    let epics_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let tax_tag = read_rich(m, key, rich_spec(ReadKind::Taxonomy, selector, None, &tax_q, BrowserCapability::ProjectsRead, None)).await.unwrap().etag.unwrap();
    let native_tax = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Taxonomy(PROJECT), &json!({}), None).await.unwrap().etag;
    let epics_tag = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, None)).await.unwrap().etag.unwrap();
    let native_epics = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Epics(PROJECT), &json!({}), None).await.unwrap().etag;

    owner_write(m, "status_create", &json!({"expected_taxonomy_revision": 1, "name": "Verify", "category": "active", "color": "teal"})).await;
    let b_tax = read_rich(m, key, rich_spec(ReadKind::Taxonomy, selector, None, &tax_q, BrowserCapability::ProjectsRead, Some(&tax_tag))).await.unwrap();
    let n_tax = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Taxonomy(PROJECT), &json!({}), Some(&native_tax)).await.unwrap();
    let b_ep = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, Some(&epics_tag))).await.unwrap();
    let n_ep = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Epics(PROJECT), &json!({}), Some(&native_epics)).await.unwrap();
    assert!(!b_tax.not_modified && n_tax.data != Value::Null && !b_ep.not_modified && n_ep.data != Value::Null);
}

async fn assert_epic_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let epics_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let e_tag1 = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, None)).await.unwrap().etag.unwrap();
    owner_write(m, "epic_create", &json!({"name": "Temp Epic"})).await;
    let e_after_create = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, Some(&e_tag1))).await.unwrap();
    let e_tag2 = e_after_create.etag.unwrap();
    let new_epic_id: String = sqlx::query_scalar("SELECT id::text FROM checklist.epics WHERE project_id=$1 AND name='Temp Epic'").bind(PROJECT).fetch_one(&m.f.pool).await.unwrap();
    owner_write(m, "epic_edit", &json!({"epic_id": new_epic_id, "expected_revision": 1, "name": "Renamed Temp Epic"})).await;
    let e_after_edit = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, Some(&e_tag2))).await.unwrap();
    let e_tag3 = e_after_edit.etag.unwrap();
    sqlx::query("UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1 WHERE singleton").execute(&m.f.pool).await.unwrap();
    let e_after_epoch = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, Some(&e_tag3))).await.unwrap();
    assert!(!e_after_create.not_modified && !e_after_edit.not_modified && !e_after_epoch.not_modified);
}

async fn assert_project_policy_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let pol_q = ReadQuery::parse(ReadKind::Policy, None).unwrap();
    let proj_tag = m.f.service.project_access().browser_read(m.browser_request(), key, BrowserProjection::Projects(None), false, None).await.unwrap().etag.unwrap();
    let pol_tag = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, None)).await.unwrap().etag.unwrap();
    let native_proj = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Projects, &json!({}), None).await.unwrap().etag;
    let cur_rev: i64 = sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1").bind(PROJECT).fetch_one(&m.f.pool).await.unwrap();
    owner_write(m, "project_edit", &json!({"expected_revision": cur_rev, "name": "Renamed Board"})).await;
    let b_proj = m.f.service.project_access().browser_read(m.browser_request(), key, BrowserProjection::Projects(None), false, Some(&proj_tag)).await.unwrap();
    let n_proj = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Projects, &json!({}), Some(&native_proj)).await.unwrap();
    let b_pol_same = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, Some(&pol_tag))).await.unwrap();
    sqlx::query("UPDATE checklist.projects SET policy_revision=policy_revision+1 WHERE id=$1").bind(PROJECT).execute(&m.f.pool).await.unwrap();
    let b_pol_diff = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, Some(&pol_tag))).await.unwrap();
    assert!(!b_proj.not_modified && n_proj.data != Value::Null && b_pol_same.not_modified && !b_pol_diff.not_modified);
}

async fn assert_scope_and_restart_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let epics_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let pol_q = ReadQuery::parse(ReadKind::Policy, None).unwrap();
    let epics_tag = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, None)).await.unwrap().etag.unwrap();
    let pol_tag = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, None)).await.unwrap().etag.unwrap();

    m.f.service.set_browser_reader_scope(&m.f.operator, BrowserScopeChange {
        issuer_id: m.browser_issuer.clone(),
        expected_issuer_generation: 1,
        projects: vec![BrowserGrantChange { project_id: PROJECT.into(), capabilities: vec![BrowserCapability::ProjectsRead], expected_generation: Some(1) }],
        reason: "narrow scope".into(),
    }).await.unwrap();
    let revoked = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &epics_q, BrowserCapability::EpicsRead, Some(&epics_tag))).await;
    let after_gen = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, Some(&pol_tag))).await.unwrap();
    let pol_tag_gen2 = after_gen.etag.unwrap();
    let restarted_key = CursorKey::new(1, [77; 32]);
    let after_restart = read_rich(m, &restarted_key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, Some(&pol_tag_gen2))).await.unwrap();
    assert!(matches!(revoked, Err(AuthError::Store(Error::Unauthorized))) && !after_gen.not_modified && after_restart.not_modified);
}

async fn assert_epoch_bump_invalidation(m: &MeasuredFixture, key: &CursorKey, selector: &str) {
    let pol_q = ReadQuery::parse(ReadKind::Policy, None).unwrap();
    let pol_tag = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, None)).await.unwrap().etag.unwrap();
    let native_pol = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Policy(PROJECT), &json!({}), None).await.unwrap().etag;
    sqlx::query("UPDATE checklist.installation SET authority_epoch=authority_epoch+1 WHERE singleton").execute(&m.f.pool).await.unwrap();
    let b_err = read_rich(m, key, rich_spec(ReadKind::Policy, selector, None, &pol_q, BrowserCapability::ProjectsRead, Some(&pol_tag))).await;
    let n_err = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Policy(PROJECT), &json!({}), Some(&native_pol)).await;
    assert!(matches!(b_err, Err(AuthError::Unauthenticated)) && matches!(n_err, Err(ReadError::Auth(AuthError::Unauthenticated))));
}

async fn assert_browser_http_304(http: &Http, reader: &super::reader::Reader, path: &str) {
    let first = http.browser_request(&http.gateway, Method::GET, path, reader).send().await.unwrap();
    let etag = first.headers().get(header::ETAG).expect("browser ETag").to_str().unwrap().to_owned();
    let cc1 = first.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let ok1 = first.status() == StatusCode::OK && !first.bytes().await.unwrap().is_empty();

    let second = http.browser_request(&http.gateway, Method::GET, path, reader).header(header::IF_NONE_MATCH, &etag).send().await.unwrap();
    let ok2 = second.status() == StatusCode::NOT_MODIFIED
        && second.headers().get(header::ETAG).and_then(|v| v.to_str().ok()) == Some(etag.as_str())
        && second.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()) == Some("no-store")
        && second.bytes().await.unwrap().is_empty();
    assert!(ok1 && cc1.as_deref() == Some("no-store") && ok2, "{path}");
}

async fn assert_native_http_304(http: &Http, token: &str, path: &str) {
    let url = format!("{}{path}", http.url);
    let first = http.native.get(&url).bearer_auth(token).send().await.unwrap();
    let etag = first.headers().get(header::ETAG).expect("native ETag").to_str().unwrap().to_owned();
    let ok1 = first.status() == StatusCode::OK
        && etag.starts_with('"')
        && etag.ends_with('"')
        && etag.contains('-')
        && !first.bytes().await.unwrap().is_empty();

    let second = http.native.get(&url).bearer_auth(token).header(header::IF_NONE_MATCH, &etag).send().await.unwrap();
    let ok2 = second.status() == StatusCode::NOT_MODIFIED
        && second.headers().get(header::ETAG).and_then(|v| v.to_str().ok()) == Some(etag.as_str())
        && second.bytes().await.unwrap().is_empty();
    assert!(ok1 && ok2, "native {path}");
}

#[tokio::test]
async fn cl694_part2_gateway_and_native_http_304_passthrough() {
    let (f, reader, http, _running) = start_m2_http().await;
    let p = browser_selector::encode(PROJECT).unwrap();

    for path in [
        "/v1/projects".to_owned(),
        "/v1/workspace/bootstrap".to_owned(),
        format!("/v1/projects/{p}/tickets"),
        format!("/v1/projects/{p}/epics"),
        format!("/v1/projects/{p}/policy"),
        format!("/v1/projects/{p}/taxonomy"),
    ] {
        assert_browser_http_304(&http, &reader, &path).await;
    }
    for path in [
        "/v1/projects".to_owned(),
        format!("/v1/projects/{PROJECT}/tickets"),
        format!("/v1/projects/{PROJECT}/epics"),
        format!("/v1/projects/{PROJECT}/policy"),
        format!("/v1/projects/{PROJECT}/taxonomy"),
    ] {
        assert_native_http_304(&http, &f.owner.access_token, &path).await;
    }
}
