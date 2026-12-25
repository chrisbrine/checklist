//! CL-886: a maintenance turn may take as long as it likes. Jobs start, and the primary guard is
//! checked, as if it did not run.

use super::*;
use checklist_store_core::{InitialMode, initialize, migrate};
use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
use tokio::time::{Instant, sleep};

/// The key of the primary guard in `startup.rs`.
const PRIMARY_LOCK: i64 = 0x434c_3349_4130;
const PROJECT: &str = "held-project";
const IDENTITY: Identity = Identity {
    server_id: Uuid::from_u128(0x0b89_7c58_1412),
    incarnation: Uuid::from_u128(0xd454_c1ac_fb98),
};
/// Far below the length of the held turn, and long enough for a busy computer.
const SOON: Duration = Duration::from_secs(5);
/// One check every 5 s, one check of at most 3 s, and some slack.
const CHECKED: Duration = Duration::from_secs(10);

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn a_held_maintenance_turn_keeps_neither_jobs_nor_the_primary_check_waiting(pool: PgPool) {
    seed(&pool).await;
    let (_stop, shutdown) = watch::channel(false);
    let application = Application::open(
        &settings(&pool),
        &pool,
        &Authority::from_static("127.0.0.1:8080"),
        shutdown,
    )
    .await
    .unwrap()
    .expect("the application has its keys");
    until("a held turn", SOON * 2, async || held(&pool).await).await;

    let mut slowest = Duration::ZERO;
    for number in 0..6 {
        slowest = slowest.max(run_job(&pool, number).await);
        let age = guard_age(&pool).await;
        assert!(age < CHECKED, "the primary was last checked {age:?} ago");
        sleep(Duration::from_secs(2)).await;
    }
    assert!(held(&pool).await, "the turn ended before the last job");
    println!("slowest of 6 jobs during a held turn: {slowest:?}");

    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype='advisory' AND (classid::bigint<<32|objid::bigint)=$1 AND database=(SELECT oid FROM pg_database WHERE datname=current_database())")
        .bind(PRIMARY_LOCK)
        .execute(&pool)
        .await
        .unwrap();
    until("a fenced store", CHECKED, async || {
        application.store.public_authority_epoch().await.is_err()
    })
    .await;
    assert!(
        held(&pool).await,
        "the turn ended before the lost primary was seen"
    );
}

async fn until(what: &str, limit: Duration, ready: impl AsyncFn() -> bool) {
    let end = Instant::now() + limit;
    while !ready().await {
        assert!(Instant::now() < end, "no {what} within {limit:?}");
        sleep(Duration::from_millis(50)).await;
    }
}

/// Queue one job for a lane that does next to nothing, and wait until it has ended.
async fn run_job(pool: &PgPool, number: i32) -> Duration {
    let queued = Instant::now();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES ($1,'closed_evidence',$1::text,$2,'no-ticket-'||$3::int,'ready',clock_timestamp())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(number)
    .execute(pool)
    .await
    .unwrap();
    until("finished job", SOON, async || {
        let (state, attempts): (String, i32) =
            sqlx::query_as("SELECT state,attempt_count FROM checklist.worker_jobs WHERE id=$1")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(attempts <= 1, "the job lost its lease");
        state == "complete"
    })
    .await;
    queued.elapsed()
}

/// Whether a statement of the clean-up sleeps now.
async fn held(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM pg_stat_activity
          WHERE datname=current_database() AND wait_event='PgSleep')",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// How long ago the connection that holds the primary guard began its last statement.
async fn guard_age(pool: &PgPool) -> Duration {
    let seconds: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM clock_timestamp()-a.query_start)::float8
           FROM pg_locks l JOIN pg_stat_activity a USING(pid)
          WHERE l.locktype='advisory' AND (l.classid::bigint<<32|l.objid::bigint)=$1
            AND a.datname=current_database()",
    )
    .bind(PRIMARY_LOCK)
    .fetch_one(pool)
    .await
    .unwrap();
    Duration::from_secs_f64(seconds)
}

/// A due ticket whose receipt match sleeps for a second at every 1,500th receipt: at most four
/// times in a page of 5,000, below the statement timeout, and about 40 s for the whole store.
async fn seed(pool: &PgPool) {
    migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    initialize(pool, IDENTITY, InitialMode::Writable)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("held_maintenance_tests.sql"))
        .execute(pool)
        .await
        .unwrap();
}

fn settings(pool: &PgPool) -> Settings {
    let folder = std::env::temp_dir().join(format!("held-maintenance-{}", Uuid::new_v4()));
    std::fs::create_dir(&folder).unwrap();
    let secret = |name: &str, value: &str| {
        let path = folder.join(name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(value.as_bytes())
            .unwrap();
        path
    };
    let options = pool.connect_options();
    let url = format!(
        "postgresql://postgres:fixture@127.0.0.1:{}/{}",
        options.get_port(),
        options.get_database().unwrap()
    );
    let key = |letter: &str| letter.repeat(42) + "A";
    serde_json::from_value(serde_json::json!({
        "database_url_file": secret("database-url", &url),
        "s3_endpoint": "http://objects.invalid:9000",
        "server_id": IDENTITY.server_id,
        "store_incarnation": IDENTITY.incarnation,
        "identity_key_file": secret("identity-key", &key("a")),
        "admission_key_file": secret("admission-key", &key("b")),
        "cursor_key_file": secret("cursor-key", &key("c")),
    }))
    .unwrap()
}
