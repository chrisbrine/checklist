use super::{Fixture, identity, regressions::wait_for_blocked_backend};
use checklist_store_core::{Error, Installation, Lane, Primary};
use sqlx::{PgConnection, PgPool, Postgres, Transaction, postgres::PgPoolOptions};
use tokio::time::Instant;

const SESSION_SETTINGS: [&str; 5] = [
    "serializable",
    "America/Los_Angeles",
    "SQL, DMY",
    "8s",
    "12s",
];

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn transaction_lanes_override_and_restore_connection_defaults() {
    let fixture = Fixture::ordinary().await;
    let options: sqlx::postgres::PgConnectOptions = fixture.url.parse().unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.options([
            ("default_transaction_isolation", "serializable"),
            ("lock_timeout", "8s"),
            ("statement_timeout", "12s"),
        ]))
        .await
        .unwrap();
    let primary = Primary::for_verified_primary(pool.clone(), fixture.store.identity());
    let mut connection = pool.acquire().await.unwrap();
    sqlx::raw_sql(
        "SET SESSION TIME ZONE 'America/Los_Angeles'; SET SESSION DateStyle = 'SQL, DMY';",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    let pid = assert_settings(&mut connection, SESSION_SETTINGS).await;
    drop(connection);
    for (lane, _, isolation) in primary_lanes() {
        check_lane_settings(&primary, &pool, lane, isolation, pid).await;
    }
}

async fn check_lane_settings(
    primary: &Primary,
    pool: &PgPool,
    lane: Option<Lane>,
    isolation: &str,
    pid: i32,
) {
    let (mut tx, _) = admit_primary(primary, lane).await.unwrap();
    let admitted = assert_settings(&mut tx, [isolation, "UTC", "ISO, YMD", "1500ms", "5s"]).await;
    assert_eq!(admitted, pid);
    if matches!(lane, Some(Lane::Read | Lane::Snapshot)) {
        tx.commit().await.unwrap();
    } else {
        tx.rollback().await.unwrap();
    }
    let mut connection = pool.acquire().await.unwrap();
    let reset = assert_settings(&mut connection, SESSION_SETTINGS).await;
    assert_eq!(reset, pid);
}

async fn assert_settings(db: &mut PgConnection, expected: [&str; 5]) -> i32 {
    let (pid, settings): (i32, Vec<String>) = sqlx::query_as(
        "SELECT pg_backend_pid(), ARRAY[current_setting('transaction_isolation'),
                current_setting('TimeZone'), current_setting('DateStyle'),
                current_setting('lock_timeout'), current_setting('statement_timeout')]",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(settings, expected);
    pid
}

fn primary_lanes() -> [(Option<Lane>, &'static str, &'static str); 4] {
    [
        (Some(Lane::Read), "shared read", "read committed"),
        (Some(Lane::Write), "shared write", "read committed"),
        (Some(Lane::Snapshot), "snapshot", "repeatable read"),
        (None, "exclusive maintenance", "read committed"),
    ]
}

async fn admit_primary(
    primary: &Primary,
    lane: Option<Lane>,
) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
    match lane {
        Some(lane) => primary.begin(lane).await,
        None => primary.begin_maintenance(None).await,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn primary_admission_waits_before_checking_identity() {
    let fixture = Fixture::ordinary().await;
    let primary = Primary::for_verified_primary(fixture.pool.clone(), fixture.store.identity());
    let (mut reader, _) = primary.begin(Lane::Read).await.unwrap();
    let reader_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let (writer, _) = primary.begin(Lane::Write).await.unwrap();
    writer.rollback().await.unwrap();

    let stale = Primary::for_verified_primary(fixture.pool.clone(), identity());
    let started = Instant::now();
    let maintenance = tokio::spawn(async move { stale.begin_maintenance(None).await });
    wait_for_blocked_backend(&fixture.pool, reader_pid).await;
    reader.commit().await.unwrap();
    assert!(matches!(
        maintenance.await.unwrap(),
        Err(Error::ContinuityUnproved)
    ));
    eprintln!(
        "exclusive blocked then refused stale identity: {:?}",
        started.elapsed()
    );

    let (maintenance, _) = primary.begin_maintenance(None).await.unwrap();
    let started = Instant::now();
    let Err(error) = primary.begin(Lane::Snapshot).await else {
        panic!("an exclusive maintenance lock must block shared admission");
    };
    assert_eq!(error.sqlstate(), Some("55P03"));
    eprintln!("shared admission lock timeout: {:?}", started.elapsed());
    maintenance.rollback().await.unwrap();
    let (snapshot, _) = primary.begin(Lane::Snapshot).await.unwrap();
    snapshot.rollback().await.unwrap();
}

async fn single_conn_primary() -> (Fixture, sqlx::PgPool, Primary) {
    let fixture = Fixture::ordinary().await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&fixture.url)
        .await
        .unwrap();
    let primary = Primary::for_verified_primary(pool.clone(), fixture.store.identity());
    (fixture, pool, primary)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn begin_shared_now_enforces_fast_timeout_restores_lock_timeout_and_observes_fence_updates() {
    let (fixture, pool, primary) = single_conn_primary().await;
    let maint_primary = Primary::for_verified_primary(fixture.pool.clone(), fixture.store.identity());

    let (maint, before) = maint_primary.begin_maintenance(None).await.unwrap();
    let started = Instant::now();
    let err = primary
        .begin_with(Lane::Write, false)
        .await
        .err()
        .expect("begin_with(wait=false) must fail fast when maintenance holds fence");
    assert_eq!(err.sqlstate(), Some("55P03"));
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "expected fast 1ms lock_timeout, got {:?}",
        started.elapsed()
    );
    maint.rollback().await.unwrap();

    // Immediately reuse the single pooled connection after a failed begin_with.
    let (mut tx, _) = primary.begin_with(Lane::Write, false).await.unwrap();
    assert_settings(&mut tx, ["read committed", "UTC", "ISO, YMD", "1500ms", "5s"]).await;
    // Prove lock_timeout=1ms did not leak onto subsequent locks inside the tx.
    const SUB_LOCK: i64 = 0x434c_6940_0000_0001;
    let mut holder = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SUB_LOCK)
        .execute(&mut *holder)
        .await
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        holder.rollback().await.unwrap();
    });
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(SUB_LOCK).execute(&mut *tx).await.unwrap();
    release.await.unwrap();
    tx.rollback().await.unwrap();

    // Prove check_identity sees committed fence updates made by a blocking maintenance tx.
    let (mut maint, _) = maint_primary.begin_maintenance(None).await.unwrap();
    let maint_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *maint).await.unwrap();
    sqlx::query("UPDATE checklist.installation SET admission_mode='read_only', authority_epoch=authority_epoch+1 WHERE singleton")
        .execute(&mut *maint)
        .await
        .unwrap();
    let waiting = tokio::spawn(async move { primary.begin(Lane::Write).await });
    wait_for_blocked_backend(&fixture.pool, maint_pid).await;
    maint.commit().await.unwrap();
    assert!(matches!(waiting.await.unwrap(), Err(Error::Fenced)));
    let primary2 = Primary::for_verified_primary(pool, fixture.store.identity());
    let (read_tx, after) = primary2.begin(Lane::Read).await.unwrap();
    assert_eq!(after.authority_epoch, before.authority_epoch + 1);
    assert!(!after.writable);
    read_tx.rollback().await.unwrap();
}

async fn advisory_lock_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks \
         WHERE locktype = 'advisory' \
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn snapshot_lane_observes_post_lock_fence_and_incarnation_updates() {
    let (fixture, _pool, primary) = single_conn_primary().await;
    let maint_primary = Primary::for_verified_primary(fixture.pool.clone(), fixture.store.identity());
    let (mut maint, _) = maint_primary.begin_maintenance(None).await.unwrap();
    let maint_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *maint).await.unwrap();
    sqlx::query("UPDATE checklist.installation SET admission_mode='fenced', authority_epoch=authority_epoch+1 WHERE singleton")
        .execute(&mut *maint)
        .await
        .unwrap();
    let waiting = tokio::spawn(async move { primary.begin(Lane::Snapshot).await });
    wait_for_blocked_backend(&fixture.pool, maint_pid).await;
    maint.commit().await.unwrap();
    assert!(matches!(waiting.await.unwrap(), Err(Error::Fenced)));
    assert_eq!(advisory_lock_count(&fixture.pool).await, 0);

    let (fixture2, _pool2, primary2) = single_conn_primary().await;
    let maint2_primary = Primary::for_verified_primary(fixture2.pool.clone(), fixture2.store.identity());
    let (mut maint2, _) = maint2_primary.begin_maintenance(None).await.unwrap();
    let maint2_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *maint2).await.unwrap();
    sqlx::query("UPDATE checklist.installation SET incarnation=gen_random_uuid(), authority_epoch=authority_epoch+1 WHERE singleton")
        .execute(&mut *maint2)
        .await
        .unwrap();
    let waiting2 = tokio::spawn(async move {
        let result = primary2.begin(Lane::Snapshot).await;
        (result, primary2.is_blocked())
    });
    wait_for_blocked_backend(&fixture2.pool, maint2_pid).await;
    maint2.commit().await.unwrap();
    let (res2, blocked) = waiting2.await.unwrap();
    assert!(matches!(res2, Err(Error::ContinuityUnproved)));
    assert!(blocked);
    assert_eq!(advisory_lock_count(&fixture2.pool).await, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn snapshot_lane_now_and_cancellation_leave_zero_session_advisory_locks() {
    let (fixture, _pool, primary) = single_conn_primary().await;
    let maint_primary = Primary::for_verified_primary(fixture.pool.clone(), fixture.store.identity());

    let (maint, _) = maint_primary.begin_maintenance(None).await.unwrap();
    let started = Instant::now();
    let err = primary.begin_with(Lane::Snapshot, false).await.err().unwrap();
    assert_eq!(err.sqlstate(), Some("55P03"));
    assert!(started.elapsed() < std::time::Duration::from_millis(500));
    maint.rollback().await.unwrap();

    let (mut tx, _) = primary.begin_with(Lane::Snapshot, false).await.unwrap();
    assert_settings(&mut tx, ["repeatable read", "UTC", "ISO, YMD", "1500ms", "5s"]).await;
    assert_eq!(advisory_lock_count(&fixture.pool).await, 1);
    tx.rollback().await.unwrap();
    assert_eq!(advisory_lock_count(&fixture.pool).await, 0);

    let (mut maint, _) = maint_primary.begin_maintenance(None).await.unwrap();
    let maint_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *maint).await.unwrap();
    let waiter = tokio::spawn(async move { primary.begin(Lane::Snapshot).await });
    wait_for_blocked_backend(&fixture.pool, maint_pid).await;
    waiter.abort();
    let _ = waiter.await;
    maint.commit().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(advisory_lock_count(&fixture.pool).await, 0);
    let (check_maint, _) = maint_primary.begin_maintenance(None).await.unwrap();
    check_maint.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19; measures full Primary admission"]
async fn primary_admission_latency() {
    let (_fixture, _pool, primary) = single_conn_primary().await;
    for (lane, label, _) in primary_lanes() {
        measure_lane(&primary, lane, label).await;
    }
}

async fn measure_lane(primary: &Primary, lane: Option<Lane>, label: &str) {
    const WARMUP: usize = 25;
    const SAMPLES: usize = 300;
    for _ in 0..WARMUP {
        time_admission(primary, lane).await;
    }
    let mut times = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        times.push(time_admission(primary, lane).await);
    }
    times.sort_unstable();
    let p50 = times[SAMPLES / 2 - 1];
    let p95 = times[SAMPLES * 95 / 100 - 1];
    eprintln!("{label}: n={SAMPLES} p50={p50}us p95={p95}us");
}

async fn time_admission(primary: &Primary, lane: Option<Lane>) -> u128 {
    let started = Instant::now();
    let (tx, _) = admit_primary(primary, lane).await.unwrap();
    let elapsed = started.elapsed().as_micros();
    tx.rollback().await.unwrap();
    elapsed
}
