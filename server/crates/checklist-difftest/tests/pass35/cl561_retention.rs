//! Pass 35 CL-561 integration tests: retention fence scoping, concurrent writes,
//! lock-timeout delay, rolled-back sweeps, and protected record preservation.

use crate::harness::{EPIC_PRIMARY, OTHER_PROJECT, PROJECT, Pass35Env, TASK_B1, json};
use checklist_client::commands::Admission;
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records::{lifecycle, lock_plan_inputs, save_closed_policy};
use checklist_store_runtime::retention_records as retention_store;
use reqwest::StatusCode;
use sqlx::PgPool;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;

const DONE_ONLY_TASK: &str = "cl561-done-only";
const DONE_CONC_TASK: &str = "cl561-done-conc";
const PURGE_CONC_TASK: &str = "cl561-purge-conc";
const DELAYED_TASK: &str = "cl561-delayed-done";
const LIVE_CLAIM_TASK: &str = "cl561-live-claim";
const LIVE_MSG_TASK: &str = "cl561-live-msg";

struct ProtectedIds {
    command_id: String,
    upload_id: Uuid,
    grant_id: Uuid,
    intent_id: Uuid,
}

struct FenceStats {
    store_max: Duration,
    project_max: Duration,
    corpus_max: Duration,
}

pub(crate) async fn run(env: &Pass35Env) {
    let protected = seed_retention_fixture(env).await;
    measure_done_evidence_never_fences_store(env).await;
    measure_concurrent_turns_and_mcp_traffic(env).await;
    verify_delay_rollback_and_completion(env, &protected).await;
}

async fn seed_retention_fixture(env: &Pass35Env) -> ProtectedIds {
    let pool = &env.fixture.pool;
    let mut tx = pool.begin().await.expect("policy tx");
    let policy = ClosedPolicy {
        closed_days: 3,
        closed_purge_enabled: true,
        done_evidence_enabled: true,
    };
    save_closed_policy(&mut tx, PROJECT, policy)
        .await
        .expect("save closed policy");
    tx.commit().await.expect("commit policy");

    seed_closed_ticket(pool, DONE_ONLY_TASK, "P35A-101", "done", 0).await;
    seed_closed_ticket(pool, DONE_CONC_TASK, "P35A-102", "done", 0).await;
    seed_closed_ticket(pool, PURGE_CONC_TASK, "P35A-103", "canceled", 10).await;
    seed_closed_ticket(pool, DELAYED_TASK, "P35A-104", "done", 0).await;
    for (task, att) in [
        (DONE_ONLY_TASK, "cl561-att-only"),
        (DONE_CONC_TASK, "cl561-att-conc"),
        (PURGE_CONC_TASK, "cl561-att-purge"),
        (DELAYED_TASK, "cl561-att-delayed"),
    ] {
        seed_managed_attachment(pool, task, att).await;
    }
    let acc = json!({"acceptance": ["Retention safety"], "acceptance_revision": 1});
    env.seed_task(PROJECT, LIVE_CLAIM_TASK, "P35A-105", "queued", acc.clone()).await;
    env.seed_task(PROJECT, LIVE_MSG_TASK, "P35A-106", "queued", acc).await;
    seed_storage_noise(pool).await;
    seed_protected_records(env).await
}

async fn seed_closed_ticket(pool: &PgPool, id: &str, key: &str, status: &str, age_days: i32) {
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,
          created_at,updated_at,closed_at,close_activity_at,details)
         VALUES($1,$2,$3,1,$4,$5,'Closed retention task','CL-561','work','normal','ready',
                clock_timestamp()-make_interval(days=>$6+1),
                clock_timestamp()-make_interval(days=>$6),
                clock_timestamp()-make_interval(days=>$6),
                clock_timestamp()-make_interval(days=>$6),'{}'::jsonb)",
    )
    .bind(PROJECT).bind(id).bind(key).bind(EPIC_PRIMARY).bind(status).bind(age_days)
    .execute(pool).await.expect("closed ticket");
}

async fn seed_managed_attachment(pool: &PgPool, task: &str, att_id: &str) -> Uuid {
    let obj_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.objects
         (id,object_series_id,project_id,ticket_id,kind,revision,object_version,
          bucket,object_key,bucket_role,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,$3,'attachment',1,1,'effort-managed','p35/'||$4,'managed',
                $4||'.bin',12,sha256('cl561-bytes'::bytea),'available',
                clock_timestamp()-interval '10 days',clock_timestamp()-interval '10 days')",
    )
    .bind(obj_id).bind(PROJECT).bind(task).bind(att_id)
    .execute(pool).await.expect("object row");
    sqlx::query(
        "INSERT INTO checklist.attachments
         (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at)
         VALUES($1,$2,1,$3,$2,$2||'.bin','managed','available',
                sha256('cl561-bytes'::bytea),12,clock_timestamp()-interval '10 days')",
    )
    .bind(PROJECT).bind(att_id).bind(task)
    .execute(pool).await.expect("attachment row");
    sqlx::query(
        "INSERT INTO checklist.object_references
         (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
         VALUES($1,'attachment',$2,'original',$3,$4,true,clock_timestamp()-interval '10 days')",
    )
    .bind(obj_id).bind(att_id).bind(PROJECT).bind(task)
    .execute(pool).await.expect("object ref");
    obj_id
}

async fn seed_storage_noise(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details,summary)
         SELECT 'p35-noise-'||n,$1,1,'archive_cleanup','completed',
                jsonb_build_object('seq',n),'{}'::jsonb
         FROM generate_series(1,120) n",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .expect("storage noise");
}

async fn seed_protected_records(env: &Pass35Env) -> ProtectedIds {
    let pool = &env.fixture.pool;
    let command_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.commands
         (principal,command_id,project_id,method,legacy_digest,state,semantic_committed,
          protected_refcount,result,terminal_at,replay_until)
         VALUES($1,$2,$3,'task_edit','cl561-protected','succeeded',true,1,
                '{\"ok\":true}'::jsonb,clock_timestamp(),clock_timestamp()+interval '30 days')",
    )
    .bind(&env.worker_a.issuer_id).bind(&command_id).bind(PROJECT)
    .execute(pool).await.expect("protected command");

    let staged = env
        .reserve_upload(&env.worker_a, PROJECT, LIVE_MSG_TASK, "live.bin", b"cl561-live-upload")
        .await;
    let grant_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM checklist.transfer_grants WHERE upload_id=$1 LIMIT 1",
    )
    .bind(staged.upload_id)
    .fetch_one(pool)
    .await
    .expect("transfer grant id");

    let intent_obj = seed_managed_attachment(pool, LIVE_MSG_TASK, "cl561-intent-att").await;
    let intent_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
         (id,object_id,live_revision,live_locator,trash_locator,state,admitted_at)
         VALUES($1,$2,1,'{}','{}','admitted',clock_timestamp())",
    )
    .bind(intent_id).bind(intent_obj)
    .execute(pool).await.expect("removal intent");

    ProtectedIds {
        command_id,
        upload_id: staged.upload_id,
        grant_id,
        intent_id,
    }
}

async fn measure_done_evidence_never_fences_store(env: &Pass35Env) {
    let done = AtomicBool::new(false);
    let (res, stats) = tokio::join!(
        async {
            let out = retention_store::closed_turn(&env.fixture.store, PROJECT, DONE_ONLY_TASK).await;
            done.store(true, Ordering::SeqCst);
            out
        },
        sample_fences(&env.fixture.pool, &done),
    );
    let body = res.expect("done_evidence turn");
    assert_eq!(body["cause"], "done_evidence", "{body}");
    eprintln!(
        "CL-561 done_evidence fence holds: store_removal_fence={:?} project_removal_fences={:?} epic_reference_fence={:?}",
        stats.store_max, stats.project_max, stats.corpus_max
    );
    assert_eq!(stats.store_max, Duration::ZERO, "done_evidence must not block store_removal_fence");
}

async fn measure_concurrent_turns_and_mcp_traffic(env: &Pass35Env) {
    let done = AtomicBool::new(false);
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    let claim_adm = env.mint_admission(&env.worker_a).await;
    let (turns, traffic, stats) = tokio::join!(
        async {
            let r_done = retention_store::closed_turn(&env.fixture.store, PROJECT, DONE_CONC_TASK).await;
            let r_purge = retention_store::closed_turn(&env.fixture.store, PROJECT, PURGE_CONC_TASK).await;
            done.store(true, Ordering::SeqCst);
            (r_done, r_purge)
        },
        run_mcp_writes_and_other_read(env, &mut mcp_a, &mut mcp_b, &claim_adm),
        sample_fences(&env.fixture.pool, &done),
    );
    let done_val = turns.0.expect("concurrent done_evidence");
    let purge_val = turns.1.expect("concurrent purge");
    assert_eq!(done_val["cause"], "done_evidence", "{done_val}");
    assert_eq!(purge_val["task"]["purged"], true, "{purge_val}");
    assert_concurrent_bounds(&stats, traffic);
}

fn assert_concurrent_bounds(stats: &FenceStats, (t_claim, t_cp, t_msg, t_read): (Duration, Duration, Duration, Duration)) {
    eprintln!(
        "CL-561 concurrent timings: store_fence={:?} project_fence={:?} corpus_fence={:?} claim={:?} checkpoint={:?} message={:?} other_read={:?}",
        stats.store_max, stats.project_max, stats.corpus_max, t_claim, t_cp, t_msg, t_read
    );
    assert!(stats.project_max < Duration::from_millis(1500), "project_fence held too long: {:?}", stats.project_max);
    assert!(stats.corpus_max < Duration::from_millis(1500), "corpus_fence held too long: {:?}", stats.corpus_max);
    for (label, dur) in [
        ("work_claim", t_claim), ("work_checkpoint", t_cp),
        ("message_send", t_msg), ("other_project_read", t_read),
    ] {
        assert!(dur < Duration::from_millis(3000), "{label} exceeded 3000ms: {dur:?}");
    }
}

async fn timed_work_claim(env: &Pass35Env, claim_adm: &Admission) -> (Duration, String, String) {
    let cmd_id = claim_adm.command_id.to_string();
    let body = json!({
        "project_id": PROJECT, "task_id": LIVE_CLAIM_TASK,
        "phase": "implementation", "expected_revision": 1
    });
    let t0 = Instant::now();
    let (status, _, reply) = env
        .http_command(&env.worker_a, "work_claim", &body, (&cmd_id, Some(claim_adm.proof())))
        .await;
    let t_claim = t0.elapsed();
    assert_eq!(status, StatusCode::OK, "work_claim failed (possible 55P03): {reply}");
    let attempt_id = reply["data"]["id"].as_str().expect("attempt id").to_owned();
    let claim_token = reply["data"]["claim_token"].as_str().expect("claim token").to_owned();
    (t_claim, attempt_id, claim_token)
}

async fn run_mcp_writes_and_other_read(
    env: &Pass35Env,
    mcp_a: &mut crate::harness::Mcp,
    mcp_b: &mut crate::harness::Mcp,
    claim_adm: &Admission,
) -> (Duration, Duration, Duration, Duration) {
    let (t_claim, attempt_id, claim_token) = timed_work_claim(env, claim_adm).await;

    let t1 = Instant::now();
    env.call_ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": claim_token,
        "expected_revision": 1, "progress": "Concurrent checkpoint under retention"
    })).await;
    let t_cp = t1.elapsed();

    let t2 = Instant::now();
    env.call_ok(mcp_a, "message_send", json!({"project_id": PROJECT, "task_id": LIVE_MSG_TASK, "body": "Concurrent note"})).await;
    let t_msg = t2.elapsed();

    let t3 = Instant::now();
    let list = env.call_ok(mcp_b, "task_list", json!({"project_id": OTHER_PROJECT})).await;
    let got = env.call_ok(mcp_b, "task_get", json!({"project_id": OTHER_PROJECT, "task_id": TASK_B1})).await;
    assert!(list["tasks"].is_array());
    assert_eq!(got["id"], TASK_B1);
    (t_claim, t_cp, t_msg, t3.elapsed())
}

async fn verify_delay_rollback_and_completion(env: &Pass35Env, protected: &ProtectedIds) {
    let pool = &env.fixture.pool;
    let mut blocker = pool.begin().await.expect("blocker tx");
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE")
        .bind(PROJECT)
        .execute(&mut *blocker)
        .await
        .expect("hold project removal fence");

    let err = retention_store::closed_turn(&env.fixture.store, PROJECT, DELAYED_TASK)
        .await
        .expect_err("held project_removal_fences must trigger 55P03");
    assert_eq!(err.sqlstate(), Some("55P03"), "expected 55P03, got {err:?}");
    blocker.rollback().await.expect("release blocker");

    run_rolled_back_sweep_turn(env, DELAYED_TASK).await;
    assert_protected_intact(pool, protected).await;

    let completed = retention_store::closed_turn(&env.fixture.store, PROJECT, DELAYED_TASK)
        .await
        .expect("sweep completes after release");
    assert_eq!(completed["cause"], "done_evidence", "{completed}");
    assert_protected_intact(pool, protected).await;
}

async fn run_rolled_back_sweep_turn(env: &Pass35Env, task_id: &str) {
    let pool = &env.fixture.pool;
    let mut snap = pool.begin().await.expect("snap tx");
    let scan = lifecycle::closed_due(&mut snap, PROJECT, task_id)
        .await
        .expect("closed_due")
        .expect("task due");
    snap.commit().await.expect("commit snap");

    let mut tx = pool.begin().await.expect("rollback tx");
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .expect("lock project fence");
    let ready = lock_plan_inputs(&mut tx, PROJECT).await.expect("lock inputs");
    let inc = env.fixture.store.identity().incarnation;
    let turn = lifecycle::closed_turn(&mut tx, PROJECT, task_id, inc, ready, &scan)
        .await
        .expect("rolled-back closed_turn");
    assert!(matches!(turn, lifecycle::ClosedTurn::Applied { .. }));
    tx.rollback().await.expect("explicit rollback");
}

async fn assert_protected_intact(pool: &PgPool, p: &ProtectedIds) {
    let counts: (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT
            EXISTS(SELECT 1 FROM checklist.commands WHERE command_id=$1 AND protected_refcount=1),
            EXISTS(SELECT 1 FROM checklist.uploads WHERE id=$2 AND state='reserved'),
            EXISTS(SELECT 1 FROM checklist.transfer_grants WHERE id=$3),
            EXISTS(SELECT 1 FROM checklist.object_removal_intents WHERE id=$4 AND state='admitted')",
    )
    .bind(&p.command_id).bind(p.upload_id).bind(p.grant_id).bind(p.intent_id)
    .fetch_one(pool).await.expect("protected counts");
    assert_eq!(counts, (true, true, true, true), "protected records lost: {counts:?}");
}

async fn sample_fences(pool: &PgPool, done: &AtomicBool) -> FenceStats {
    let mut spans = [(Duration::ZERO, None::<Instant>); 3];
    while !done.load(Ordering::SeqCst) {
        let now = Instant::now();
        let probes = [
            lock_free(pool, "SELECT epoch FROM checklist.store_removal_fence FOR SHARE NOWAIT", None).await,
            lock_free(pool, "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE NOWAIT", Some(PROJECT)).await,
            lock_free(pool, "SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE NOWAIT", None).await,
        ];
        for (free, slot) in probes.into_iter().zip(&mut spans) {
            update_fence_span(slot, free, now);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let finalized = spans.map(|(max, since)| max.max(since.map_or(Duration::ZERO, |s| s.elapsed())));
    FenceStats {
        store_max: finalized[0],
        project_max: finalized[1],
        corpus_max: finalized[2],
    }
}

fn update_fence_span(slot: &mut (Duration, Option<Instant>), free: bool, now: Instant) {
    if free {
        let held = slot.1.take().map_or(Duration::ZERO, |since| now - since);
        slot.0 = slot.0.max(held);
    } else {
        slot.1.get_or_insert(now);
    }
}

async fn lock_free(pool: &PgPool, sql: &'static str, project: Option<&str>) -> bool {
    let mut tx = pool.begin().await.expect("probe tx");
    let mut q = sqlx::query(sql);
    if let Some(p) = project {
        q = q.bind(p);
    }
    let ok = q.execute(&mut *tx).await.is_ok();
    tx.rollback().await.expect("probe rollback");
    ok
}
