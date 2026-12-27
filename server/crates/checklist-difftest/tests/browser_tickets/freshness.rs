use super::fixtures::{Fixture, PROJECT};
use super::helpers::{
    emit_event, enroll_scope, get_browser, get_with_etag, replay_sse, setup_seeded, start_env,
};
use super::net::Http;
use super::reader;
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

#[tokio::test]
async fn freshness_validator_families_sse_deltas_and_over_20_prereqs() {
    let f = setup_seeded().await;
    seed_freshness_records(&f).await;
    let env = start_env(f).await;

    verify_validator_families_keep_list_cursors(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_detail_and_section_validators(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_sse_deltas_and_batch_50_cap(&env.f, &env.http, &env.reader).await;
    verify_over_20_prerequisites_and_invalidation(&env.f, &env.http, &env.reader, &env.sel).await;
}

async fn seed_freshness_records(f: &Fixture) {
    let mut sql = String::from(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ('project-identity','st-don',1,'Done','done',6) ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness) VALUES
           ('project-identity','fr-base','ID-200',1,'epic','ready','Fresh Base','ready'),
           ('project-identity','fr-p0','ID-201',1,'epic','ready','Fresh P0','ready');
         INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,digest,created_at,details) VALUES
           ('project-identity','b-small',1,'triage','review',1,decode(repeat('4a',32),'hex'),now(),'{}'),
           ('project-identity','b-big',1,'triage','review',1,decode(repeat('4b',32),'hex'),now(),'{}');
         INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,snapshot) VALUES
           ('project-identity','b-small',1,'ticket-one','{}'),
           ('project-identity','b-small',2,'ticket-two','{}'),
           ('project-identity','b-small',3,'fr-base','{}');
         INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
           VALUES ('project-identity','rel-pair',1,'ticket-one','ticket-two','depends_on',true,'active');
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
           object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES ('61111111-1111-4111-8111-111111111111','61111111-1111-4111-8111-111111111111',
           'project-identity','ticket-one','attachment',1,1,'checklist-managed','k1','Obj',10,
           decode(repeat('5a',32),'hex'),'available',now(),now());",
    );
    for i in 1..=51 {
        sql.push_str(&format!(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
               VALUES ('project-identity','bm-{i:02}','ID-BM-{i:02}',1,'epic','ready','BM {i:02}','ready');
             INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,snapshot)
               VALUES ('project-identity','b-big',{i},'bm-{i:02}','{{}}');"
        ));
    }
    for i in 1..=21 {
        sql.push_str(&format!(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
               VALUES ('project-identity','pre-{i:02}','ID-PRE-{i:02}',1,'epic','ready','Pre {i:02}','ready');
             INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
               VALUES ('project-identity','dep-pre-{i:02}',1,'fr-base','pre-{i:02}','depends_on',true,'active');"
        ));
    }
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(&f.pool).await.unwrap();
}

async fn verify_validator_families_keep_list_cursors(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let list_path = format!("/v1/projects/{sel}/tickets?text=ID&limit=2");
    let detail_path = format!("/v1/projects/{sel}/tickets/ticket-one");
    let triage_path = format!("/v1/projects/{sel}/triages?triage_id=triage");

    for (family, id) in [
        ("request", "ask"),
        ("human_request", "ask"),
        ("attachment", "image"),
        ("object", "61111111-1111-4111-8111-111111111111"),
        ("relation", "rel-pair"),
    ] {
        let (st, list_etag, body) = get_with_etag(http, reader, &list_path, None).await;
        assert_eq!(st, StatusCode::OK);
        let cursor = body.unwrap()["data"]["tickets_page"]["next_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let (_, det_etag, _) = get_with_etag(http, reader, &detail_path, None).await;
        let (_, tri_etag, _) = get_with_etag(http, reader, &triage_path, None).await;
        emit_event(f, PROJECT, family, id, "project").await;

        assert_eq!(get_with_etag(http, reader, &list_path, list_etag.as_deref()).await.0, StatusCode::OK);
        assert_eq!(get_with_etag(http, reader, &detail_path, det_etag.as_deref()).await.0, StatusCode::OK);
        assert_eq!(get_with_etag(http, reader, &triage_path, tri_etag.as_deref()).await.0, StatusCode::OK);
        assert_eq!(
            get_with_etag(http, reader, &format!("{list_path}&cursor={cursor}"), None).await.0,
            StatusCode::OK,
            "{family} must NOT reset Tickets list cursor"
        );
    }
}

async fn verify_detail_and_section_validators(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let detail_path = format!("/v1/projects/{sel}/tickets/ticket-one");
    for (family, id) in [
        ("review", "verdict"),
        ("review_request", "gate"),
        ("finding", "finding"),
        ("batch", "b-small"),
        ("policy", PROJECT),
        ("project", PROJECT),
    ] {
        let (_, det_etag, _) = get_with_etag(http, reader, &detail_path, None).await;
        emit_event(f, PROJECT, family, id, "project").await;
        assert_eq!(get_with_etag(http, reader, &detail_path, det_etag.as_deref()).await.0, StatusCode::OK);
    }

    let rel_path = format!("/v1/projects/{sel}/tickets/ticket-one/relations");
    let (_, rel_etag, _) = get_with_etag(http, reader, &rel_path, None).await;
    emit_event(f, PROJECT, "status", "ready", "project").await;
    assert_eq!(get_with_etag(http, reader, &rel_path, rel_etag.as_deref()).await.0, StatusCode::OK);

    let rev_path = format!("/v1/projects/{sel}/tickets/ticket-one/review");
    let (_, rev_etag, _) = get_with_etag(http, reader, &rev_path, None).await;
    emit_event(f, PROJECT, "session", "agent", "project").await;
    assert_eq!(get_with_etag(http, reader, &rev_path, rev_etag.as_deref()).await.0, StatusCode::OK);
}

async fn emit_all_sse_families(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.messages(project_id,id,revision,triage_id,conversation_id,author,author_kind,
            origin,kind,effective_audience,body,created_at) VALUES
          ('project-identity','sse-tr-vis',1,'triage','owner-chat','system','system','service','note','all','Visible triage note',now()),
          ('project-identity','sse-tr-priv',1,'triage','agent-chat','system','system','service','note','holder','Private triage note',now());",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    for (family, id, vis) in [
        ("human_request", "ask", "owner"),
        ("attachment", "image", "project"),
        ("object", "61111111-1111-4111-8111-111111111111", "project"),
        ("relation", "rel-pair", "project"),
        ("attempt", "attempt", "project"),
        ("review", "verdict", "project"),
        ("review_request", "gate", "project"),
        ("finding", "finding", "project"),
        ("manifest", "manifest", "project"),
        ("batch", "b-small", "project"),
        ("batch", "b-big", "project"),
        ("message", "sse-tr-vis", "conversation"),
        ("message", "sse-tr-priv", "conversation"),
    ] {
        emit_event(f, PROJECT, family, id, vis).await;
    }
}

async fn verify_sse_deltas_and_batch_50_cap(f: &Fixture, http: &Http, reader: &reader::Reader) {
    let no_needs = enroll_scope(
        f,
        json!([{"project_id": PROJECT, "capabilities": ["projects_read", "tickets_read", "events_read"]}]),
    )
    .await;
    let cur_all = get_browser(http, reader, "/v1/workspace/bootstrap").await["event_cursor"]
        .as_str().unwrap().to_owned();
    let cur_no = get_browser(http, &no_needs, "/v1/workspace/bootstrap").await["event_cursor"]
        .as_str().unwrap().to_owned();
    emit_all_sse_families(f).await;

    let frames = replay_sse(http, reader, &cur_all).await;
    assert_sse_frame_expectations(&frames);
    let restricted = replay_sse(http, &no_needs, &cur_no).await;
    assert!(!restricted.iter().any(|ev| {
        ev["projections"].as_array().is_some_and(|p| p.iter().any(|x| x == "needs_you"))
            || ev["projection"] == "needs_you"
    }));
}

fn assert_sse_frame_expectations(frames: &[Value]) {
    let has_ids = |ev: &Value, n: usize| ev["tickets"].as_array().is_some_and(|a| a.len() == n);
    assert!(frames.iter().any(|ev| {
        has_ids(ev, 2)
            && ev["tickets"].as_array().unwrap().iter().any(|t| t["id"] == "ticket-one")
            && ev["tickets"].as_array().unwrap().iter().any(|t| t["id"] == "ticket-two")
    }), "relation event must carry both ticket IDs");
    assert!(frames.iter().any(|ev| {
        ev["projections"].as_array().is_some_and(|p| p.iter().any(|x| x == "triages"))
            && has_ids(ev, 3)
    }), "3-member batch must carry all 3 ticket IDs");
    assert!(frames.iter().any(|ev| {
        ev["projections"].as_array().is_some_and(|p| p.iter().any(|x| x == "triages"))
            && ev.get("tickets").is_none()
    }), "51-member batch must omit ticket IDs");
    assert_eq!(frames.iter().filter(|ev| ev["projection"] == "history").count(), 1);
}

async fn verify_over_20_prerequisites_and_invalidation(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let detail_path = format!("/v1/projects/{sel}/tickets/fr-base");
    let (status, etag, body) = get_with_etag(http, reader, &detail_path, None).await;
    assert_eq!(status, StatusCode::OK);
    let summary = &body.unwrap()["data"]["item"]["summary"];
    assert_eq!(summary["waits_count"], "21");
    assert_eq!(summary["waits_more"], true);
    assert_eq!(summary["waits_ids"].as_array().unwrap().len(), 20);
    assert_eq!(summary["waits_for"]["key"], "ID-PRE-01");

    sqlx::query("UPDATE checklist.tickets SET status_id='st-don', revision=revision+1 WHERE project_id=$1 AND id='pre-21'")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    emit_event(f, PROJECT, "task", "pre-21", "project").await;

    let (st2, _, body2) = get_with_etag(http, reader, &detail_path, etag.as_deref()).await;
    assert_eq!(st2, StatusCode::OK);
    let s2 = &body2.unwrap()["data"]["item"]["summary"];
    assert_eq!((&s2["waits_count"], &s2["waits_more"]), (&json!("20"), &json!(true)));
}
