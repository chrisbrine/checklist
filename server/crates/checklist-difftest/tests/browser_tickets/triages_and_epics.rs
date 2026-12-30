use super::fixtures::{Fixture, PROJECT};
use super::helpers::{
    assert_parity, encode_filter, get_browser, get_with_etag, setup_seeded, start_env,
};
use super::net::Http;
use super::reader;
use axum::http::StatusCode;
use checklist_store_project_service::projects::ticket_page;
use checklist_store_projects::ReadState;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

#[checklist_test_pg::pg_test]
async fn triage_60_member_counts_overflow_epics_and_triage_history() {
    let f = setup_seeded().await;
    seed_60_member_triage(&f).await;
    let env = start_env(f).await;

    verify_60_member_triage_matches_native(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_status_counts_64_overflow(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_triage_filters(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_epics(&env.f, &env.http, &env.reader, &env.sel).await;
    verify_triage_history_and_message_meta(&env.f, &env.http, &env.reader, &env.sel).await;
}

async fn seed_60_member_triage(f: &Fixture) {
    sqlx::raw_sql(include_str!("triage_seed.sql"))
        .execute(&f.pool)
        .await
        .unwrap();
    let mut sql = String::new();
    let statuses = [
        ("ready", 12), ("st-act", 10), ("st-rev", 8), ("st-blk", 4),
        ("st-prk", 6), ("st-don", 15), ("st-can", 5),
    ];
    let mut idx = 100;
    for (st, count) in statuses {
        for _ in 0..count {
            idx += 1;
            sql.push_str(&format!(
                "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,trashed)
                   VALUES ('project-identity','m-{idx}','ID-{idx}',1,'ep-prog','{st}','Member {idx}','ready',false);
                 INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
                   VALUES ('project-identity','tm-{idx}',1,'tr-60','m-{idx}',now());"
            ));
        }
    }
    sql.push_str(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,trashed)
           VALUES ('project-identity','m-trash-1','ID-901',1,'ep-prog','st-blk','Trashed M1','ready',true);
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
           VALUES ('project-identity','tm-trash-1',1,'tr-60','m-trash-1',now());",
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(&f.pool).await.unwrap();
}

async fn verify_60_member_triage_matches_native(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let view = json!({"surface":"tickets","status_filter":"blocked","tag_filter":"all","group_by":"status","order_by":"manual"});
    let path = format!("/v1/projects/{sel}/tickets?filter={}&limit=25", encode_filter(&view));
    let page = assert_parity(http, f, reader, &path).await;
    let triage = &page["data"]["tickets_page"]["units"]
        .as_array().unwrap().iter()
        .find(|u| u["kind"] == "triage" && u["triage"]["id"] == "tr-60")
        .unwrap()["triage"];
    assert_eq!(triage["member_count"], "60");
    let all_counts = triage["status_counts"].as_array().unwrap();
    let total: i64 = all_counts.iter().map(|c| c["count"].as_str().unwrap().parse::<i64>().unwrap()).sum();
    assert_eq!((all_counts.len(), total), (7, 60));
    let matched = triage["matched_counts"].as_array().unwrap();
    assert_eq!((matched.len(), &matched[0]["category"], &matched[0]["count"]), (1, &json!("blocked"), &json!("4")));
    assert_eq!(count_tuples(all_counts, false), native_triage_counts(f, &view).await);
}

async fn native_triage_counts(f: &Fixture, view: &Value) -> Vec<(String, String, String)> {
    let mut conn = f.pool.acquire().await.unwrap();
    let state = ReadState {
        owner: true,
        grants: &[(PROJECT.to_owned(), 1)],
        key: &[73; 32],
        binding: json!(["native"]),
    };
    let (native, _) = ticket_page::page(&mut conn, Some(PROJECT), &json!({"view": view, "limit": 25}), &state)
        .await.unwrap();
    let native_tr = native["tickets_page"]["triages"]
        .as_array().unwrap().iter().find(|t| t["id"] == "tr-60").unwrap();
    count_tuples(native_tr["member_status_counts"].as_array().unwrap(), true)
}

fn count_tuples(rows: &[Value], numeric: bool) -> Vec<(String, String, String)> {
    rows.iter()
        .map(|c| {
            let cnt = if numeric {
                c["count"].as_i64().unwrap().to_string()
            } else {
                c["count"].as_str().unwrap().to_owned()
            };
            (c["category"].as_str().unwrap().to_owned(), c["name"].as_str().unwrap().to_owned(), cnt)
        })
        .collect()
}

async fn verify_status_counts_64_overflow(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    let mut sql = String::from(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,details)
         VALUES ('project-identity','tr-66','ID-T66',1,'Many Statuses',false,now(),'{}');",
    );
    for i in 1..=66 {
        sql.push_str(&format!(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
               VALUES ('project-identity','st-ov-{i:02}',1,'Custom {i:02}','queued',{});
             INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
               VALUES ('project-identity','ov-{i:02}','ID-OV-{i:02}',1,'epic','st-ov-{i:02}','Ov {i:02}','ready');
             INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
               VALUES ('project-identity','tm-ov-{i:02}',1,'tr-66','ov-{i:02}',now());",
            100 + i
        ));
    }
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(&f.pool).await.unwrap();
    let page = get_browser(http, reader, &format!("/v1/projects/{sel}/triages?triage_id=tr-66")).await;
    let counts = page["data"]["triage"]["status_counts"].as_array().unwrap();
    assert_eq!(counts.len(), 64);
    assert_eq!(counts[63], json!({"category": "other", "name": "Other", "count": "3"}));
}

async fn verify_triage_filters(f: &Fixture, http: &Http, reader: &reader::Reader, sel: &str) {
    let current = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/triages?state=current")).await;
    let cur_ids: Vec<&str> = current["data"]["rows"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(cur_ids.contains(&"tr-60") && !cur_ids.contains(&"tr-empty") && !cur_ids.contains(&"tr-arch"));
    let tr60 = current["data"]["rows"].as_array().unwrap().iter().find(|r| r["id"] == "tr-60").unwrap();
    assert_eq!(tr60["orchestration"]["state"], "active");
    assert_eq!(tr60["orchestration"]["connection"], "current");
    assert_eq!(tr60["orchestration"]["progress"], "Step 2 of 4");
    assert!(tr60["created_at"].is_string());

    let past = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/triages?state=past&text=Old")).await;
    assert_eq!(past["data"]["rows"][0]["id"], "tr-arch");
}

async fn verify_epics(f: &Fixture, http: &Http, reader: &reader::Reader, sel: &str) {
    let epics_active = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/epics?archived=false&text=Progress")).await;
    let erow = &epics_active["data"]["rows"][0];
    assert_eq!((&erow["id"], &erow["ticket_count"], &erow["completed_count"]), (&json!("ep-prog"), &json!("60"), &json!("15")));
    assert!(erow.get("brief").is_none());

    let epic_one = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/epics?epic_id=ep-prog")).await;
    assert_eq!(epic_one["data"]["rows"][0]["brief"], "Full epic brief");
    let epic_view = json!({"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"status","order_by":"manual","epic_id":"ep-prog"});
    let epic_tickets = assert_parity(
        http,
        f,
        reader,
        &format!(
            "/v1/projects/{sel}/tickets?limit=50&filter={}&facets=none",
            encode_filter(&epic_view)
        ),
    )
    .await;
    let units = epic_tickets["data"]["tickets_page"]["units"].as_array().unwrap();
    assert!(!units.is_empty(), "epic tickets with facets=none must return rows");
    let epics_arch = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/epics?archived=true")).await;
    assert_eq!(epics_arch["data"]["rows"][0]["id"], "ep-arch");
}

async fn verify_triage_history_and_message_meta(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    sel: &str,
) {
    sqlx::raw_sql(
        "INSERT INTO checklist.messages(project_id,id,revision,triage_id,conversation_id,author,author_session_id,author_kind,
            origin,kind,effective_audience,body,created_at,content_source,details) VALUES
          ('project-identity','tr-note-1',1,'tr-60','owner-chat','owner',NULL,'owner','human_ui','note','all',
            'Owner plan note',now(),'{\"blocks\":[]}',
            '{\"purpose\":\"decision\",\"related_tickets\":[{\"task_id\":\"ticket-one\"},{\"task_id\":\"hidden\"}]}'::jsonb),
          ('project-identity','tr-note-corr',1,'tr-60','owner-chat','owner',NULL,'owner','human_ui','correction','all',
            'Visible correction',now() + interval '1 second',NULL,'{\"correction_of\":\"tr-note-1\"}'::jsonb),
          ('project-identity','tr-note-2',1,'tr-60','owner-chat','system',NULL,'system','service','note','all',
            'Untouched note',now() + interval '2 seconds',NULL,'{}'::jsonb),
          ('project-identity','tr-note-priv-corr',1,'tr-60','agent-chat','agent','agent','worker','mcp','correction','holder',
            'PRIVATE_CORR',now() + interval '3 seconds',NULL,'{\"correction_of\":\"tr-note-2\"}'::jsonb);",
    )
    .execute(&f.pool).await.unwrap();
    let hist = assert_parity(http, f, reader, &format!("/v1/projects/{sel}/history?triage_id=tr-60&kind=message")).await;
    assert!(!hist.to_string().contains("PRIVATE_CORR") && !hist.to_string().contains("PRIVATE_MARKER"));
    let rows = hist["data"]["rows"].as_array().unwrap();
    let n1 = rows.iter().find(|r| r["id"] == "tr-note-1").unwrap();
    assert_eq!((&n1["triage_id"], &n1["rich"], &n1["is_own"], &n1["revision_state"]),
               (&json!("tr-60"), &json!(true), &json!(true), &json!("corrected")));
    assert_eq!(n1["related"].as_array().unwrap().len(), 1);
    assert_eq!(n1["related"][0]["id"], "ticket-one");
    let n2 = rows.iter().find(|r| r["id"] == "tr-note-2").unwrap();
    assert!(n2.get("revision_state").is_none());
    let (status, etag, _) = get_with_etag(http, reader, &format!("/v1/projects/{sel}/history?triage_id=no-such"), Some("\"stale\"")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(etag.is_none());
}
