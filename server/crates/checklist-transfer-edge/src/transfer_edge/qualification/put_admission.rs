use super::*;
use crate::transfer_edge::{Error, Request};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL fixture"]
async fn put_admission_survives_a_short_retention_lock() {
    let fx = Fixture::new().await;
    check(&fx).await;
}

pub(super) async fn check(fx: &Fixture) {
    // Match the production trigger installed by 030810_retention_records.sql.
    sqlx::query(
        "CREATE TRIGGER retention_proof_lock BEFORE INSERT OR UPDATE OR DELETE
         ON checklist.transfer_admissions FOR EACH STATEMENT
         EXECUTE FUNCTION checklist.lock_epic_references()",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    let authority = Authority::connect(&fx.url, fx.server_id, fx.incarnation, None)
        .await
        .unwrap();
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    let issuer = fx.issuer().await;
    let body = b"contended upload";
    let upload = fx.put(&issuer, body.len() as u64, hash(body)).await;
    let header = format!("Content-Length: {}\r\n", body.len());
    let head = head(&upload.grant, "PUT", &header);
    let request = Request::parse(head.as_bytes(), HOST).unwrap();

    let (blocker, pid) = hold_corpus(fx).await;
    let release = async {
        let first = waiting_insert(fx, pid, None).await;
        waiting_insert(fx, pid, Some(first)).await;
        assert_eq!(fx.admissions(Some(request.id), false).await, 0);
        blocker.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(authority.admit(&request, &buckets), release);
    let admission = result.unwrap();
    assert_eq!(fx.admissions(Some(request.id), false).await, 1);
    authority.end(&admission).await.unwrap();
    assert!(matches!(
        authority.admit(&request, &buckets).await,
        Err(Error::Forbidden)
    ));
    println!(
        "PUT admission released the timed-out insert, reauthorized, and committed exactly once"
    );
    refuse_while_blocked(fx, &authority, &buckets, &issuer).await;
}

async fn refuse_while_blocked(
    fx: &Fixture,
    authority: &Authority,
    buckets: &BucketNames,
    issuer: &str,
) {
    let upload = fx.put(issuer, 1, hash(b"x")).await;
    let head = head(&upload.grant, "PUT", "Content-Length: 1\r\n");
    let request = Request::parse(head.as_bytes(), HOST).unwrap();
    let (blocker, pid) = hold_corpus(fx).await;
    let observe = async {
        let first = waiting_insert(fx, pid, None).await;
        waiting_insert(fx, pid, Some(first)).await;
    };
    let admission =
        tokio::time::timeout(Duration::from_secs(4), authority.admit(&request, buckets));
    let (result, ()) = tokio::join!(admission, observe);
    assert!(matches!(result, Ok(Err(Error::Unavailable))));
    assert_eq!(fx.admissions(Some(request.id), false).await, 0);
    blocker.rollback().await.unwrap();
    println!("PUT admission refused sustained retention contention with zero committed admissions");
}

async fn hold_corpus(fx: &Fixture) -> (Transaction<'static, Postgres>, i32) {
    let mut blocker = fx.pool.begin().await.unwrap();
    let pid = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    )
    .fetch_one(&mut *blocker)
    .await
    .unwrap();
    (blocker, pid)
}

async fn waiting_insert(fx: &Fixture, pid: i32, after: Option<OffsetDateTime>) -> OffsetDateTime {
    tokio::time::timeout(Duration::from_secs(4), observe_insert_wait(fx, pid, after))
        .await
        .expect("PUT INSERT must wait on the retention fence")
}

async fn observe_insert_wait(
    fx: &Fixture,
    pid: i32,
    after: Option<OffsetDateTime>,
) -> OffsetDateTime {
    loop {
        let started = sqlx::query_scalar(
            "SELECT query_start FROM pg_stat_activity
                 WHERE query LIKE 'INSERT INTO checklist.transfer_admissions%'
                   AND $1 = ANY(pg_blocking_pids(pid))
                   AND ($2::timestamptz IS NULL OR query_start > $2)",
        )
        .bind(pid)
        .bind(after)
        .fetch_optional(&fx.pool)
        .await
        .unwrap();
        if let Some(started) = started {
            return started;
        }
        sleep(Duration::from_millis(20)).await;
    }
}
