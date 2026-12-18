//! Pass 35 CL-512 integration tests: non-blocking reads, session_inbox carry deferral,
//! cross-project isolation, 55P03 HTTP 503 contention contract, lost-reply idempotency,
//! and restart readmission.

use crate::harness::{
    Credentials, Mcp, OTHER_PROJECT, PROJECT, Pass35Env, TASK_A1, TASK_B1, Value, json,
};
use reqwest::StatusCode;
use std::time::{Duration, Instant};

struct LatencySamples {
    name: &'static str,
    samples_ms: Vec<u128>,
    errors: usize,
    blocking_step: &'static str,
}

impl LatencySamples {
    fn new(name: &'static str, blocking_step: &'static str) -> Self {
        Self {
            name,
            samples_ms: Vec::new(),
            errors: 0,
            blocking_step,
        }
    }

    fn record(&mut self, dur: Duration, ok: bool) {
        self.samples_ms.push(dur.as_millis());
        if !ok {
            self.errors += 1;
        }
    }

    fn report(&mut self) {
        self.samples_ms.sort_unstable();
        let n = self.samples_ms.len();
        let p50 = if n == 0 { 0 } else { self.samples_ms[n / 2] };
        let p95 = if n == 0 { 0 } else { self.samples_ms[(n * 95) / 100] };
        let max = self.samples_ms.last().copied().unwrap_or(0);
        eprintln!(
            "CL-512 {}: p50={}ms p95={}ms max={}ms errors={} blocking_step={}",
            self.name, p50, p95, max, self.errors, self.blocking_step
        );
    }
}

pub(crate) async fn run(env: &Pass35Env) {
    let worker_a2 = env.reenroll_conversation("p35-conv-a").await;
    let mut mcp_a = env.mcp(&worker_a2);
    let mut mcp_b = env.mcp(&env.worker_b);

    let (att_a, tok_a, _) = env.claim_impl(&mut mcp_a, PROJECT, TASK_A1).await;
    let (att_b, tok_b, _) = env.claim_impl(&mut mcp_b, OTHER_PROJECT, TASK_B1).await;

    let op_a = env
        .call_ok(&mut mcp_a, "attachment_cleanup_preview", json!({"project_id": PROJECT, "task_id": TASK_A1}))
        .await;
    assert_eq!(op_a["command_outcome"], "accepted", "{op_a}");
    seed_pending_inbox_carry(env, &worker_a2).await;

    verify_under_held_proj_a_fence(env, &worker_a2, (&att_a, &tok_a), (&att_b, &tok_b)).await;
    verify_lost_reply_idempotency(env, &worker_a2, (&att_a, &tok_a)).await;
    verify_restart_readmission(env, &worker_a2, &mut mcp_a).await;
}

async fn seed_pending_inbox_carry(env: &Pass35Env, worker_a2: &Credentials) {
    let pool = &env.fixture.pool;
    let grant_gen: i64 = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.broker_project_access($1, $2)",
    )
    .bind(&worker_a2.issuer_id)
    .bind(PROJECT)
    .fetch_one(pool)
    .await
    .expect("broker access generation");
    assert!(grant_gen >= 2, "expected re-enrolled generation >= 2, got {grant_gen}");

    sqlx::query(
        "INSERT INTO checklist.messages
         (project_id,id,revision,task_id,author,author_session_id,author_kind,origin,kind,effective_audience,body,created_at)
         VALUES($1,'cl512-carry-msg',1,$2,$3,$3,'worker','agent_authenticated','note','all',
                'Pending carry note',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(TASK_A1)
    .bind(&env.worker_a.issuer_id)
    .execute(pool)
    .await
    .expect("carry message");

    let details = json!({"recipient_grant": {"project_grant_generation": grant_gen - 1}});
    sqlx::query(
        "INSERT INTO checklist.deliveries
         (project_id,id,revision,message_id,recipient_session_id,recipient_generation,
          state,external_outcome,created_at,details)
         VALUES($1,'cl512-carry-del',1,'cl512-carry-msg',$2,1,'queued','never_dispatched',
                clock_timestamp(),$3)",
    )
    .bind(PROJECT)
    .bind(&worker_a2.issuer_id)
    .bind(details)
    .execute(pool)
    .await
    .expect("carry delivery");
}

async fn verify_under_held_proj_a_fence(
    env: &Pass35Env,
    worker_a2: &Credentials,
    claim_a: (&str, &str),
    claim_b: (&str, &str),
) {
    let mut fence_tx = env.fixture.pool.begin().await.expect("fence tx");
    sqlx::query("SELECT project_id FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE")
        .bind(PROJECT)
        .execute(&mut *fence_tx)
        .await
        .expect("hold proj_a work fence");

    let mut mcp_a = env.mcp(worker_a2);
    let mut mcp_b = env.mcp(&env.worker_b);
    sample_five_operations(env, &mut mcp_a, &mut mcp_b, claim_b).await;

    let op_b = env
        .call_ok(&mut mcp_b, "attachment_cleanup_preview", json!({"project_id": OTHER_PROJECT, "task_id": TASK_B1}))
        .await;
    assert_eq!(op_b["command_outcome"], "accepted", "{op_b}");
    let op_b_id = op_b["operation_id"].as_str().expect("op_b id");
    let got_b = env
        .call_ok(&mut mcp_b, "operation_get", json!({"project_id": OTHER_PROJECT, "operation_id": op_b_id}))
        .await;
    assert!(matches!(got_b["command_outcome"].as_str(), Some("accepted" | "succeeded")), "{got_b}");

    assert_contended_503_contract(env, worker_a2, claim_a).await;
    fence_tx.commit().await.expect("release proj_a fence");
}

async fn sample_five_operations(
    env: &Pass35Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    (att_b, tok_b): (&str, &str),
) {
    let mut s_ctx = LatencySamples::new("task_context", "none (snapshot read)");
    let mut s_work = LatencySamples::new("my_work", "none (snapshot read)");
    let mut s_inbox = LatencySamples::new("session_inbox", "carry_generation 50ms lock_timeout");
    let mut s_msg = LatencySamples::new("message_send(PROJ_B)", "proj_b work fence only");
    let mut s_cp = LatencySamples::new("work_checkpoint(PROJ_B)", "proj_b work fence only");

    for round in 1..=5_i64 {
        let t = Instant::now();
        let ctx = env.call_ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
        s_ctx.record(t.elapsed(), ctx["task"]["id"] == TASK_A1);

        let t = Instant::now();
        let mw = env.call_ok(mcp_a, "my_work", json!({"project_id": PROJECT})).await;
        s_work.record(t.elapsed(), mw.is_object());

        let t = Instant::now();
        let inbox = env.call_ok(mcp_a, "session_inbox", json!({"project_id": PROJECT})).await;
        assert_eq!(inbox["carry_pending"], true, "expected deferred carry under held fence: {inbox}");
        s_inbox.record(t.elapsed(), inbox["carry_pending"] == true);

        let t = Instant::now();
        let msg = env
            .call_ok(mcp_b, "message_send", json!({"project_id": OTHER_PROJECT, "task_id": TASK_B1, "body": format!("proj-b note {round}")}))
            .await;
        s_msg.record(t.elapsed(), msg["command_outcome"] == "succeeded");

        let t = Instant::now();
        let cp = env
            .call_ok(mcp_b, "work_checkpoint", json!({
                "project_id": OTHER_PROJECT, "attempt_id": att_b, "claim_token": tok_b,
                "expected_revision": round, "progress": format!("proj-b step {round}")
            }))
            .await;
        s_cp.record(t.elapsed(), cp["command_outcome"] == "succeeded");
    }
    assert_latency_bounds([&mut s_ctx, &mut s_work, &mut s_inbox, &mut s_msg, &mut s_cp]);
}

fn assert_latency_bounds(samples: [&mut LatencySamples; 5]) {
    for stats in samples {
        stats.report();
        assert_eq!(stats.errors, 0, "{} had errors", stats.name);
        let max_ms = stats.samples_ms.last().copied().unwrap_or(0);
        assert!(max_ms < 1000, "{} blocked too long: {}ms", stats.name, max_ms);
    }
}

async fn assert_contended_503_contract(
    env: &Pass35Env,
    worker_a2: &Credentials,
    (att_a, tok_a): (&str, &str),
) {
    let adm = env.mint_admission(worker_a2).await;
    let body = json!({
        "project_id": PROJECT,
        "attempt_id": att_a,
        "claim_token": tok_a,
        "expected_revision": 1,
        "progress": "Contended checkpoint on PROJ_A"
    });
    let (status, headers, wire) = env
        .http_command(worker_a2, "work_checkpoint", &body, (&adm.command_id.to_string(), Some(adm.proof())))
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "expected 503: {wire}");
    assert_eq!(headers.get("retry-after").and_then(|v| v.to_str().ok()), Some("1"));
    assert_eq!(wire["error"]["code"], "STORE_UNAVAILABLE", "{wire}");
    let details = &wire["error"]["details"];
    assert_eq!(details["reason"], "lock_contention", "{wire}");
    assert_eq!(details["retryable"], true, "{wire}");
    assert!(details["retry_after_ms"].as_u64().is_some(), "{wire}");
    assert_eq!(details["lookup_tool"], "command_status", "{wire}");
}

async fn verify_lost_reply_idempotency(
    env: &Pass35Env,
    worker_a2: &Credentials,
    claim_a: (&str, &str),
) {
    verify_checkpoint_replay(env, worker_a2, claim_a).await;
    verify_message_replay(env, worker_a2).await;

    let (cp_count, msg_count): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.workflow_records
             WHERE project_id=$1 AND family='checkpoint' AND details->>'progress'='cl512-idempotent-cp'),
            (SELECT count(*) FROM checklist.messages
             WHERE project_id=$1 AND body='cl512-idempotent-msg')",
    )
    .bind(PROJECT)
    .fetch_one(&env.fixture.pool)
    .await
    .expect("dedupe counts");
    assert_eq!((cp_count, msg_count), (1, 1), "lost-reply replay duplicated rows");
}

async fn verify_checkpoint_replay(
    env: &Pass35Env,
    worker_a2: &Credentials,
    (att_a, tok_a): (&str, &str),
) {
    let cp_body = json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
        "expected_revision": 1, "progress": "cl512-idempotent-cp"
    });
    let (r1, r2, r3) = replay_and_fetch(env, worker_a2, "work_checkpoint", &cp_body).await;
    assert_eq!(r1["data"], r2["data"], "checkpoint replay diverged");
    assert_eq!(r1["data"], r3["data"], "checkpoint command_status diverged");
}

async fn verify_message_replay(env: &Pass35Env, worker_a2: &Credentials) {
    let msg_body = json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "cl512-idempotent-msg"});
    let (mr1, mr2, mr3) = replay_and_fetch(env, worker_a2, "message_send", &msg_body).await;
    assert_eq!(mr1["data"]["id"], mr2["data"]["id"]);
    assert_eq!(mr1["data"]["id"], mr3["data"]["id"]);
}

async fn replay_and_fetch(
    env: &Pass35Env,
    worker: &Credentials,
    method: &str,
    body: &Value,
) -> (Value, Value, Value) {
    let adm = env.mint_admission(worker).await;
    let cmd_id = adm.command_id.to_string();
    let (s1, _, r1) = env.http_command(worker, method, body, (&cmd_id, Some(adm.proof()))).await;
    let (s2, _, r2) = env.http_command(worker, method, body, (&cmd_id, Some(adm.proof()))).await;
    let (s3, r3) = env.http_get(worker, &format!("/v1/commands/{cmd_id}?project_id={PROJECT}")).await;
    assert_eq!((s1, s2, s3), (StatusCode::OK, StatusCode::OK, StatusCode::OK));
    (r1, r2, r3)
}

async fn verify_restart_readmission(env: &Pass35Env, worker_a2: &Credentials, mcp_a: &mut Mcp) {
    let adm = env.mint_admission(worker_a2).await;
    let cmd_id = adm.command_id.to_string();
    let body = json!({"project_id": PROJECT, "task_id": TASK_A1});
    let (status, _, admitted) = env
        .http_command(worker_a2, "attachment_cleanup_preview", &body, (&cmd_id, Some(adm.proof())))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{admitted}");
    let op_id = admitted["operation_id"].as_str().expect("op_id").to_owned();

    env.fixture.store.restart_http_operations().await.expect("restart_http_operations");
    assert_interrupted_status(env, mcp_a, &cmd_id, &op_id).await;
    assert_readmitted_finishes(env, worker_a2, mcp_a, &body, (&cmd_id, adm.proof(), &op_id)).await;
}

async fn assert_interrupted_status(env: &Pass35Env, mcp_a: &mut Mcp, cmd_id: &str, op_id: &str) {
    let cs = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": cmd_id})).await;
    let og = env.call_err(mcp_a, "operation_get", json!({"project_id": PROJECT, "operation_id": op_id})).await;
    assert_eq!(cs["error"]["code"], "OPERATION_INTERRUPTED", "{cs}");
    assert_eq!(cs["error"]["details"]["recoverable"], true, "{cs}");
    assert_eq!(og["error"]["code"], "OPERATION_INTERRUPTED", "{og}");
    assert_eq!(og["error"]["details"]["recoverable"], true, "{og}");
}

async fn assert_readmitted_finishes(
    env: &Pass35Env,
    worker_a2: &Credentials,
    mcp_a: &mut Mcp,
    body: &Value,
    (cmd_id, proof, op_id): (&str, &str, &str),
) {
    let (rs, _, readmitted) = env
        .http_command(worker_a2, "attachment_cleanup_preview", body, (cmd_id, Some(proof)))
        .await;
    assert_eq!(rs, StatusCode::ACCEPTED, "readmit failed: {readmitted}");
    assert_eq!(readmitted["operation_id"], op_id);

    env.run_operation_turn().await;
    let finished = env
        .call_ok(mcp_a, "operation_get", json!({"project_id": PROJECT, "operation_id": op_id}))
        .await;
    assert_eq!(finished["command_outcome"], "succeeded", "{finished}");
    assert_eq!(finished["reconciliation"]["project_id"], PROJECT, "{finished}");
    assert_eq!(finished["reconciliation"]["outcome"], "applied", "{finished}");
}
