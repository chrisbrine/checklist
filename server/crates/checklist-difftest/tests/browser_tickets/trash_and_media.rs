use super::fixtures::{Fixture, OTHER_PROJECT, PROJECT};
use super::helpers::{
    assert_parity, encode_filter, enroll_scope, get_browser, get_with_etag, setup_seeded, start_env,
};
use super::m2_seed;
use super::net::Http;
use super::reader;
use axum::http::StatusCode;
use checklist_domain::browser_selector;
use serde_json::{Value, json};

#[tokio::test]
async fn trash_browsing_media_compat_and_scope_isolation() {
    let f = setup_seeded().await;
    m2_seed::cross_ticket_references(&f).await;
    seed_trash_and_prereq(&f).await;
    let env = start_env(f).await;

    verify_trash_list_and_detail(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_protected_trash_sections_no_304(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_trashed_prereq_does_not_leak(&env.http, &env.reader, &env.sel).await;
    verify_media_more_compat(&env.http, &env.f, &env.reader, &env.sel).await;
    verify_missing_rights_foreign_and_revoked(&env.f, &env.http, &env.sel).await;
}

async fn seed_trash_and_prereq(f: &Fixture) {
    sqlx::raw_sql(
        "UPDATE checklist.tickets
            SET details = details || '{\"trash_reason\":\"Duplicate clutter\"}'::jsonb
          WHERE project_id='project-identity' AND id='hidden';
         INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
          VALUES ('project-identity','dep-hidden',1,'ticket-one','hidden','depends_on',true,'active');",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn verify_trash_list_and_detail(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let filter = encode_filter(&json!({"surface":"trash","status_filter":"all","tag_filter":"all","group_by":"none","order_by":"manual"}));
    let path = format!("/v1/projects/{sel}/tickets?filter={filter}");
    let page = assert_parity(http, f, reader, &path).await;
    let units = page["data"]["tickets_page"]["units"].as_array().unwrap();
    assert_eq!(units.len(), 1);
    let ticket = &units[0]["ticket"];
    assert_eq!(ticket["id"], "hidden");
    assert_eq!(ticket["trashed"], true);
    assert_eq!(ticket["status_reason"], "Duplicate clutter");
    for absent in ["waits_for", "waits_ids", "request_count", "file_count", "quiet_after"] {
        assert!(ticket.get(absent).is_none(), "trashed row leaked {absent}");
    }

    let detail_path = format!("/v1/projects/{sel}/tickets/ID-9");
    let detail = assert_parity(http, f, reader, &detail_path).await;
    let item = &detail["data"]["item"];
    assert_eq!(item["summary"]["trashed"], true);
    assert_eq!(item["step"]["life"], "trash");
    assert_eq!(item["status_reason"]["text"], "Duplicate clutter");
    assert!(item["evidence"].is_null());
    assert!(item.get("earlier_keys").is_none());
    assert!(item.get("requirements").is_none());
}

async fn verify_protected_trash_sections_no_304(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let sections = [
        format!("/v1/projects/{sel}/tickets/ticket-two/attempts"),
        format!("/v1/projects/{sel}/tickets/ticket-two/review"),
        format!("/v1/projects/{sel}/tickets/ticket-two/relations"),
        format!("/v1/projects/{sel}/tickets/ticket-two/attachments"),
        format!("/v1/projects/{sel}/history?task_id=ticket-two"),
    ];
    let mut pre_etags = Vec::new();
    for path in &sections {
        let (status, etag, _) = get_with_etag(http, reader, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        pre_etags.push((path.clone(), etag.unwrap()));
    }
    let detail_path = format!("/v1/projects/{sel}/tickets/ticket-two");
    let (_, detail_etag, _) = get_with_etag(http, reader, &detail_path, None).await;

    sqlx::query("UPDATE checklist.tickets SET trashed=true, revision=revision+1 WHERE project_id=$1 AND id='ticket-two'")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();

    for (path, etag) in pre_etags {
        let (status, out_etag, body) = get_with_etag(http, reader, &path, Some(&etag)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "trashed section {path}");
        assert!(out_etag.is_none(), "trashed section must not emit ETag");
        let text = body.map(|v| v.to_string()).unwrap_or_default();
        assert!(!text.contains("Second"), "trashed section leaked title");
    }
    let (status, _, body) =
        get_with_etag(http, reader, &detail_path, detail_etag.as_deref()).await;
    assert_eq!(status, StatusCode::OK, "trashed detail must invalidate pre-trash ETag");
    assert_eq!(body.unwrap()["data"]["item"]["step"]["life"], "trash");
}

async fn verify_trashed_prereq_does_not_leak(http: &Http, reader: &reader::Reader, sel: &str) {
    let page = get_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/tickets?text=First"),
    )
    .await;
    assert!(!page.to_string().contains("PRIVATE_MARKER"));
    let row = &page["data"]["tickets_page"]["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["kind"] == "ticket" && u["ticket"]["id"] == "ticket-one")
        .unwrap()["ticket"];
    assert_eq!(row["waits_count"], "1");
    assert_eq!(row["waits_more"], true);
    assert!(row.get("waits_for").is_none());
    assert!(row["waits_ids"].as_array().unwrap().is_empty());
}

async fn verify_media_more_compat(
    http: &Http,
    f: &Fixture,
    reader: &reader::Reader,
    sel: &str,
) {
    let proj_legacy = assert_parity(http, f, reader, &format!("/v1/projects/{sel}")).await;
    assert!(proj_legacy["data"]["item"].get("default_view").is_none());
    let proj_more = assert_parity(http, f, reader, &format!("/v1/projects/{sel}?more=1")).await;
    assert_eq!(
        proj_more["data"]["item"]["default_view"],
        json!({"group_by": "status", "order_by": "manual"})
    );

    let att_path = format!("/v1/projects/{sel}/tickets/ticket-one/attachments");
    let att_legacy = assert_parity(http, f, reader, &att_path).await;
    let legacy_row = &att_legacy["data"]["rows"][0];
    for key in ["revision", "size", "description", "kept", "cleaned_at", "is_reference", "added_at"]
    {
        assert!(legacy_row.get(key).is_none(), "legacy attachments leaked {key}");
    }
    let att_more = assert_parity(http, f, reader, &format!("{att_path}?more=1")).await;
    let more_row = &att_more["data"]["rows"][0];
    assert_eq!(more_row["revision"], "2");
    assert_eq!(more_row["size"], "10");
    assert_eq!(more_row["kept"], false);
    assert_eq!(more_row["is_reference"], false);
}

fn assert_requests_hidden(item: &Value) {
    let known = item["step"]["known"].as_array().unwrap();
    assert!(!known.iter().any(|k| k == "owner_requests"));
    assert!(item["step"]["owner_requests"].is_null());
    assert!(item["summary"].get("request_count").is_none());
}

async fn verify_missing_rights_foreign_and_revoked(f: &Fixture, http: &Http, sel: &str) {
    let narrow = enroll_scope(
        f,
        json!([{"project_id": PROJECT, "capabilities": ["projects_read", "tickets_read", "ticket_detail_read"]}]),
    )
    .await;
    let detail_path = format!("/v1/projects/{sel}/tickets/ticket-one");
    let (status, etag, body) = get_with_etag(http, &narrow, &detail_path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_requests_hidden(&body.unwrap()["data"]["item"]);

    let review = get_browser(
        http,
        &narrow,
        &format!("/v1/projects/{sel}/tickets/ticket-one/review"),
    )
    .await;
    let gate = review["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "gate")
        .unwrap();
    assert!(gate.get("reviewer").is_none(), "reviewer leaked without agents_read");

    let foreign_sel = browser_selector::encode(OTHER_PROJECT).unwrap();
    let (f_status, f_etag, _) = get_with_etag(
        http,
        &narrow,
        &format!("/v1/projects/{foreign_sel}/tickets/outside"),
        etag.as_deref(),
    )
    .await;
    assert_eq!(f_status, StatusCode::FORBIDDEN);
    assert!(f_etag.is_none());

    f.service
        .revoke_browser_reader(&f.operator, narrow.revoke(None))
        .await
        .unwrap();
    let (r_status, r_etag, r_body) =
        get_with_etag(http, &narrow, &detail_path, etag.as_deref()).await;
    assert_eq!(r_status, StatusCode::UNAUTHORIZED);
    assert!(r_etag.is_none());
    assert!(!r_body.unwrap_or(Value::Null).to_string().contains("First"));
}
