//! The full event batch takes the clock lock and writes every event in one statement.

use super::*;
use tokio::time::Instant;

/// The writer waits on the clock row inside the event statement itself. That statement, which
/// started before the clock was released, is the only one that touches the clock, the
/// reservations or the events. No wall-clock limit: host load cannot break it.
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
        .map(|(index, id)| event(*id, payload(index)))
        .collect();
    let (tx, _) = fixture.store.begin(Lane::Write).await.unwrap();
    let writer = tokio::spawn(finish_transaction(tx, events, false));
    let (writer_pid, waiting) = clock_waiter(&fixture.pool, blocking_pid).await;
    assert!(
        waiting.contains("UPDATE checklist.installation")
            && waiting.contains("INSERT INTO checklist.event_ids"),
        "the writer must wait on the clock inside the event statement: {waiting}"
    );
    let released_at: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let released = Instant::now();
    blocker.commit().await.unwrap();
    writer.await.unwrap().unwrap();
    eprintln!(
        "200 events committed {:?} after clock release",
        released.elapsed()
    );

    assert_single_event_statement(&fixture, ids, (writer_pid, released_at)).await;
}

/// The backend that waits on `blocking_pid`, and the statement it waits in. The bound only
/// stops a hung run; the assertions never depend on time.
async fn clock_waiter(pool: &PgPool, blocking_pid: i32) -> (i32, String) {
    let hung = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(waiter) = blocked_by(pool, blocking_pid).await {
            return waiter;
        }
        assert!(
            Instant::now() < hung,
            "the event writer must wait on the clock row"
        );
        sleep(Duration::from_millis(2)).await;
    }
}

async fn blocked_by(pool: &PgPool, blocking_pid: i32) -> Option<(i32, String)> {
    sqlx::query_as(
        "SELECT pid, query FROM pg_stat_activity
          WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))",
    )
    .bind(blocking_pid)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// The first event has no payload; the others carry their index.
fn payload(index: usize) -> Value {
    if index == 0 {
        Value::Null
    } else {
        json!(index)
    }
}

async fn install_event_statement_tracking(fixture: &Fixture) {
    sqlx::raw_sql(
        "CREATE TABLE public.fixture_event_statements
             (table_name text, started_at timestamptz, backend integer);
         CREATE FUNCTION public.fixture_record_event_statement() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN
             INSERT INTO public.fixture_event_statements
                 VALUES (TG_TABLE_NAME, statement_timestamp(), pg_backend_pid());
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

/// One clock update, one reservation insert and one event insert, all in the writer's single
/// statement, which started while the clock was still held by the blocker.
async fn assert_single_event_statement(
    fixture: &Fixture,
    ids: Vec<Uuid>,
    (writer_pid, released_at): (i32, OffsetDateTime),
) {
    let calls: (i64, i64, i64, i64, bool, bool) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE table_name = 'installation'),
                COUNT(*) FILTER (WHERE table_name = 'event_ids'),
                COUNT(*) FILTER (WHERE table_name = 'events'),
                COUNT(DISTINCT started_at),
                COALESCE(bool_and(backend = $1), false),
                COALESCE(bool_and(started_at < $2), false)
         FROM public.fixture_event_statements",
    )
    .bind(writer_pid)
    .bind(released_at)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(calls, (1, 1, 1, 1, true, true));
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
        assert_eq!(payload, self::payload(index));
    }
}
