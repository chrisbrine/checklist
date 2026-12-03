use super::*;
use crate::admission::OperationState;
use crate::base::Lane;
use crate::events::{WakeListener, finish_transaction};
use crate::queues::{FailureDisposition, Job, WorkerLane, enqueue_job};
use checklist_store_core::begin_exclusive;
use std::{error::Error as _, future::Future, time::Duration};
use time::OffsetDateTime;
use tokio::time::{Instant, sleep, timeout};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn competing_starts_and_a_lost_reply_yield_only_one_execution_permit() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), METHOD);
    let op = operation(store.submit(&request, &Policy, queue).await.unwrap());
    let worker = || WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let (first_worker, second_worker) = (worker(), worker());
    let (first, second) = tokio::join!(
        store.claim_jobs(&first_worker, 1),
        store.claim_jobs(&second_worker, 1)
    );
    let leases: Vec<_> = first.unwrap().into_iter().chain(second.unwrap()).collect();
    let [lease] = leases.as_slice() else {
        panic!("exactly one worker must claim the job");
    };

    let start = || store.start_operation(caller(1), PROJECT_SCOPE, op.id, lease, &Policy);
    let (first, second) = tokio::join!(start(), start());
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let (granted, refused) = if first.is_ok() {
        (first, second)
    } else {
        (second, first)
    };
    assert!(granted.is_ok());
    error(refused, "EFFECT_REQUIRES_RECONCILIATION");
    // Discard the granted reply and retry. Observation still reports Running.
    drop(granted);
    error(start().await, "EFFECT_REQUIRES_RECONCILIATION");
    assert_eq!(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy)
            .await
            .unwrap()
            .state,
        OperationState::Running
    );
}

async fn wait_for_blocked_backend(pool: &PgPool, blocking_pid: i32) {
    timeout(Duration::from_secs(2), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_stat_activity
                  WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocking_pid)
            .fetch_one(pool)
            .await
            .unwrap();
            if blocked {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("a worker must be waiting on the fixture lock");
}

async fn expire_while_waiting<T>(
    pool: &PgPool,
    job: Uuid,
    call: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let deadline: OffsetDateTime = sqlx::query_scalar(
        "UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() + interval '250 ms'
         WHERE id = $1 RETURNING lease_until",
    )
    .bind(job)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut blocker = pool.begin().await.unwrap();
    let blocking_pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.worker_jobs WHERE id = $1 FOR UPDATE",
    )
    .bind(job)
    .fetch_one(&mut *blocker)
    .await
    .unwrap();
    let release = async {
        wait_for_blocked_backend(pool, blocking_pid).await;
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        assert!(now < deadline, "the call must begin waiting before expiry");
        sqlx::query(
            "SELECT pg_sleep(GREATEST(0, EXTRACT(epoch FROM ($1::timestamptz - clock_timestamp()))))",
        )
        .bind(deadline)
        .execute(&mut *blocker)
        .await
        .unwrap();
        blocker.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(call, release);
    result
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn fail_job_refuses_a_lease_that_expires_while_its_row_is_locked() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (mut tx, _) = store.begin(Lane::Write).await.unwrap();
    let job = enqueue_job(
        &mut tx,
        &Job {
            kind: "fixture",
            dedupe_key: "expire-behind-lock",
            project_id: None,
            machine_id: None,
            target_id: "fixture",
            target_generation: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut leases = store
        .claim_jobs(
            &WorkerLane {
                kind: "fixture",
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap();
    let lease = leases.pop().unwrap();
    let failing = store.fail_job(&lease, "FIXTURE_FAILURE", FailureDisposition::Terminal);
    error(
        expire_while_waiting(&fixture.pool, job, failing).await,
        "LEASE_LOST",
    );
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT state, last_error_code FROM checklist.worker_jobs WHERE id = $1")
            .bind(job)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(row, ("leased".to_owned(), None));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn operation_start_refuses_a_lease_that_expires_while_its_row_is_locked() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let op = operation(
        store
            .submit(&command(&id, Some(&admit), METHOD), &Policy, queue)
            .await
            .unwrap(),
    );
    let lease = super::operations::lease(&fixture).await;
    let job: Uuid = sqlx::query_scalar(
        "SELECT id FROM checklist.worker_jobs WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(op.id.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let starting = store.start_operation(caller(1), PROJECT_SCOPE, op.id, &lease, &Policy);
    error(
        expire_while_waiting(&fixture.pool, job, starting).await,
        "LEASE_LOST",
    );
    assert_eq!(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy)
            .await
            .unwrap(),
        op
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn store_error_text_and_sources_redact_bound_values() {
    const BOUND: &str = "fixture-only-bound-value";

    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let failure = store
        .submit(&command(&id, Some(&admit), METHOD), &Policy, async |db| {
            sqlx::query("SELECT ($1::text)::integer")
                .bind(BOUND)
                .execute(db)
                .await?;
            unreachable!("the synthetic value is not an integer");
        })
        .await
        .expect_err("expected a database conversion error");
    assert_redacted(&failure, BOUND, "22P02");

    // A uniqueness error carries the bound key in its server detail. Exercise
    // the migration wrapper with a real PostgreSQL error carrying that detail.
    sqlx::query("CREATE TABLE public.fixture_unique (value text PRIMARY KEY)")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let insert = || {
        sqlx::query("INSERT INTO public.fixture_unique VALUES ($1)")
            .bind(BOUND)
            .execute(&fixture.pool)
    };
    insert().await.unwrap();
    let raw = insert().await.unwrap_err();
    let migration = Error::from(sqlx::migrate::MigrateError::ExecuteMigration(raw, 1));
    assert_redacted(&migration, BOUND, "23505");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn batch_in_default_partition_rolls_back_clock_reservations_and_wakes() {
    let fixture = Fixture::ordinary().await;
    let mut listener = WakeListener::connect(&fixture.url).await.unwrap();
    let (mut tx, _) = fixture.store.begin(Lane::Write).await.unwrap();
    let month: String =
        sqlx::query_scalar("SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY_MM')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    // Simulate a missing current partition for this transaction alone.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ALTER TABLE checklist.events DETACH PARTITION checklist.events_{month}"
    )))
    .execute(&mut *tx)
    .await
    .unwrap();
    let events = vec![event(
        Uuid::new_v4(),
        json!({"fixture": "missing partition"}),
    )];
    error(finish_transaction(tx, events, true).await, "STORE_FENCED");
    let persisted: (i64, i64, i64) = sqlx::query_as(
        "SELECT event_head, (SELECT COUNT(*) FROM checklist.event_ids),
                (SELECT COUNT(*) FROM checklist.events_default) FROM checklist.installation",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(persisted, (0, 0, 0));
    assert!(
        timeout(Duration::from_millis(100), listener.next())
            .await
            .is_err()
    );
}

fn assert_redacted(failure: &Error, bound: &str, state: &str) {
    assert_eq!(failure.to_string(), "STORE_UNAVAILABLE");
    assert!(!format!("{failure:?} {failure:#?}").contains(bound));
    assert!(failure.source().is_none());
    assert_eq!(failure.sqlstate(), Some(state));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn retryable_sqlstates_get_one_retry() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    for (sql, state) in [
        ("DO $$ BEGIN RAISE SQLSTATE '40001'; END $$", "40001"),
        ("DO $$ BEGIN RAISE SQLSTATE '40P01'; END $$", "40P01"),
    ] {
        let admit = store.mint_command(caller(1), &Policy).await.unwrap();
        let id = admit.command_id.to_string();
        let mut attempts = 0;
        let failure = store
            .submit(&command(&id, Some(&admit), METHOD), &Policy, async |db| {
                attempts += 1;
                sqlx::query(sql).execute(db).await?;
                unreachable!("the fixture always raises a database error");
            })
            .await
            .expect_err("the retry also fails");
        assert_eq!(failure.sqlstate(), Some(state));
        assert_eq!(attempts, 2);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn transaction_lanes_override_the_database_connection_default() {
    let fixture = Fixture::ordinary().await;
    let options: sqlx::postgres::PgConnectOptions = fixture.url.parse().unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options.options([("default_transaction_isolation", "serializable")]))
        .await
        .unwrap();
    let setting = || sqlx::query_scalar::<_, String>("SHOW transaction_isolation");
    assert_eq!(setting().fetch_one(&pool).await.unwrap(), "serializable");
    let store = Store::for_verified_primary(
        pool.clone(),
        fixture.store.identity(),
        AdmissionKey::new(&fresh_key()),
    );
    for (lane, expected) in [
        (Lane::Read, "read committed"),
        (Lane::Write, "read committed"),
        (Lane::Snapshot, "repeatable read"),
    ] {
        let (mut tx, _) = store.begin(lane).await.unwrap();
        assert_eq!(setting().fetch_one(&mut *tx).await.unwrap(), expected);
        tx.commit().await.unwrap();
    }
    let mut tx = begin_exclusive(&pool).await.unwrap();
    assert_eq!(
        setting().fetch_one(&mut *tx).await.unwrap(),
        "read committed"
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn full_event_batch_uses_one_statement_under_the_clock_lock() {
    let fixture = Fixture::ordinary().await;
    install_event_statement_tracking(&fixture).await;
    let mut blocker = fixture.pool.begin().await.unwrap();
    let blocking_pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM checklist.installation FOR UPDATE")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
    let ids: Vec<_> = (0..200).map(|_| Uuid::new_v4()).collect();
    let events = ids
        .iter()
        .enumerate()
        .map(|(index, id)| {
            event(
                *id,
                if index == 0 {
                    Value::Null
                } else {
                    json!(index)
                },
            )
        })
        .collect();
    let (tx, _) = fixture.store.begin(Lane::Write).await.unwrap();
    let writer = tokio::spawn(finish_transaction(tx, events, false));
    wait_for_blocked_backend(&fixture.pool, blocking_pid).await;
    let released = Instant::now();
    // 500 ms from releasing the competing lock through batch commit.
    timeout(Duration::from_millis(500), async {
        blocker.commit().await.unwrap();
        writer.await.unwrap().unwrap();
    })
    .await
    .expect("event batch commit exceeded 500 ms after clock release");
    let elapsed = released.elapsed();
    assert!(elapsed <= Duration::from_millis(500));
    eprintln!("200 events committed after clock release in {elapsed:?}");

    assert_single_event_statement(&fixture, ids).await;
}

async fn install_event_statement_tracking(fixture: &Fixture) {
    sqlx::raw_sql(
        "CREATE TABLE public.fixture_event_statements (table_name text, started_at timestamptz);
         CREATE FUNCTION public.fixture_record_event_statement() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN
             INSERT INTO public.fixture_event_statements VALUES (TG_TABLE_NAME, statement_timestamp());
             RETURN NULL;
         END $$;
         CREATE TRIGGER record_clock AFTER UPDATE ON checklist.installation
            FOR EACH STATEMENT EXECUTE FUNCTION public.fixture_record_event_statement();
         CREATE TRIGGER record_reservations AFTER INSERT ON checklist.event_ids
            FOR EACH STATEMENT EXECUTE FUNCTION public.fixture_record_event_statement();
         CREATE TRIGGER record_events AFTER INSERT ON checklist.events
            FOR EACH STATEMENT EXECUTE FUNCTION public.fixture_record_event_statement();",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn assert_single_event_statement(fixture: &Fixture, ids: Vec<Uuid>) {
    let calls: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE table_name = 'installation'),
                COUNT(*) FILTER (WHERE table_name = 'event_ids'),
                COUNT(*) FILTER (WHERE table_name = 'events'),
                COUNT(DISTINCT started_at)
         FROM public.fixture_event_statements",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(calls, (1, 1, 1, 1));
    let rows: Vec<(String, i64, Value)> = sqlx::query_as(
        "SELECT e.id::text, e.seq, e.payload::jsonb FROM checklist.events e
         JOIN checklist.event_ids r USING (id, seq, occurred_at) ORDER BY e.seq",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), ids.len());
    for (index, ((id, seq, payload), expected_id)) in rows.into_iter().zip(ids).enumerate() {
        assert_eq!(id, expected_id.to_string());
        assert_eq!(seq, index as i64 + 1);
        assert_eq!(
            payload,
            if index == 0 {
                Value::Null
            } else {
                json!(index)
            }
        );
    }
}
