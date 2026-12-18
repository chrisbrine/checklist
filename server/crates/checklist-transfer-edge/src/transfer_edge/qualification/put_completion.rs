use super::{
    Authority, BucketNames, EXPORTS, Fixture, HOST, MANAGED, Signer, hash, head,
};
use crate::backend::{Locator, SignedTransfer, Transfer};
use crate::transfer_edge::{Error as EdgeError, Request as EdgeRequest};
use sqlx::PgPool;
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

struct PgEnv<'a> {
    url: &'a str,
    pool: &'a PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    project: &'a str,
    signer: &'a Signer,
}

pub(super) async fn check(fx: &Fixture) {
    let env = PgEnv {
        url: &fx.url,
        pool: &fx.pool,
        server_id: fx.server_id,
        incarnation: fx.incarnation,
        project: &fx.project,
        signer: &fx.signer,
    };
    check_env(&env).await;
}

async fn check_env(env: &PgEnv<'_>) {
    let issuer = seed_issuer(env).await;
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    install_retention_fence_trigger(env.pool).await;
    let authority = Authority::connect(env.url, env.server_id, env.incarnation, None).await.unwrap();

    let transient_id = exercise_contended_end(env, (&authority, &buckets, &issuer), b"transient-fence", true).await;
    assert_eq!(count_admissions(env.pool, transient_id, true).await, 0);
    assert_eq!(count_admissions(env.pool, transient_id, false).await, 1);
    println!("PUT completion retried past transient retention fence and stamped finished_at");

    let sustained_id = exercise_contended_end(env, (&authority, &buckets, &issuer), b"sustained-fence", false).await;
    assert_eq!(count_admissions(env.pool, sustained_id, true).await, 0);
    println!("PUT completion exited cleanly after retry budget and succeeded once contention cleared");
}

async fn install_retention_fence_trigger(pool: &PgPool) {
    sqlx::query(
        "CREATE TRIGGER retention_proof_lock BEFORE INSERT OR UPDATE OR DELETE
         ON checklist.transfer_admissions FOR EACH STATEMENT
         EXECUTE FUNCTION checklist.lock_epic_references()",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_issuer(env: &PgEnv<'_>) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
         VALUES($1,$1,'owner_device',1,clock_timestamp())",
    ).bind(&id).execute(env.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES($1,$2,1,'{}')",
    ).bind(env.project).bind(&id).execute(env.pool).await.unwrap();
    id
}

async fn seed_put_grant(env: &PgEnv<'_>, issuer: &str, payload: &[u8]) -> SignedTransfer {
    let (bytes, sha256) = (payload.len() as u64, hash(payload));
    let (object_id, upload_id, grant_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let obj_key = format!("projects/{}/shared/file/{object_id}/v1/fixture", env.project);
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
          bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,'file',1,1,$3,$4,'fixture',$5,$6,'reserved',clock_timestamp(),clock_timestamp())",
    ).bind(object_id).bind(env.project).bind(MANAGED).bind(&obj_key)
        .bind(bytes as i64).bind(sha256.as_slice()).execute(env.pool).await.unwrap();
    let locator = Locator::new(MANAGED, &format!("staging/{upload_id}/fixture")).unwrap();
    sqlx::query(
        "INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,state,revision)
         VALUES($1,$2,$3,1,$4,clock_timestamp()+interval '1 hour','reserved',1)",
    ).bind(upload_id).bind(object_id).bind(issuer).bind(locator.key()).execute(env.pool).await.unwrap();
    let expiry = Duration::from_secs(120);
    let signed = env.signer
        .sign(grant_id, 1, locator, Transfer::Put { bytes, sha256 }, expiry)
        .await.expect("fixture presigning");
    sqlx::query(
        "WITH time AS (SELECT clock_timestamp() AS now)
         INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,
          range_from,range_to,hold_id,upload_id,created_at,expires_at,issuer_id,issuer_generation)
         SELECT $1,$2,'PUT',$3,1,$4,$5,NULL,NULL,NULL,$6,now,now + make_interval(secs => $7),$8,1 FROM time",
    ).bind(grant_id).bind(object_id).bind(hash(b"fixture-scope").as_slice())
        .bind(serde_json::to_value(&signed.binding).unwrap()).bind(bytes as i64)
        .bind(upload_id).bind(expiry.as_secs_f64()).bind(issuer).execute(env.pool).await.unwrap();
    signed
}

async fn count_admissions(pool: &PgPool, grant: Uuid, live: bool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.transfer_admissions
         WHERE grant_id = $1 AND (NOT $2 OR (finished_at IS NULL AND deadline > clock_timestamp()))",
    ).bind(grant).bind(live).fetch_one(pool).await.unwrap()
}

async fn exercise_contended_end(
    env: &PgEnv<'_>,
    (authority, buckets, issuer): (&Authority, &BucketNames, &str),
    payload: &[u8],
    release_before_exhaustion: bool,
) -> Uuid {
    let grant = seed_put_grant(env, issuer, payload).await;
    let headers = format!("Content-Length: {}\r\n", payload.len());
    let req = EdgeRequest::parse(head(&grant, "PUT", &headers).as_bytes(), HOST).unwrap();
    let admission = authority.admit(&req, buckets).await.unwrap();
    assert_eq!(count_admissions(env.pool, req.id, true).await, 1);

    let mut fence_tx = env.pool.begin().await.unwrap();
    let holder_pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    ).fetch_one(&mut *fence_tx).await.unwrap();
    if release_before_exhaustion {
        run_transient_end(env.pool, authority, &admission, req.id, holder_pid, fence_tx).await;
    } else {
        run_sustained_end(env.pool, authority, &admission, req.id, holder_pid, fence_tx).await;
    }
    req.id
}

async fn run_transient_end(
    pool: &PgPool, authority: &Authority, admission: &crate::transfer_edge::db::Admission,
    grant_id: Uuid, holder_pid: i32, fence_tx: sqlx::Transaction<'_, sqlx::Postgres>,
) {
    let release = async {
        let first = await_blocked_end(pool, holder_pid, None).await;
        await_blocked_end(pool, holder_pid, Some(first)).await;
        assert_eq!(count_admissions(pool, grant_id, true).await, 1);
        fence_tx.commit().await.unwrap();
    };
    let (res, ()) = tokio::join!(authority.end(admission), release);
    assert!(res.is_ok(), "Authority::end should succeed after fence release: {res:?}");
}

async fn run_sustained_end(
    pool: &PgPool, authority: &Authority, admission: &crate::transfer_edge::db::Admission,
    grant_id: Uuid, holder_pid: i32, fence_tx: sqlx::Transaction<'_, sqlx::Postgres>,
) {
    let observe = async {
        let first = await_blocked_end(pool, holder_pid, None).await;
        await_blocked_end(pool, holder_pid, Some(first)).await;
    };
    let (res, ()) = tokio::join!(timeout(Duration::from_secs(6), authority.end(admission)), observe);
    assert!(matches!(res, Ok(Err(EdgeError::Unavailable))));
    assert_eq!(count_admissions(pool, grant_id, true).await, 1);
    fence_tx.rollback().await.unwrap();
    authority.end(admission).await.unwrap();
}

async fn await_blocked_end(pool: &PgPool, holder_pid: i32, since: Option<OffsetDateTime>) -> OffsetDateTime {
    timeout(Duration::from_secs(4), poll_blocked_end(pool, holder_pid, since))
        .await
        .expect("Authority::end must block on epic_reference_fence")
}

async fn poll_blocked_end(pool: &PgPool, holder_pid: i32, since: Option<OffsetDateTime>) -> OffsetDateTime {
    loop {
        let found: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT query_start FROM pg_stat_activity
             WHERE wait_event_type = 'Lock' AND pid <> $1
               AND query LIKE '%transfer_admissions%'
               AND $1 = ANY(pg_blocking_pids(pid))
               AND ($2::timestamptz IS NULL OR query_start > $2)",
        ).bind(holder_pid).bind(since).fetch_optional(pool).await.unwrap();
        if let Some(ts) = found { return ts; }
        sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(test)]
mod tests;
