//! Detailed domain projection checks for `EarlierFiles` (zero bytes), `TicketSources`
//! (standalone + linked), `Submissions`/`SubmissionDetail`, `TriageStays`, `BatchDetail`
//! (including `members` cursor pagination), and `TicketHealth`.

use crate::{
    fixtures::{Fixture, PROJECT},
    helpers::{get_browser, get_json_browser, start_seeded_env},
    net::Http,
    reader::Reader,
    seed_records::UNLINKED_OK_SHA,
};
use axum::http::StatusCode;
use checklist_object_operations::{reads::Representation, versions::Error as ObjError};
use serde_json::Value;

pub(crate) async fn run() {
    let env = start_seeded_env().await;
    assert_earlier_files_zero_bytes(&env.f, &env.http, &env.full, &env.sel).await;
    assert_sources_standalone_and_linked(&env.http, &env.full, &env.sel).await;
    assert_submissions_and_detail(&env.http, &env.full, &env.sel).await;
    assert_stays_and_batch_members_cursor(&env.f, &env.http, &env.full, &env.sel).await;
    assert_health_projection(&env.http, &env.full, &env.sel).await;
}

async fn assert_earlier_files_zero_bytes(f: &Fixture, http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/tickets/ticket-one/earlier-files");
    let (body, _) = get_json_browser(http, reader, &path).await;
    let rows = body["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        let obj = row.as_object().unwrap();
        for forbidden in [
            "sha256",
            "version",
            "media_type",
            "preview",
            "bytes",
            "local_ref",
        ] {
            assert!(
                !obj.contains_key(forbidden),
                "EarlierFile leaked key {forbidden}"
            );
        }
    }
    let find = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(find("att-unlinked-ok")["can_restore"], true);
    assert!(find("att-unlinked-ok")["reason"].is_null());
    assert_eq!(find("att-unlinked-cleaned")["can_restore"], false);
    assert_eq!(find("att-unlinked-ext")["can_restore"], false);

    // Confirm browser object read refuses the unlinked attachment even with a live managed object.
    let mut conn = f.pool.acquire().await.unwrap();
    let res = checklist_object_operations::reads::browser::attachment(
        &mut conn,
        (PROJECT, "ticket-one", "att-unlinked-ok"),
        Representation::Original,
        (1, UNLINKED_OK_SHA),
    )
    .await;
    assert!(matches!(res, Err(ObjError::Missing)));
}

async fn assert_sources_standalone_and_linked(http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/tickets/ticket-one/sources");
    let (body, etag) = get_json_browser(http, reader, &path).await;
    assert!(etag.is_none());
    let rows = body["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let standalone = rows
        .iter()
        .find(|r| r["id"] == "src-cap-standalone")
        .unwrap();
    assert!(
        standalone["submission_id"].is_null(),
        "standalone run must have null submission_id"
    );
    assert_eq!(standalone["state"], "verified");

    let linked = rows.iter().find(|r| r["id"] == "src-cap-linked").unwrap();
    assert_eq!(linked["submission_id"], "manifest");

    let exec = rows.iter().find(|r| r["id"] == "src-exec-running").unwrap();
    assert_eq!(exec["submission_id"], "manifest");
    assert_eq!(exec["state"], "running");
}

async fn assert_submissions_and_detail(http: &Http, reader: &Reader, sel: &str) {
    assert_submissions_list(http, reader, sel).await;
    assert_submission_detail(http, reader, sel).await;
    let dec_path = format!("/v1/projects/{sel}/tickets/ticket-one/submissions/manifest-decision");
    let (dec, _) = get_json_browser(http, reader, &dec_path).await;
    assert_eq!(
        dec["data"]["item"]["decision"]["text"],
        "Shipped via config"
    );
}

async fn assert_submissions_list(http: &Http, reader: &Reader, sel: &str) {
    let list_path = format!("/v1/projects/{sel}/tickets/ticket-one/submissions");
    let (list, _) = get_json_browser(http, reader, &list_path).await;
    let rows = list["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "manifest");
    assert_eq!(rows[0]["is_current"], true);
    assert_eq!(rows[0]["kind"], "files");
    assert_eq!(rows[0]["has_playtest"], true);
    assert_eq!(rows[1]["id"], "manifest-decision");
    assert_eq!(rows[1]["kind"], "decision");
}

async fn assert_submission_detail(http: &Http, reader: &Reader, sel: &str) {
    let det_path = format!("/v1/projects/{sel}/tickets/ticket-one/submissions/manifest");
    let (det, _) = get_json_browser(http, reader, &det_path).await;
    let item = &det["data"]["item"];
    let files = item["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["attachment_id"], "image");
    assert_eq!(files[0]["role"], "screenshot");
    assert!(files[1]["attachment_id"].is_null());
    assert_eq!(files[1]["availability"], "unlinked");
    assert!(files[2]["attachment_id"].is_null());
    assert_eq!(files[2]["availability"], "not_retained");
    assert_eq!(item["checks"][0]["name"], "cargo test");
    assert_eq!(item["measures"][0]["name"], "bundle_kb");
    assert_eq!(item["playtest"]["scenario"], "smoke-run");
    let sources = item["sources"].as_array().unwrap();
    assert_eq!(
        sources.len(),
        2,
        "standalone capture must not attach to manifest detail"
    );
}

async fn assert_stays_and_batch_members_cursor(
    f: &Fixture,
    http: &Http,
    reader: &Reader,
    sel: &str,
) {
    assert_triage_stays(http, reader, sel).await;
    assert_batch_detail_and_cursor(f, http, reader, sel).await;
}

async fn assert_triage_stays(http: &Http, reader: &Reader, sel: &str) {
    let (past, _) = get_json_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/triages/triage/stays?state=past"),
    )
    .await;
    let past_rows = past["data"]["rows"].as_array().unwrap();
    assert_eq!(past_rows.len(), 1);
    assert_eq!(past_rows[0]["id"], "stay-past");
    assert_eq!(past_rows[0]["exit_reason"], "Moved out");

    let (curr, _) = get_json_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/triages/triage/stays?state=current"),
    )
    .await;
    let trashed_stay = curr["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "stay-trashed")
        .unwrap();
    assert!(trashed_stay["ticket"].is_null());
}

async fn assert_batch_detail_and_cursor(f: &Fixture, http: &Http, reader: &Reader, sel: &str) {
    let (b1, _) =
        get_json_browser(http, reader, &format!("/v1/projects/{sel}/batches/batch-1")).await;
    let b1_item = &b1["data"]["item"];
    assert_eq!(b1_item["summary"]["state"], "completed");
    assert_eq!(b1_item["dispatch"]["text"], "Claimed wave");
    assert_eq!(b1_item["disposition"]["text"], "All done");
    assert!(
        b1_item["members"][2]["ticket"].is_null(),
        "trashed batch member must have null ticket"
    );

    seed_large_batch(f).await;
    let large_path = format!("/v1/projects/{sel}/batches/batch-large");
    let (p1, _) = get_json_browser(http, reader, &large_path).await;
    assert_eq!(p1["data"]["item"]["members"].as_array().unwrap().len(), 50);
    let cursor = p1["data"]["item"]["more_members"].as_str().unwrap();
    let (p2, _) = get_json_browser(http, reader, &format!("{large_path}?members={cursor}")).await;
    assert_eq!(p2["data"]["item"]["members"].as_array().unwrap().len(), 5);
    assert!(p2["data"]["item"]["more_members"].is_null());

    let bad = get_browser(
        http,
        reader,
        &format!("{large_path}?members=invalidCursorToken"),
    )
    .await;
    assert!(matches!(
        bad.status(),
        StatusCode::BAD_REQUEST | StatusCode::CONFLICT
    ));
}

async fn seed_large_batch(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,digest,created_at,details)
         VALUES ($1,'batch-large',1,'triage','implementation',1,decode(repeat('4e',32),'hex'),now(),'{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    for i in 1..=55_i32 {
        let tid = format!("bulk-t-{i:02}");
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
             VALUES ($1,$2,$3,1,'epic','ready',$4,'ready')",
        )
        .bind(PROJECT)
        .bind(&tid)
        .bind(format!("ID-{}", 100 + i))
        .bind(format!("Bulk {i}"))
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,snapshot)
             VALUES ($1,'batch-large',$2,$3,'{}')",
        )
        .bind(PROJECT)
        .bind(i)
        .bind(&tid)
        .execute(&f.pool)
        .await
        .unwrap();
    }
}

async fn assert_health_projection(http: &Http, reader: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}/tickets/ticket-one/health");
    let (body, _) = get_json_browser(http, reader, &path).await;
    let item: &Value = &body["data"]["item"];
    assert_eq!(item["task_id"], "ticket-one");
    assert_eq!(item["wait"]["text"], "pg-slot");
    assert!(!item["last_sign_at"].is_null());
    let warnings = item["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Source execution")),
        "expected running source warning in {warnings:?}"
    );
    let convs = item["conversations"].as_array().unwrap();
    assert!(!convs.is_empty());
    assert_eq!(convs[0]["observation"], "observed");
}
