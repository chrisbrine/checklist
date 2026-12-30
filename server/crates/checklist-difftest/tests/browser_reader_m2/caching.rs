//! CL-694 Part 1: server caching foundations — round-trip counts, query counts,
//! statement cache capacity, and EXPLAIN (ANALYZE, BUFFERS) verification.

use super::caching_fixture::{MeasuredFixture, WireCounts};
use super::fixtures::{PROJECT, create_disposable_database, disposable_endpoint};
use checklist_domain::identity::{Audience, BrowserCapability};
use checklist_store_core::{Lane, Primary};
use checklist_store_projects::Read;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserReadSpec, Mutation,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use serde_json::{Value, json};

#[path = "task_context_waits.rs"]
mod task_context_waits;

fn log_and_assert_budget(label: &str, counts: &WireCounts, max_stmts: usize) {
    let (q, e, s) = counts.snapshot();
    let stmts = counts.statements();
    let rt = counts.round_trips();
    let executed = counts.executed();
    let listing: String = executed
        .iter()
        .enumerate()
        .map(|(i, sql)| format!("\n  {:>2}. {sql}", i + 1))
        .collect();
    eprintln!("MEASURE {label}: stmts={stmts} rt={rt} (Q={q} E={e} S={s}){listing}");
    assert!(
        stmts <= max_stmts,
        "{label}: expected <= {max_stmts} statements, got {stmts} (Q={q} E={e} S={s}){listing}"
    );
}

async fn warm_primary_lanes(primary: &Primary) {
    for lane in [Lane::Read, Lane::Write, Lane::Snapshot] {
        let (tx, _) = primary.begin(lane).await.unwrap();
        tx.rollback().await.unwrap();
    }
    let (tx, _) = primary.begin_with(Lane::Snapshot, false).await.unwrap();
    tx.rollback().await.unwrap();
    let (tx, _) = primary.begin_observation().await.unwrap();
    tx.rollback().await.unwrap();
    let (tx, _) = primary.begin_maintenance(None).await.unwrap();
    tx.rollback().await.unwrap();
}

async fn assert_primary_begin_counts(m: &MeasuredFixture) {
    let primary = Primary::for_verified_primary(m.f.pool.clone(), m.f.store.identity());
    warm_primary_lanes(&primary).await;
    for (label, lane, wait) in [
        ("Primary::begin(Read)", Some(Lane::Read), true),
        ("Primary::begin(Write)", Some(Lane::Write), true),
        ("Primary::begin(Snapshot)", Some(Lane::Snapshot), true),
        (
            "Primary::begin_with(Snapshot,false)",
            Some(Lane::Snapshot),
            false,
        ),
        ("Primary::begin_maintenance", None, true),
    ] {
        m.proxy.counts.reset();
        let (tx, _) = match lane {
            Some(l) => primary.begin_with(l, wait).await.unwrap(),
            None => primary.begin_maintenance(None).await.unwrap(),
        };
        let (q, e, _) = m.proxy.counts.snapshot();
        log_and_assert_budget(label, &m.proxy.counts, 2);
        assert_eq!((q, e), (1, 1), "{label}: expected 1 Q + 1 E");
        tx.rollback().await.unwrap();
    }
    m.proxy.counts.reset();
    let (tx, _) = primary.begin_observation().await.unwrap();
    let (q, e, _) = m.proxy.counts.snapshot();
    log_and_assert_budget("Primary::begin_observation", &m.proxy.counts, 2);
    assert_eq!((q, e), (1, 1), "begin_observation: expected 1 Q + 1 E");
    tx.rollback().await.unwrap();
}

async fn assert_agent_read_counts(m: &MeasuredFixture) {
    let tok = &m.agent.access_token;
    let reads: [(&str, Read<'_>, Value, usize); 5] = [
        ("agent read Policy", Read::Policy(PROJECT), json!({}), 7),
        (
            "agent read Ticket",
            Read::Ticket(PROJECT, &m.ticket_id),
            json!({}),
            12,
        ),
        ("agent read Resolve", Read::Resolve, json!({}), 7),
        (
            "agent read Projects(compact)",
            Read::Projects,
            json!({"detail_level": "compact"}),
            6,
        ),
        ("agent read Projects(full)", Read::Projects, json!({}), 7),
    ];
    for (label, read, args, max_stmts) in reads {
        m.f.service
            .read_project_resource(tok, read, &args)
            .await
            .unwrap();
        m.proxy.counts.reset();
        let view =
            m.f.service
                .read_project_resource(tok, read, &args)
                .await
                .unwrap();
        log_and_assert_budget(label, &m.proxy.counts, max_stmts);
        assert!(!view.etag.is_empty(), "{label} returned empty etag");
    }

    let ctx_args = json!({"task_id": m.ticket_id});
    m.f.service
        .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
        .await
        .unwrap();
    m.proxy.counts.reset();
    m.f.service
        .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
        .await
        .unwrap();
    log_and_assert_budget("agent workflow_read(task_context)", &m.proxy.counts, 22);

    m.f.service.service_status(Some(tok), None).await.unwrap();
    m.proxy.counts.reset();
    m.f.service.service_status(Some(tok), None).await.unwrap();
    log_and_assert_budget("agent service_status", &m.proxy.counts, 11);
}

async fn assert_browser_read_counts(m: &MeasuredFixture) {
    let breq = m.browser_request();
    let (tx, _) =
        m.f.service
            .browser_snapshot(&breq.access, breq.peer())
            .await
            .unwrap();
    tx.commit().await.unwrap();
    m.proxy.counts.reset();
    let (tx, _) =
        m.f.service
            .browser_snapshot(&breq.access, breq.peer())
            .await
            .unwrap();
    log_and_assert_budget("browser_snapshot", &m.proxy.counts, 6);
    tx.commit().await.unwrap();

    let key = CursorKey::new(1, [77; 32]);
    let selector = checklist_domain::browser_selector::encode(PROJECT).unwrap();
    let readiness: checklist_store_core::DraftReadiness = |_, _, _, _| Box::pin(async { Ok(true) });
    for (label, kind, cap, max_stmts) in [
        (
            "browser_rich(Epics)",
            ReadKind::Epics,
            BrowserCapability::EpicsRead,
            9,
        ),
        (
            "browser_rich(Policy)",
            ReadKind::Policy,
            BrowserCapability::ProjectsRead,
            8,
        ),
    ] {
        let query = ReadQuery::parse(kind, None).unwrap();
        let make_spec = || BrowserReadSpec {
            path: ReadPath {
                kind,
                project: Some(&selector),
                object: None,
                item: None,
            },
            query: &query,
            capability: cap,
            validator: None,
            draft_readiness: readiness,
        };
        m.f.service
            .project_access()
            .browser_rich(breq.clone(), &key, make_spec())
            .await
            .unwrap();
        m.proxy.counts.reset();
        m.f.service
            .project_access()
            .browser_rich(breq.clone(), &key, make_spec())
            .await
            .unwrap();
        log_and_assert_budget(label, &m.proxy.counts, max_stmts);
    }
}

async fn assert_agent_write_counts(m: &MeasuredFixture) {
    let tok = &m.agent.access_token;
    for (rev, title, measure) in [(1, "Updated 1", false), (2, "Updated 2", true)] {
        let adm = m.f.service.mint(tok, Audience::Agent).await.unwrap();
        let args = json!({
            "task_id": m.ticket_id,
            "expected_revision": rev,
            "patch": {"title": title}
        });
        if measure {
            m.proxy.counts.reset();
        }
        let receipt =
            m.f.service
                .write_project_resource(
                    tok,
                    "task_edit",
                    Some(PROJECT),
                    &args,
                    Mutation {
                        command_id: &adm.command_id.to_string(),
                        admission: Some(adm.proof()),
                        signature: None,
                    },
                )
                .await
                .unwrap();
        assert!(
            matches!(
                receipt.outcome,
                checklist_store_admission::ReceiptOutcome::Terminal(
                    checklist_store_admission::Terminal::Success(_)
                )
            ),
            "expected task_edit success, got {:?}",
            receipt.outcome
        );
        if measure {
            log_and_assert_budget(
                "agent write_project_resource(task_edit)",
                &m.proxy.counts,
                36,
            );
        }
    }
}

#[checklist_test_pg::pg_test]
async fn cl694_part1_measure_query_counts() {
    let m = MeasuredFixture::new().await;
    assert_primary_begin_counts(&m).await;
    assert_agent_read_counts(&m).await;
    assert_browser_read_counts(&m).await;
    assert_agent_write_counts(&m).await;
}

#[checklist_test_pg::pg_test]
async fn statement_cache_retains_more_than_100_prepared_statements_on_pg19() {
    let endpoint = disposable_endpoint();
    let db = create_disposable_database(&endpoint).await;
    // Keep the disposable endpoint's credentials and parameters; only the database changes.
    let mut url = reqwest::Url::parse(&std::env::var("CHECKLIST_TEST_DATABASE_URL").unwrap())
        .expect("disposable database URL");
    url.set_path(&db);
    let pool = checklist_store_core::postgres::connect_lazy(url.as_str()).unwrap();
    let mut conn = pool.acquire().await.unwrap();
    for i in 0..150_i32 {
        let sql = format!("SELECT $1::int + {i}");
        let value: i32 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(1_i32)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(value, i + 1);
    }
    let prepared: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_prepared_statements")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(
        prepared >= 150,
        "expected >= 150 cached prepared statements (capacity=1024), got {prepared}"
    );
    drop(conn);
    pool.close().await;
}

async fn explain_plan(pool: &sqlx::PgPool, label: &str, sql: &str, args: &[&str]) {
    let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS) {sql}"
    )));
    for arg in args {
        query = query.bind(*arg);
    }
    let lines = query.fetch_all(pool).await.unwrap();
    assert!(!lines.is_empty(), "{label}: empty EXPLAIN plan");
    eprintln!("EXPLAIN {label}:\n{}", lines.join("\n"));
}

async fn explain_browser_and_directions(m: &MeasuredFixture) {
    let br_lines: Vec<String> = sqlx::query_scalar(
        "EXPLAIN (ANALYZE, BUFFERS) \
         SELECT k.public_key, (r.issuer_id IS NOT NULL) \
         FROM checklist.issuer_keys k \
         LEFT JOIN checklist.identity_browser_readers r \
           ON r.issuer_id = k.issuer_id AND r.login = $4 AND r.web_origin = $5 \
         WHERE k.issuer_id = $1 AND k.generation = $2 \
           AND k.purpose = $3 AND k.revoked_at IS NULL \
         FOR SHARE OF k",
    )
    .bind(&m.browser_issuer)
    .bind(1_i64)
    .bind("browser_gateway_signing")
    .bind("cache-reader")
    .bind("https://checklist-web.nalgrove.home.arpa:8444")
    .fetch_all(&m.f.pool)
    .await
    .unwrap();
    assert!(!br_lines.is_empty());
    eprintln!("EXPLAIN verify_browser_reader:\n{}", br_lines.join("\n"));

    let dir_lines: Vec<String> = sqlx::query_scalar(
        "EXPLAIN (ANALYZE, BUFFERS) \
         WITH directions AS ( \
           SELECT m.id,m.revision,EXISTS( \
             SELECT 1 FROM checklist.direction_dispositions d WHERE d.project_id=m.project_id \
                AND d.task_id=m.task_id AND d.direction_id=m.id \
           ) AS addressed \
           FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2 \
            AND m.origin='owner_verified' AND m.requires_action \
            AND COALESCE((m.details->>'retracted')::boolean,false)=false \
          ) \
          SELECT count(*),COALESCE(bool_or(NOT addressed),false), \
             count(*) FILTER (WHERE id::text = ANY($3)), \
             (SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton), \
             (SELECT generation::bigint FROM checklist.project_grants \
              WHERE project_id=$1 AND issuer_id=$4 AND revoked_at IS NULL) \
          FROM directions",
    )
    .bind(PROJECT)
    .bind(&m.ticket_id)
    .bind(Vec::<String>::new())
    .bind(&m.agent.issuer_id)
    .fetch_all(&m.f.pool)
    .await
    .unwrap();
    assert!(!dir_lines.is_empty());
    eprintln!(
        "EXPLAIN directions_current_with_ids:\n{}",
        dir_lines.join("\n")
    );
}

#[checklist_test_pg::pg_test]
fn explain_hot_caching_queries() {
    crate::shared_rt().block_on(async {
        let m = crate::shared_ro_measured().await;
        explain_plan(
            &m.f.pool,
            "check_identity",
            "SELECT server_id,incarnation,admission_mode,authority_epoch,pg_is_in_recovery(),\
             EXISTS (SELECT FROM checklist.promotion_boundary WHERE promoted_at IS NULL),\
             EXISTS (SELECT FROM checklist.events_default) FROM checklist.installation WHERE singleton",
            &[],
        )
        .await;
        explain_plan(
            &m.f.pool,
            "project_actions_lock",
            include_str!(
                "../../../checklist-store-native/src/broker_sessions/project_actions_lock.sql"
            ),
            &[&m.agent.issuer_id, PROJECT],
        )
        .await;
        let res_sql = include_str!("../../../checklist-store-projects/src/resolution.sql");
        let res_lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, BUFFERS) {res_sql}"
        )))
        .bind(&m.agent.issuer_id)
        .bind(2049_i64)
        .fetch_all(&m.f.pool)
        .await
        .unwrap();
        assert!(!res_lines.is_empty());
        eprintln!("EXPLAIN resolution.sql:\n{}", res_lines.join("\n"));
        explain_browser_and_directions(m).await;
    });
}
