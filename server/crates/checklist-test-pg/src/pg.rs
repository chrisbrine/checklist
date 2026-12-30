use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgQueryResult};
use sqlx::{Connection, Error, PgConnection, PgPool};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{
    Arc, Mutex, Once, OnceLock, PoisonError,
    atomic::{AtomicUsize, Ordering},
};
use std::{env, process, str::FromStr, time::Duration};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use uuid::Uuid;

type TemplateSlot = (OnceCell<String>, AsyncMutex<()>);

fn parse_loopback_endpoint(raw: &str) -> PgConnectOptions {
    let ep = PgConnectOptions::from_str(raw).expect("db URL");
    assert_eq!(ep.get_host(), "127.0.0.1", "disposable loopback only");
    ep
}

fn log_skip_once(flag: &Once, gate: &str, var: &str) {
    flag.call_once(|| {
        let name = gate.split("::").next().unwrap_or(gate);
        let mut err = io::stderr();
        let _ = writeln!(err, "{name} skipped: {var} unset");
    });
}

/// Returns `true` when `CHECKLIST_TEST_DATABASE_URL` is configured.
/// When unset, prints a single skip notice to stderr and returns `false`
/// without terminating sibling tests in the same process.
pub fn has_disposable_db(gate: &str) -> bool {
    if env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some() {
        return true;
    }
    static SKIP: Once = Once::new();
    log_skip_once(&SKIP, gate, "CHECKLIST_TEST_DATABASE_URL");
    false
}

/// Returns `true` when either `CHECKLIST_STORE_TEST_DATABASE_URL` or
/// `CHECKLIST_TEST_DATABASE_URL` is configured.
pub fn has_integration_db(gate: &str) -> bool {
    if env::var_os("CHECKLIST_STORE_TEST_DATABASE_URL").is_some()
        || env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some()
    {
        return true;
    }
    static SKIP: Once = Once::new();
    log_skip_once(&SKIP, gate, "CHECKLIST_STORE_TEST_DATABASE_URL");
    false
}

/// Parse `CHECKLIST_TEST_DATABASE_URL` when set, enforcing loopback-only host.
pub fn try_disposable_endpoint() -> Option<PgConnectOptions> {
    let test_dsn = env::var_os("CHECKLIST_TEST_DATABASE_URL")?;
    Some(parse_loopback_endpoint(
        test_dsn.to_str().expect("UTF-8 URL"),
    ))
}

/// Parse `CHECKLIST_STORE_TEST_DATABASE_URL` (falling back to
/// `CHECKLIST_TEST_DATABASE_URL`) when set, enforcing loopback-only host.
pub fn try_integration_endpoint() -> Option<PgConnectOptions> {
    let dsn = env::var_os("CHECKLIST_STORE_TEST_DATABASE_URL")
        .or_else(|| env::var_os("CHECKLIST_TEST_DATABASE_URL"))?;
    Some(parse_loopback_endpoint(dsn.to_str().expect("UTF-8 URL")))
}

/// Parse `CHECKLIST_TEST_DATABASE_URL`, panicking with guidance if unset.
pub fn disposable_endpoint() -> PgConnectOptions {
    try_disposable_endpoint().expect(
        "CHECKLIST_TEST_DATABASE_URL must be set (guard PG tests with has_disposable_db or try_disposable_endpoint)",
    )
}

pub async fn connect_control(endpoint: &PgConnectOptions) -> PgConnection {
    let mut c = PgConnection::connect_with(endpoint).await.unwrap();
    let v: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert!((190_000..200_000).contains(&v.parse::<u32>().expect("numeric server version")));
    c
}

pub async fn exec_ddl(c: &mut PgConnection, sql: String) -> sqlx::Result<PgQueryResult> {
    sqlx::query(sqlx::AssertSqlSafe(sql)).execute(c).await
}

pub async fn create_disposable_database(endpoint: &PgConnectOptions, prefix: &str) -> String {
    let mut control = connect_control(endpoint).await;
    let db = format!("{prefix}_{}", Uuid::new_v4().simple());
    exec_ddl(&mut control, format!("CREATE DATABASE {db}"))
        .await
        .unwrap();
    let _ = control.close().await;
    db
}

pub async fn clone_migrated_database(ep: &PgConnectOptions, prefix: &str) -> String {
    static TPLS: OnceLock<Mutex<HashMap<String, Arc<TemplateSlot>>>> = OnceLock::new();
    let (h, p, u, d) = (
        ep.get_host(),
        ep.get_port(),
        ep.get_username(),
        ep.get_database().unwrap_or_default(),
    );
    let slot = TPLS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(format!("{h}:{p}:{u}:{d}"))
        .or_insert_with(|| Arc::new((OnceCell::new(), AsyncMutex::new(()))))
        .clone();
    let tpl = slot.0.get_or_init(|| Box::pin(build_template(ep))).await;
    let _guard = slot.1.lock().await;
    clone_from_template(ep, tpl, prefix).await
}

/// Clone a disposable database from an existing template database, retrying transient
/// PostgreSQL 55006 (`object_in_use`) errors while concurrent sessions drain.
pub async fn clone_from_template(ep: &PgConnectOptions, template: &str, prefix: &str) -> String {
    let mut c = PgConnection::connect_with(ep).await.unwrap();
    let db = format!("{prefix}_{}", Uuid::new_v4().simple());
    let sql = format!("CREATE DATABASE {db} TEMPLATE {template}");
    for attempt in 0..20 {
        let Err(err) = exec_ddl(&mut c, sql.clone()).await else {
            let _ = c.close().await;
            return db;
        };
        let busy = matches!(&err, Error::Database(d) if d.code().as_deref() == Some("55006"));
        assert!(busy && attempt + 1 < 20, "clone from {template}: {err}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("exhausted template clone retries for {template}");
}

/// Wait until a freshly-prepared template database has zero active sessions.
pub async fn wait_for_zero_sessions(c: &mut PgConnection, db_name: &str) {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1";
    for _ in 0..200 {
        let q = sqlx::query_scalar::<_, i64>(sql).bind(db_name);
        if q.fetch_one(&mut *c).await.unwrap() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("template database {db_name} still has active sessions");
}

async fn build_template(ep: &PgConnectOptions) -> String {
    let mut c = connect_control(ep).await;
    let tpl = format!("identity_tpl_{}_{}", process::id(), Uuid::new_v4().simple());
    exec_ddl(&mut c, format!("CREATE DATABASE {tpl}"))
        .await
        .unwrap();
    let opts = PgPoolOptions::new().max_connections(1);
    let pool = opts.connect_with(ep.clone().database(&tpl)).await.unwrap();
    checklist_store_core::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .expect("template migrations");
    pool.close().await;
    wait_for_zero_sessions(&mut c, &tpl).await;
    let _ = c.close().await;
    tpl
}

pub async fn drop_disposable_database(endpoint: &PgConnectOptions, db_name: &str) {
    let mut conn = PgConnection::connect_with(endpoint)
        .await
        .expect("connect admin PG for teardown");
    let ddl = format!("DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)");
    exec_ddl(&mut conn, ddl)
        .await
        .expect("drop disposable database");
    let _ = conn.close().await;
}

pub async fn counted_pool(endpoint: PgConnectOptions) -> (PgPool, Arc<AtomicUsize>) {
    let checkouts = Arc::new(AtomicUsize::new(0));
    let (new_conn, reused_conn) = (checkouts.clone(), checkouts.clone());
    let pool = PgPoolOptions::new()
        .max_connections(6)
        .after_connect(move |_, _| {
            new_conn.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        })
        .before_acquire(move |_, _| {
            reused_conn.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(true) })
        })
        .connect_with(endpoint)
        .await
        .expect("synthetic database connection");
    (pool, checkouts)
}

/// A one-connection pool on a new, empty disposable database; `purpose` names it in failures.
pub async fn disposable_pool(purpose: &str) -> PgPool {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint, "identity").await;
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.database(&database))
        .await
        .unwrap_or_else(|error| panic!("connect disposable {purpose} database: {error}"))
}
