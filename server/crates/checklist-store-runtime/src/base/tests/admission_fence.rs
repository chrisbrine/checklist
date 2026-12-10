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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19; measures full Primary admission"]
async fn primary_admission_latency() {
    let fixture = Fixture::ordinary().await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&fixture.url)
        .await
        .unwrap();
    let primary = Primary::for_verified_primary(pool, fixture.store.identity());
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
