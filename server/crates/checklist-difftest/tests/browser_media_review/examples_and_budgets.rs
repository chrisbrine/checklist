use super::caching_fixture::MeasuredFixture;
use super::examples_heavy_seed::seed_heavy_fixture;
use super::examples_seed::{PARITY_CASES, seed_examples_window_fixture, seed_n_items};
use super::fixtures::PROJECT;
use super::seed;
use checklist_domain::{browser_selector, identity::BrowserCapability};
use checklist_store_media_authoring as media;
use checklist_store_media_decisions::approved_example;
use checklist_store_owner_service::owner_inbox::DRAFT_READINESS;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserReadSpec, IdentityService,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use serde_json::Value;

pub(super) async fn run_examples_and_budgets() {
    let m = MeasuredFixture::new().await;
    check_items_constant_statements(&m).await;
    check_examples_window_and_parity(&m).await;
    check_examples_heavy_constant_statements(&m).await;
}

pub(super) async fn read_owner(
    m: &MeasuredFixture,
    kind: ReadKind,
    round: Option<&str>,
    item: Option<&str>,
    query: Option<&str>,
) -> Value {
    let selector = browser_selector::encode(PROJECT).unwrap();
    let parsed = ReadQuery::parse(kind, query).unwrap();
    let key = CursorKey::new(1, [77; 32]);
    let spec = BrowserReadSpec {
        path: ReadPath {
            kind,
            project: Some(&selector),
            object: round,
            item,
        },
        query: &parsed,
        capability: BrowserCapability::MediaRead,
        validator: None,
        draft_readiness: DRAFT_READINESS,
    };
    let resp =
        m.f.service
            .project_access()
            .owner_web_rich(&m.f.owner.access_token, &key, spec)
            .await
            .unwrap();
    match resp.body {
        checklist_store_runtime::identity::BrowserBody::Json(v) => v,
        checklist_store_runtime::identity::BrowserBody::Text(_) => panic!("expected json"),
    }
}

async fn check_items_constant_statements(m: &MeasuredFixture) {
    let _ = (
        &m.machine_issuer,
        &m.agent,
        &m.browser_issuer,
        &m.ticket_id,
        m.browser_request(),
    );
    seed_n_items(m, "r-1", 1).await;
    seed_n_items(m, "r-50", 50).await;

    let _ = read_owner(m, ReadKind::MediaItems, Some("r-1"), None, Some("limit=50")).await;
    m.proxy.counts.reset();
    let one = read_owner(m, ReadKind::MediaItems, Some("r-1"), None, Some("limit=50")).await;
    let stmts_1 = m.proxy.counts.statements();
    let _ = (
        m.proxy.counts.snapshot(),
        m.proxy.counts.round_trips(),
        m.proxy.counts.executed(),
    );
    assert_eq!(one["data"]["rows"].as_array().unwrap().len(), 1);

    m.proxy.counts.reset();
    let fifty = read_owner(m, ReadKind::MediaItems, Some("r-50"), None, Some("limit=50")).await;
    let stmts_50 = m.proxy.counts.statements();
    assert_eq!(fifty["data"]["rows"].as_array().unwrap().len(), 50);
    eprintln!("BUDGET MediaItems: 1-item={stmts_1} stmts, 50-items={stmts_50} stmts");
    assert_eq!(
        stmts_1, stmts_50,
        "MediaItems statements must stay constant"
    );
}

async fn check_examples_window_and_parity(m: &MeasuredFixture) {
    seed_examples_window_fixture(m).await;
    verify_approved_example_parity(m).await;
    let match_q = seed::b64_url(br#"["character"]"#);
    for lim in [4, 2] {
        walk_examples_window(m, &match_q, lim).await;
    }
}

async fn verify_approved_example_parity(m: &MeasuredFixture) {
    let mut db = m.f.pool.begin().await.unwrap();
    let display = media::get_record(&mut db, PROJECT, media::ROUND, "r-disp")
        .await
        .unwrap();
    assert!(
        approved_example(&mut db, &display, "xt-032", "xd-032")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        approved_example(&mut db, &display, "xt-063", "xd-063")
            .await
            .unwrap()
            .is_some()
    );
    for (idx, mode) in PARITY_CASES {
        let got = approved_example(
            &mut db,
            &display,
            &format!("xt-{idx:03}"),
            &format!("xd-{idx:03}"),
        )
        .await;
        assert!(
            !matches!(got, Ok(Some(_))),
            "approved_example must refuse {mode}, got {got:?}"
        );
    }
    db.commit().await.unwrap();
}

async fn walk_examples_window(m: &MeasuredFixture, match_q: &str, lim: usize) {
    let mut cursor: Option<String> = None;
    let mut found = Vec::new();
    let mut empty_with_cursor = 0usize;
    for _ in 0..70 {
        let qs = match &cursor {
            Some(c) => format!("match={match_q}&limit={lim}&cursor={c}"),
            None => format!("match={match_q}&limit={lim}"),
        };
        let page = read_owner(
            m,
            ReadKind::MediaExamples,
            Some("r-disp"),
            Some("i-disp"),
            Some(&qs),
        )
        .await;
        let rows = page["data"]["rows"].as_array().unwrap();
        let has_more = page["data"]["has_more"].as_bool().unwrap();
        let next = page["data"]["next_cursor"].as_str().map(str::to_owned);
        if rows.is_empty() && has_more {
            empty_with_cursor += 1;
        }
        for row in rows {
            found.push(row["target_id"].as_str().unwrap().to_owned());
        }
        cursor = next;
        if !has_more {
            break;
        }
    }
    assert!(cursor.is_none(), "window must terminate");
    assert!(
        empty_with_cursor > 0,
        "failed places produce empty pages with cursor"
    );
    assert_eq!(
        found,
        vec!["xt-032".to_owned(), "xt-063".to_owned()],
        "limit={lim}"
    );
}

async fn check_examples_heavy_constant_statements(m: &MeasuredFixture) {
    seed_heavy_fixture(m).await;
    let _ = read_owner(m, ReadKind::MediaExamples, Some("rd-small"), Some("id-small"), Some("limit=8")).await;
    m.proxy.counts.reset();
    let small = read_owner(m, ReadKind::MediaExamples, Some("rd-small"), Some("id-small"), Some("limit=8")).await;
    let stmts_small = m.proxy.counts.statements();
    assert_eq!(small["data"]["rows"].as_array().unwrap().len(), 1);

    m.proxy.counts.reset();
    let t0 = std::time::Instant::now();
    let four = read_owner(m, ReadKind::MediaExamples, Some("rd-heavy"), Some("id-heavy"), Some("limit=4")).await;
    let ms_four = t0.elapsed().as_millis();
    assert_eq!(four["data"]["rows"].as_array().unwrap().len(), 4);

    m.proxy.counts.reset();
    let t1 = std::time::Instant::now();
    let heavy = read_owner(m, ReadKind::MediaExamples, Some("rd-heavy"), Some("id-heavy"), Some("limit=8")).await;
    let ms_eight = t1.elapsed().as_millis();
    let stmts_heavy = m.proxy.counts.statements();
    assert_eq!(heavy["data"]["rows"].as_array().unwrap().len(), 8);
    eprintln!(
        "BUDGET MediaExamples: 1x1x1={stmts_small} stmts, 8x8x8+64p+3pred={stmts_heavy} stmts (4-heavy={ms_four}ms, 8-heavy={ms_eight}ms)"
    );
    assert_eq!(stmts_small, stmts_heavy, "MediaExamples statements must be identical");
    if std::env::var_os("BENCH_EXAMPLES_P95").is_some() {
        bench_examples_p95(m).await;
    }
}

async fn bench_examples_p95(m: &MeasuredFixture) {
    let db_name = m.f.pool.connect_options().get_database().unwrap().to_owned();
    let direct_opts = super::fixtures::disposable_endpoint().database(&db_name);
    let direct_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with(direct_opts)
        .await
        .unwrap();
    let key_adm = checklist_store_admission::proof::AdmissionKey::new(&[53; 32]);
    let store = std::sync::Arc::new(checklist_store_runtime::Store::for_verified_primary(
        direct_pool,
        m.f.store.identity(),
        key_adm,
    ));
    let origin = checklist_domain::identity::Origin::parse("https://identity.example").unwrap();
    let (svc, _) = IdentityService::new(
        store,
        origin,
        super::fixtures::RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    let sel = browser_selector::encode(PROJECT).unwrap();
    let key = CursorKey::new(1, [77; 32]);
    for limit in [4usize, 2, 8] {
        bench_one_limit(&svc, &m.f.owner.access_token, &sel, &key, limit).await;
    }
}

async fn bench_one_limit(
    svc: &IdentityService,
    token: &str,
    sel: &str,
    key: &CursorKey,
    limit: usize,
) {
    let qs = format!("limit={limit}");
    let parsed = ReadQuery::parse(ReadKind::MediaExamples, Some(&qs)).unwrap();
    let mut samples = Vec::with_capacity(25);
    for iter in 0..30 {
        let spec = BrowserReadSpec {
            path: ReadPath {
                kind: ReadKind::MediaExamples,
                project: Some(sel),
                object: Some("rd-heavy"),
                item: Some("id-heavy"),
            },
            query: &parsed,
            capability: BrowserCapability::MediaRead,
            validator: None,
            draft_readiness: DRAFT_READINESS,
        };
        let start = std::time::Instant::now();
        let resp = svc
            .project_access()
            .owner_web_rich(token, key, spec)
            .await
            .unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let checklist_store_runtime::identity::BrowserBody::Json(val) = resp.body else {
            panic!("json");
        };
        assert_eq!(val["data"]["rows"].as_array().unwrap().len(), limit);
        if iter >= 5 {
            samples.push(ms);
        }
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    let p99 = *samples.last().unwrap();
    eprintln!(
        "BENCH_DIRECT MediaExamples {limit}-heavy (n=25, warmup=5): p50={p50:.1}ms p95={p95:.1}ms p99={p99:.1}ms"
    );
}
