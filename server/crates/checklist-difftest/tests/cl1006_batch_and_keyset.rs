//! CL-1006 regression suite: batched SQL query counts, independent `my_work` pagination,
//! keyset cursor parity/tamper checks, and live PG 19 `EXPLAIN (GENERIC_PLAN)` validation.

#[path = "cl1006_batch_and_keyset/ac_checks.rs"]
mod ac_checks;
#[path = "sql_plans/analyze.rs"]
mod analyze;
#[path = "sql_plans/analyze_events.rs"]
mod analyze_events;
#[path = "sql_plans/analyze_uuid.rs"]
mod analyze_uuid;
#[path = "sql_plans/db.rs"]
mod db;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "sql_plans/plan_retry.rs"]
mod plan_retry;
#[path = "projects/query_counter.rs"]
mod query_counter;
#[path = "cl1006_batch_and_keyset/rework_regressions.rs"]
mod rework_regressions;
#[path = "sql_plans/seed.rs"]
mod seed;
#[path = "sql_plans/seed_sql.rs"]
mod seed_sql;
#[path = "cl1006_batch_and_keyset/sql_inventory.rs"]
mod sql_inventory;

use ac_checks::{
    seed_targets, verify_links_and_bulk, verify_media_authoring_batch,
    verify_pending_notes_and_inbox,
};
use analyze::{CatalogMeta, analyze_plan};
use checklist_domain::identity::Permission;
use checklist_store_admission::{read_receipt_payload, save_payload};
use checklist_store_agent_service::my_work::{MyWorkCaller, MyWorkQuery, read_my_work};
use checklist_store_core::{AuthError, Error, Identity};
use checklist_store_identity_service::assembly::session_views::{
    CursorKey, SessionPage, session_projection, session_rows,
};
use checklist_store_project_service::projects::ReadError;
use identity_fixture::{Fixture, Key, PROJECT, machine_approval, native_binding};
use plan_retry::{explain_statement, is_plannable_part, split_sql_statements};
use query_counter::CountedPg;
use serde_json::{Value, json};
use sql_inventory::{all_cl1006_queries, seed_project, seed_statuses};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

async fn load_uuid_cols(conn: &mut PgConnection) -> BTreeSet<(String, String)> {
    let sql = "SELECT c.relname,a.attname FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid \
               JOIN pg_namespace n ON n.oid=c.relnamespace JOIN pg_type t ON t.oid=a.atttypid \
               WHERE n.nspname='checklist' AND a.attnum>0 AND NOT a.attisdropped AND t.typname='uuid'";
    sqlx::query_as::<_, (String, String)>(sql)
        .fetch_all(conn)
        .await
        .expect("uuid cols")
        .into_iter()
        .collect()
}

async fn check_one_sql(
    conn: &mut PgConnection,
    meta: &CatalogMeta,
    name: &str,
    part: &str,
    out: &mut Vec<String>,
) -> f64 {
    let pair = match explain_statement(conn, part).await {
        Ok(pair) => pair,
        Err(err) => {
            out.push(format!("{name}: EXPLAIN error: {err}"));
            return 0.0;
        }
    };
    let g = analyze_plan(&pair.generic, meta, true, pair.custom.as_ref());
    let mut worst = g.worst_cost;
    let mut flags = g.flags;
    if let Some(cp) = &pair.custom {
        let c = analyze_plan(cp, meta, false, None);
        worst = worst.max(c.worst_cost);
        flags.extend(c.flags);
    }
    out.extend(
        flags
            .into_iter()
            .map(|f| format!("{name}: [{}] {}", f.rule, f.detail)),
    );
    worst
}

#[checklist_test_pg::pg_test]
async fn cl1006_new_and_modified_sql_plans_are_index_backed() {
    let root = db::repo_root();
    let Some(seeded) = db::shared_db().await else {
        return;
    };
    let stats = seed::load_production_stats(&root);
    let mut conn = seeded.connect().await;
    db::apply_planner_settings(&mut conn, &stats["settings"]).await;
    let meta = CatalogMeta::from_stats(&stats, load_uuid_cols(&mut conn).await);

    let parts: Vec<(String, String)> = all_cl1006_queries(&root)
        .into_iter()
        .flat_map(|(name, raw)| {
            split_sql_statements(&raw)
                .into_iter()
                .filter(|s| is_plannable_part(s))
                .map(move |part| (name.clone(), part))
        })
        .collect();
    let (mut failures, mut max_cost) = (Vec::new(), 0.0_f64);
    for (name, part) in &parts {
        let cost = check_one_sql(&mut conn, &meta, name, part, &mut failures).await;
        max_cost = max_cost.max(cost);
    }
    let checked = parts.len();
    println!(
        "CL-1006 PG 19 EXPLAIN verified {checked} statements (max_cost={max_cost:.1}, failures={})",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "CL-1006 SQL plan violations ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[checklist_test_pg::pg_test]
async fn cl1006_ac1_media_authoring_pending_notes_and_inbox_batched() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_project(&f.pool, PROJECT, "ID").await;
    let mut counted = CountedPg::connect(&f.pool).await;
    verify_media_authoring_batch(&mut counted).await;
    verify_pending_notes_and_inbox(&f, &mut counted).await;
}

#[checklist_test_pg::pg_test]
async fn cl1006_ac2_payload_parts_links_relation_list_and_bulk() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_project(&f.pool, PROJECT, "ID").await;
    let (todo, _, epic) = seed_statuses(&f.pool, PROJECT).await;
    let mut counted = CountedPg::connect(&f.pool).await;

    let big = json!({"blob": "x".repeat(660_000)});
    let bytes = serde_json::to_vec(&big).unwrap();
    counted.reset();
    let pid = save_payload(&mut counted.conn, &bytes).await.unwrap();
    let q_pay = counted.queries();
    assert_eq!(
        q_pay, 2,
        "save_payload(660KB) must use 2 queries, got {q_pay}"
    );
    let loaded = read_receipt_payload(&mut counted.conn, pid).await.unwrap();
    assert_eq!(loaded, big);
    println!("CL-1006 AC2 save_payload(660KB)={q_pay} queries");

    let ids = seed_targets(&f.pool, &todo, &epic).await;
    verify_links_and_bulk(&mut counted, &ids, &epic).await;
}

async fn seed_my_work_attempts(pool: &PgPool, session: &str, todo: &str, ip: &str, epic: &str) {
    let t_sql = "INSERT INTO checklist.tickets(project_id,id,revision,key,epic_id,title,status_id,\
        priority,kind,readiness,archived,trashed,purged) \
        VALUES($1,$2,1,$3,$4,$5,$6,$7,'work','ready',false,false,false)";
    let a_sql = "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,session_id,\
        authorization_generation,state,started_at) \
        VALUES($1,$2,1,$3,$4,$5,1,'active',clock_timestamp()-($6::int*interval '1 second'))";
    let u_sql = "UPDATE checklist.tickets SET active_attempt_id=$3 WHERE project_id=$1 AND id=$2";
    for i in 0i32..52 {
        let (tid, aid) = (format!("mw-c-{i:02}"), format!("att-c-{i:02}"));
        let (k, t) = (format!("ID-{}", 200 + i), format!("Claim {i}"));
        binds!(sqlx::query(t_sql), PROJECT, &tid, k, epic, t, ip, "normal")
            .execute(pool)
            .await
            .unwrap();
        binds!(
            sqlx::query(a_sql),
            PROJECT,
            &aid,
            &tid,
            "implementation",
            session,
            i
        )
        .execute(pool)
        .await
        .unwrap();
        binds!(sqlx::query(u_sql), PROJECT, &tid, &aid)
            .execute(pool)
            .await
            .unwrap();
    }
    for i in 0i32..2 {
        let (tid, aid) = (format!("mw-r-{i:02}"), format!("att-r-{i:02}"));
        let (k, t) = (format!("ID-{}", 300 + i), format!("Review {i}"));
        binds!(sqlx::query(t_sql), PROJECT, &tid, k, epic, t, todo, "high")
            .execute(pool)
            .await
            .unwrap();
        binds!(
            sqlx::query(a_sql),
            PROJECT,
            &aid,
            &tid,
            "review",
            session,
            i
        )
        .execute(pool)
        .await
        .unwrap();
    }
}

fn task_ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x["task_id"].as_str().unwrap().to_owned())
        .collect()
}

fn make_my_work_caller<'a>(session_id: &'a str, grants: &'a [(String, i64)]) -> MyWorkCaller<'a> {
    MyWorkCaller {
        session_id,
        generation: 1,
        authority_epoch: 1,
        identity: Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        },
        projects: grants,
    }
}

async fn call_my_work(
    conn: &mut PgConnection,
    caller: MyWorkCaller<'_>,
    args: Value,
    key: &[u8; 32],
) -> Result<Value, ReadError> {
    read_my_work(conn, caller, MyWorkQuery::from_args(&args).unwrap(), key).await
}

async fn verify_my_work_pagination(pool: &PgPool, session_id: &str) {
    let grants = vec![(PROJECT.to_owned(), 1)];
    let caller = make_my_work_caller(session_id, &grants);
    let (cur_key, mut counted) = ([11u8; 32], CountedPg::connect(pool).await);
    counted.reset();
    let p1 = call_my_work(
        &mut counted.conn,
        caller,
        json!({"include_suggestions":true}),
        &cur_key,
    )
    .await
    .unwrap();
    let q1 = counted.queries();
    assert!(
        q1 <= 15,
        "combined my_work should use <=15 queries, got {q1}"
    );
    let c1 = task_ids(&p1["active_claims"]);
    assert_eq!(
        (c1.len(), p1["active_reviews"].as_array().unwrap().len()),
        (50, 2)
    );
    assert_eq!(p1["sections"]["active_claims"]["has_more"], true);
    assert_eq!(p1["sections"]["active_reviews"]["has_more"], false);
    let cur = p1["sections"]["active_claims"]["next_cursor"]
        .as_str()
        .unwrap();
    let p2 = call_my_work(
        &mut counted.conn,
        caller,
        json!({"include_suggestions":true,"cursor":cur}),
        &cur_key,
    )
    .await
    .unwrap();
    let c2 = task_ids(&p2["active_claims"]);
    assert_eq!(
        (c2.len(), p2["active_reviews"].as_array().unwrap().len()),
        (2, 2)
    );
    assert_eq!(c1.into_iter().chain(c2).collect::<BTreeSet<_>>().len(), 52);
    let bad = call_my_work(
        &mut counted.conn,
        caller,
        json!({"include_suggestions":true,"cursor":"agents2.tampered"}),
        &cur_key,
    )
    .await;
    assert!(matches!(
        bad,
        Err(ReadError::Auth(AuthError::Store(Error::CursorReset)))
    ));
    println!("CL-1006 AC3 my_work(52 claims + 2 reviews): page1={q1} queries, pagination ok");
}

#[checklist_test_pg::pg_test]
async fn cl1006_ac3_my_work_multi_cte_and_independent_active_pagination() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_project(&f.pool, PROJECT, "ID").await;
    let (todo, ip, epic) = seed_statuses(&f.pool, PROJECT).await;
    let key = Key::new();
    let app = machine_approval(Permission::Write);
    let machine = f.enroll_approved_machine("cl1006-mw", &key, app).await;
    let agent = f.agent(&key, &machine, &native_binding()).await;
    seed_my_work_attempts(&f.pool, &agent.issuer_id, &todo, &ip, &epic).await;
    verify_my_work_pagination(&f.pool, &agent.issuer_id).await;
}

async fn fetch_session_page(conn: &mut PgConnection, key: &CursorKey, args: &Value) -> Value {
    let page = SessionPage::parse(args, key, "owner").unwrap();
    let rows = session_rows(conn, PROJECT, None, true, &page)
        .await
        .unwrap();
    session_projection(rows, &page).unwrap()
}

fn session_ids(proj: &Value) -> Vec<String> {
    proj["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn collect_session_pages(conn: &mut PgConnection, key: &CursorKey) -> (usize, Vec<String>) {
    let (mut seen, mut cursor, mut pages) = (Vec::new(), None::<String>, 0usize);
    while pages < 20 {
        let args = cursor.as_ref().map_or_else(
            || json!({"project_id":PROJECT,"limit":3}),
            |c| json!({"project_id":PROJECT,"limit":3,"cursor":c}),
        );
        let proj = fetch_session_page(conn, key, &args).await;
        seen.extend(session_ids(&proj));
        pages += 1;
        cursor = proj
            .get("next_cursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    (pages, seen)
}

#[checklist_test_pg::pg_test]
async fn cl1006_ac3_session_list_keyset_pagination_and_tamper_check() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_project(&f.pool, PROJECT, "ID").await;
    let s_sql = "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,\
        state,principal) VALUES($1,1,'claude',1,'active','worker')";
    let sp_sql = "INSERT INTO checklist.session_projects(project_id,session_id,status,generation,inbox_ordinal) \
        VALUES($1,$2,'active',1,$3)";
    for i in 0i64..7 {
        let sid = format!("cl1006-sess-{i:02}");
        sqlx::query(s_sql)
            .bind(&sid)
            .execute(&f.pool)
            .await
            .unwrap();
        binds!(sqlx::query(sp_sql), PROJECT, &sid, i)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    let key = CursorKey::new(1, [29u8; 32]);
    let mut conn = f.pool.acquire().await.unwrap();
    let full = fetch_session_page(&mut conn, &key, &json!({"project_id":PROJECT,"limit":50})).await;
    let expected = session_ids(&full);
    assert_eq!(expected.len(), 7);
    let (pages, seen) = collect_session_pages(&mut conn, &key).await;
    assert_eq!((pages, seen), (3, expected));
    let bad = SessionPage::parse(
        &json!({"project_id":PROJECT,"limit":3,"cursor":"bad-token"}),
        &key,
        "owner",
    );
    assert!(matches!(
        bad,
        Err(ReadError::Auth(AuthError::Store(Error::CursorReset)))
    ));
    println!("CL-1006 AC3 session_list keyset: 7 sessions across {pages} pages matched");
}
