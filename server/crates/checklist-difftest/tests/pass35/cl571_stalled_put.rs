//! Pass 35 CL-571 integration tests: stalled PUT completion recovery and
//! upload reconciliation classification (in_flight, pending_publication,
//! failed_transfer, expired, changed_bytes, access_revoked).

use crate::harness::{Digest, Mcp, OTHER_PROJECT, PROJECT, Pass35Env, TASK_A1, TASK_B1, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) async fn run(env: &Pass35Env) {
    let mut mcp_a = env.mcp(&env.worker_a);
    verify_stalled_put_reconciles_and_publishes_once(env, &mut mcp_a).await;
    verify_unadmitted_command_does_not_stamp(env).await;
    verify_reissued_grant_after_failed_admission_is_in_flight(env).await;
    verify_pending_publication_and_expired(env, &mut mcp_a).await;
    verify_in_flight_and_failed_transfer(env, &mut mcp_a).await;
    verify_changed_bytes(env, &mut mcp_a).await;
    verify_revoked_access(env, &mut mcp_a).await;
    assert_zero_spurious_publications(&env.fixture.pool).await;
}

async fn verify_stalled_put_reconciles_and_publishes_once(env: &Pass35Env, mcp_a: &mut Mcp) {
    let payload = b"cl571-valid-stalled-put-payload";
    let staged = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "recovered.bin", payload)
        .await;
    env.put_staged(&staged.transfer, payload).await;
    env.await_transfer_done(staged.upload_id).await;

    clear_completion_stamp(&env.fixture.pool, staged.upload_id).await;

    let added = env
        .call_ok(
            mcp_a,
            "attachment_add",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "staged_upload": staged.upload_id,
                "name": "recovered.bin",
                "mode": "managed",
                "expected_sha256": staged.sha,
            }),
        )
        .await;
    assert_eq!(added["command_outcome"], "succeeded", "{added}");
    assert_eq!(added["data"]["sha256"], staged.sha, "{added}");

    let (att_count, stamped): (i64, bool) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.attachments WHERE project_id=$1 AND task_id=$2),
            EXISTS(SELECT 1 FROM checklist.transfer_admissions a
                   JOIN checklist.transfer_grants g ON g.id=a.grant_id
                   WHERE g.upload_id=$3 AND a.finished_at IS NOT NULL)",
    )
    .bind(PROJECT)
    .bind(TASK_A1)
    .bind(staged.upload_id)
    .fetch_one(&env.fixture.pool)
    .await
    .expect("stalled recovery verify");
    assert_eq!(att_count, 1, "must publish exactly 1 attachment");
    assert!(stamped, "transfer_admissions.finished_at must be stamped");
}

async fn verify_unadmitted_command_does_not_stamp(env: &Pass35Env) {
    let payload = b"cl571-unadmitted-put";
    let staged = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "unadmitted.bin", payload)
        .await;
    env.put_staged(&staged.transfer, payload).await;
    env.await_transfer_done(staged.upload_id).await;
    clear_completion_stamp(&env.fixture.pool, staged.upload_id).await;

    let fake_cmd = Uuid::new_v4().to_string();
    let body = add_args(PROJECT, TASK_A1, staged.upload_id, "unadmitted.bin", &staged.sha);
    let (status, _, resp) = env
        .http_command(&env.worker_a, "attachment_add", &body, (&fake_cmd, None))
        .await;
    assert_eq!(status.as_u16(), 409, "{resp}");
    assert_eq!(resp["error"]["code"], "COMMAND_ADMISSION_REQUIRED", "{resp}");

    let unstamped: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
         JOIN checklist.transfer_grants g ON g.id=a.grant_id
         WHERE g.upload_id=$1 AND a.finished_at IS NULL)",
    )
    .bind(staged.upload_id)
    .fetch_one(&env.fixture.pool)
    .await
    .expect("check unstamped admission");
    assert!(unstamped, "unadmitted command must not stamp transfer_admissions.finished_at");
    close_upload_admissions(&env.fixture.pool, staged.upload_id).await;
}

async fn verify_reissued_grant_after_failed_admission_is_in_flight(env: &Pass35Env) {
    let staged = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "reissued.bin", b"cl571-reissued-put")
        .await;
    insert_unfinished_admission(&env.fixture.pool, staged.upload_id, false).await;
    close_upload_admissions(&env.fixture.pool, staged.upload_id).await;
    sqlx::query(
        "INSERT INTO checklist.transfer_grants(
             id, object_id, method, source_scope, generation, locator, expected_bytes,
             range_from, range_to, hold_id, upload_id, created_at, expires_at, issuer_id, issuer_generation
         )
         SELECT $1, object_id, method, source_scope, generation, locator, expected_bytes,
                range_from, range_to, hold_id, upload_id, clock_timestamp(),
                clock_timestamp() + interval '4 minutes', issuer_id, issuer_generation
         FROM checklist.transfer_grants WHERE upload_id=$2 AND method='PUT' LIMIT 1",
    )
    .bind(Uuid::new_v4())
    .bind(staged.upload_id)
    .execute(&env.fixture.pool)
    .await
    .expect("insert active reissued PUT grant");

    let adm = env.mint_admission(&env.worker_a).await;
    let cmd_id = adm.command_id.to_string();
    let body = add_args(PROJECT, TASK_A1, staged.upload_id, "reissued.bin", &staged.sha);
    let (status, _, resp) = env
        .http_command(&env.worker_a, "attachment_add", &body, (&cmd_id, Some(adm.proof())))
        .await;
    assert_eq!(status.as_u16(), 409, "{resp}");
    assert_eq!(resp["error"]["code"], "OBJECT_TRANSFER_IN_FLIGHT", "{resp}");
    assert_upload_reconcile(&resp, "in_flight", true);
}

async fn verify_in_flight_and_failed_transfer(env: &Pass35Env, mcp_a: &mut Mcp) {
    let inflight = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "inflight.bin", b"cl571-inflight")
        .await;
    insert_unfinished_admission(&env.fixture.pool, inflight.upload_id, true).await;
    let err_inf = env
        .call_err(mcp_a, "attachment_add", add_args(PROJECT, TASK_A1, inflight.upload_id, "inflight.bin", &inflight.sha))
        .await;
    assert_eq!(err_inf["error"]["code"], "OBJECT_TRANSFER_IN_FLIGHT", "{err_inf}");
    assert_upload_reconcile(&err_inf, "in_flight", true);
    assert!(
        err_inf["error"]["details"]["reconciliation"]["next_read"].is_object(),
        "in_flight must provide reconciliation.next_read: {err_inf}"
    );
    close_upload_admissions(&env.fixture.pool, inflight.upload_id).await;

    let failed = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "failed.bin", b"cl571-failed")
        .await;
    insert_unfinished_admission(&env.fixture.pool, failed.upload_id, false).await;
    let err_fail = env
        .call_err(mcp_a, "attachment_add", add_args(PROJECT, TASK_A1, failed.upload_id, "failed.bin", &failed.sha))
        .await;
    assert_eq!(err_fail["error"]["code"], "OBJECT_UNAVAILABLE", "{err_fail}");
    assert_upload_reconcile(&err_fail, "failed_transfer", false);
    close_upload_admissions(&env.fixture.pool, failed.upload_id).await;
}

async fn verify_pending_publication_and_expired(env: &Pass35Env, mcp_a: &mut Mcp) {
    let bytes_p = b"cl571-pending-pub";
    let pending = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "pending.bin", bytes_p)
        .await;
    env.put_staged(&pending.transfer, bytes_p).await;
    env.await_transfer_done(pending.upload_id).await;
    sqlx::query("UPDATE checklist.uploads SET state='copy_dispatched' WHERE id=$1")
        .bind(pending.upload_id)
        .execute(&env.fixture.pool)
        .await
        .expect("mark copy_dispatched");
    let err_pend = env
        .call_err(mcp_a, "attachment_add", add_args(PROJECT, TASK_A1, pending.upload_id, "pending.bin", &pending.sha))
        .await;
    assert_upload_reconcile(&err_pend, "pending_publication", true);

    let bytes_e = b"cl571-expired";
    let expired = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "expired.bin", bytes_e)
        .await;
    env.put_staged(&expired.transfer, bytes_e).await;
    env.await_transfer_done(expired.upload_id).await;
    sqlx::query("UPDATE checklist.uploads SET expires_at=clock_timestamp()-interval '1 minute' WHERE id=$1")
        .bind(expired.upload_id)
        .execute(&env.fixture.pool)
        .await
        .expect("expire upload");
    let err_exp = env
        .call_err(mcp_a, "attachment_add", add_args(PROJECT, TASK_A1, expired.upload_id, "expired.bin", &expired.sha))
        .await;
    assert_eq!(err_exp["error"]["code"], "OBJECT_UNAVAILABLE", "{err_exp}");
    assert_upload_reconcile(&err_exp, "expired", false);
}

async fn verify_changed_bytes(env: &Pass35Env, mcp_a: &mut Mcp) {
    let orig = b"cl571-original-bytes";
    let changed = env
        .reserve_upload(&env.worker_a, PROJECT, TASK_A1, "changed.bin", orig)
        .await;
    env.put_staged(&changed.transfer, orig).await;
    env.await_transfer_done(changed.upload_id).await;
    let mismatch = Digest::hash(b"cl571-corrupted-bytes");
    sqlx::query("UPDATE checklist.objects SET sha256=$2 WHERE id=$1")
        .bind(changed.object_id)
        .bind(mismatch.as_bytes())
        .execute(&env.fixture.pool)
        .await
        .expect("corrupt expected digest");
    clear_completion_stamp(&env.fixture.pool, changed.upload_id).await;
    let err_chg = env
        .call_err(
            mcp_a,
            "attachment_add",
            add_args(PROJECT, TASK_A1, changed.upload_id, "changed.bin", &mismatch.to_string()),
        )
        .await;
    assert_eq!(err_chg["error"]["code"], "SOURCE_CHANGED", "{err_chg}");
    assert_upload_reconcile(&err_chg, "changed_bytes", false);
    close_upload_admissions(&env.fixture.pool, changed.upload_id).await;
}

async fn verify_revoked_access(env: &Pass35Env, mcp_a: &mut Mcp) {
    let rev_bytes = b"cl571-revoked-access";
    let revoked = env
        .reserve_upload(&env.worker_a, OTHER_PROJECT, TASK_B1, "revoked.bin", rev_bytes)
        .await;
    env.put_staged(&revoked.transfer, rev_bytes).await;
    env.await_transfer_done(revoked.upload_id).await;
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .expect("revoke secondary project grant");
    let err_rev = env
        .call_err(
            mcp_a,
            "attachment_add",
            add_args(OTHER_PROJECT, TASK_B1, revoked.upload_id, "revoked.bin", &revoked.sha),
        )
        .await;
    assert_eq!(err_rev["error"]["code"], "FORBIDDEN", "{err_rev}");
    assert_upload_reconcile(&err_rev, "access_revoked", false);
}

async fn close_upload_admissions(pool: &PgPool, upload_id: Uuid) {
    sqlx::query(
        "WITH ended AS (SELECT clock_timestamp() AS at)
         UPDATE checklist.transfer_admissions
         SET edge_ended_at=ended.at, proxy_ended_at=ended.at, finished_at=ended.at
         FROM ended
         WHERE finished_at IS NULL
           AND grant_id IN (SELECT id FROM checklist.transfer_grants WHERE upload_id=$1)",
    )
    .bind(upload_id)
    .execute(pool)
    .await
    .expect("close synthetic upload admission");
}

async fn clear_completion_stamp(pool: &PgPool, upload_id: Uuid) {
    sqlx::query(
        "UPDATE checklist.transfer_admissions
         SET finished_at=NULL, edge_ended_at=NULL, proxy_ended_at=NULL,
             deadline=clock_timestamp()+interval '5 minutes'
         WHERE grant_id IN (SELECT id FROM checklist.transfer_grants WHERE upload_id=$1)",
    )
    .bind(upload_id)
    .execute(pool)
    .await
    .expect("clear completion stamp");
}

async fn insert_unfinished_admission(pool: &PgPool, upload_id: Uuid, active_deadline: bool) {
    let grant_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM checklist.transfer_grants WHERE upload_id=$1 AND method='PUT' LIMIT 1",
    )
    .bind(upload_id)
    .fetch_one(pool)
    .await
    .expect("grant id");
    let sql = if active_deadline {
        "INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
         VALUES($1,$2,clock_timestamp(),clock_timestamp()+interval '5 minutes')"
    } else {
        "INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
         VALUES($1,$2,clock_timestamp()-interval '10 minutes',clock_timestamp()-interval '1 minute')"
    };
    sqlx::query(sql)
        .bind(Uuid::new_v4())
        .bind(grant_id)
        .execute(pool)
        .await
        .expect("insert transfer admission");
}

fn add_args(project: &str, task: &str, upload: Uuid, name: &str, sha: &str) -> Value {
    json!({
        "project_id": project,
        "task_id": task,
        "staged_upload": upload,
        "name": name,
        "mode": "managed",
        "expected_sha256": sha,
    })
}

fn assert_upload_reconcile(err: &Value, expected_state: &str, expected_retryable: bool) {
    let rec = &err["error"]["details"]["upload_reconciliation"];
    assert_eq!(rec["transfer_state"], expected_state, "{err}");
    assert_eq!(rec["retryable"], expected_retryable, "{err}");
    assert!(
        rec["next_step"].as_str().is_some_and(|s| !s.is_empty()),
        "missing next_step: {err}"
    );
}

async fn assert_zero_spurious_publications(pool: &PgPool) {
    let (a_count, b_count): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.attachments WHERE project_id=$1 AND task_id=$2),
            (SELECT count(*) FROM checklist.attachments WHERE project_id=$3 AND task_id=$4)",
    )
    .bind(PROJECT)
    .bind(TASK_A1)
    .bind(OTHER_PROJECT)
    .bind(TASK_B1)
    .fetch_one(pool)
    .await
    .expect("publication counts");
    assert_eq!((a_count, b_count), (1, 0), "refused uploads must publish 0 attachments");
}
