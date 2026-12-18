//! Pass 35 CL-573 integration tests: interrupted managed attachment_add resume
//! across real broker re-enrollment, display-key recovery, grant revocation
//! fencing, and un-readmitted running operation proof enforcement.

use crate::harness::{
    Credentials, Digest, Mcp, PROJECT, Pass35Env, StagedUpload, TASK_A1, Value, json,
};
use checklist_domain::identity::Permission;
use checklist_object_operations::uploads::commit_proof_digest;
use checklist_store_admission::{CommandOutcome, ReceiptBody, TransactionWork};
use checklist_store_runtime::identity::{AgentAction, AgentCommand, Mutation};
use reqwest::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

const TASK_ALT: &str = "cl573-alt-task";
const TASK_A1_KEY: &str = "P35A-1";

struct InterruptedCase {
    staged: StagedUpload,
    command_id: String,
    operation_id: Uuid,
    name: &'static str,
    desc: &'static str,
}

struct SeededCases {
    eligible: InterruptedCase,
    by_key: InterruptedCase,
    uncertain: InterruptedCase,
    expired: InterruptedCase,
}

pub(crate) async fn run(env: &Pass35Env) {
    let (worker_a2, cases) = seed_interrupted_and_reenroll(env).await;
    verify_post_restart_recovery(env, &worker_a2, &cases).await;
    verify_edge_guardrails(env, &worker_a2, &cases.by_key).await;
}

async fn seed_interrupted_and_reenroll(env: &Pass35Env) -> (Credentials, SeededCases) {
    let acc = json!({"acceptance": ["Alt task"], "acceptance_revision": 1});
    env.seed_task(PROJECT, TASK_ALT, "P35A-301", "queued", acc).await;
    let eligible = admit_interrupted(env, &env.worker_a, TASK_A1, ("resume-ok.bin", "kept desc", b"cl573-eligible-bytes")).await;
    let by_key = admit_interrupted(env, &env.worker_a, TASK_A1_KEY, ("resume-key.bin", "key desc", b"cl573-key-bytes")).await;
    let uncertain = admit_interrupted(env, &env.worker_a, TASK_A1, ("resume-unc.bin", "unc desc", b"cl573-uncertain-bytes")).await;
    let expired = admit_interrupted(env, &env.worker_a, TASK_A1, ("resume-exp.bin", "exp desc", b"cl573-expired-bytes")).await;
    mark_uncertain_and_expired(&env.fixture.pool, &uncertain, &expired).await;
    let worker_a2 = env.reenroll_conversation("p35-conv-a").await;
    assert_reenrollment_carried_generations(&env.fixture.pool, &worker_a2, eligible.staged.upload_id).await;
    (worker_a2, SeededCases { eligible, by_key, uncertain, expired })
}

async fn verify_post_restart_recovery(env: &Pass35Env, worker_a2: &Credentials, cases: &SeededCases) {
    let mut fresh_mcp_a = env.mcp(worker_a2);
    let mut mcp_b = env.mcp(&env.worker_b);
    verify_recovery_stages_after_restart(env, &mut fresh_mcp_a, &cases.eligible, &cases.uncertain, &cases.expired).await;
    verify_actor_and_input_rejections(env, worker_a2, &mut mcp_b, &cases.eligible).await;
    let attachment_id = verify_proofless_resume_commits_once(env, worker_a2, &cases.eligible).await;
    verify_post_commit_replay_and_status(env, worker_a2, &mut fresh_mcp_a, &cases.eligible, &attachment_id).await;
}

async fn verify_edge_guardrails(env: &Pass35Env, worker_a2: &Credentials, by_key: &InterruptedCase) {
    let mut fresh_mcp_a = env.mcp(worker_a2);
    verify_display_key_resume(env, worker_a2, &mut fresh_mcp_a, by_key).await;
    verify_running_unreadmitted_refuses_proofless(env, worker_a2).await;
    verify_revoked_regranted_fails_recovery(env, worker_a2, &mut fresh_mcp_a).await;
}

async fn admit_queued(
    env: &Pass35Env, creds: &Credentials, task_id: &str,
    (name, desc, bytes): (&'static str, &'static str, &[u8]),
) -> InterruptedCase {
    let staged = env.reserve_upload(creds, PROJECT, task_id, name, bytes).await;
    env.put_staged(&staged.transfer, bytes).await;
    env.await_transfer_done(staged.upload_id).await;

    let adm = env.mint_admission(creds).await;
    let cmd_id = adm.command_id.to_string();
    let proof_digest = commit_proof_digest(adm.proof()).expect("proof digest");
    let args = json!({
        "staged_upload": staged.upload_id, "task_id": task_id, "name": name,
        "mode": "managed", "expected_sha256": staged.sha, "description": desc,
    });
    let intent = json!({"upload_id": staged.upload_id, "proof_digest": proof_digest, "description": desc});
    let operation_id = submit_queued_attachment(env, creds, (&cmd_id, adm.proof()), &args, intent).await;
    InterruptedCase { staged, command_id: cmd_id, operation_id, name, desc }
}

async fn admit_interrupted(
    env: &Pass35Env, creds: &Credentials, task_id: &str,
    spec: (&'static str, &'static str, &[u8]),
) -> InterruptedCase {
    let case = admit_queued(env, creds, task_id, spec).await;
    env.fixture.store.restart_http_operations().await.expect("interrupt queued upload op");
    case
}

async fn submit_queued_attachment(
    env: &Pass35Env, creds: &Credentials, (cmd_id, proof): (&str, &str), args: &Value, intent: Value,
) -> Uuid {
    let action = AgentAction {
        method: "attachment_add", capability: "attachment_add",
        role: "worker", permission: Permission::Write,
    };
    let receipt = env.fixture.service.submit_agent(
        &creds.access_token,
        AgentCommand {
            project: PROJECT,
            action,
            mutation: Mutation { command_id: cmd_id, admission: Some(proof), signature: None },
            args,
        },
        async move |_db: &mut sqlx::PgConnection| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent.clone()),
            }))
        },
    ).await.expect("admit attachment_add");
    match receipt.outcome {
        checklist_store_admission::ReceiptOutcome::Operation(op) => op.id,
        other => panic!("expected queued operation, got {other:?}"),
    }
}

async fn mark_uncertain_and_expired(pool: &PgPool, uncertain: &InterruptedCase, expired: &InterruptedCase) {
    sqlx::query("UPDATE checklist.uploads SET state='copy_dispatched' WHERE id=$1")
        .bind(uncertain.staged.upload_id).execute(pool).await.expect("copy_dispatched");
    sqlx::query("UPDATE checklist.operations SET outcome_unknown=true WHERE id=$1")
        .bind(uncertain.operation_id).execute(pool).await.expect("outcome_unknown");
    sqlx::query("UPDATE checklist.uploads SET expires_at=clock_timestamp()-interval '1 minute' WHERE id=$1")
        .bind(expired.staged.upload_id).execute(pool).await.expect("expire upload");
}

async fn assert_reenrollment_carried_generations(pool: &PgPool, worker: &Credentials, upload_id: Uuid) {
    let (issuer_gen, grant_gen, up_issuer_gen, up_grant_gen): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT generation::bigint FROM checklist.issuer_bindings WHERE id=$1),
            (SELECT generation::bigint FROM checklist.project_grants WHERE project_id=$2 AND issuer_id=$1),
            (SELECT issuer_generation::bigint FROM checklist.uploads WHERE id=$3),
            (SELECT grant_generation::bigint FROM checklist.uploads WHERE id=$3)",
    )
    .bind(&worker.issuer_id).bind(PROJECT).bind(upload_id)
    .fetch_one(pool).await.expect("carried generations");
    assert_eq!((issuer_gen, grant_gen, up_issuer_gen, up_grant_gen), (2, 2, 2, 2));
}

async fn verify_recovery_stages_after_restart(
    env: &Pass35Env, mcp_a: &mut Mcp,
    eligible: &InterruptedCase, uncertain: &InterruptedCase, expired: &InterruptedCase,
) {
    let cs_elig = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": eligible.command_id})).await;
    assert_eq!(cs_elig["error"]["code"], "OPERATION_INTERRUPTED", "{cs_elig}");
    assert_eq!(cs_elig["attachment_recovery"]["resume_stage"], "unstarted", "{cs_elig}");
    assert_eq!(cs_elig["attachment_recovery"]["resumable"], true, "{cs_elig}");
    assert_eq!(cs_elig["attachment_recovery"]["staged_upload"], eligible.staged.upload_id.to_string());
    assert_eq!(cs_elig["attachment_recovery"]["task_id"], TASK_A1);
    assert_eq!(cs_elig["attachment_recovery"]["task_key"], TASK_A1_KEY);

    let cs_unc = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": uncertain.command_id})).await;
    assert_eq!(cs_unc["attachment_recovery"]["resume_stage"], "uncertain", "{cs_unc}");
    assert_eq!(cs_unc["attachment_recovery"]["resumable"], false, "{cs_unc}");

    let cs_exp = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": expired.command_id})).await;
    assert_eq!(cs_exp["attachment_recovery"]["resume_stage"], "failed", "{cs_exp}");
    assert_eq!(cs_exp["attachment_recovery"]["resumable"], false, "{cs_exp}");
}

async fn verify_actor_and_input_rejections(
    env: &Pass35Env, worker_a: &Credentials, mcp_b: &mut Mcp, eligible: &InterruptedCase,
) {
    let foreign_cs = env.call_err(mcp_b, "command_status", json!({"project_id": PROJECT, "command_id": eligible.command_id})).await;
    assert_eq!(foreign_cs["error"]["code"], "NOT_FOUND", "{foreign_cs}");

    let args = resume_args(eligible, TASK_A1, eligible.name, eligible.desc, &eligible.staged.sha);
    let (_, foreign_replay) = env.http_mcp(&env.worker_b, "attachment_add", args, Some((&eligible.command_id, None))).await;
    assert_eq!(foreign_replay["isError"], true, "{foreign_replay}");
    assert_eq!(foreign_replay["structuredContent"]["error"]["code"], "COMMAND_ADMISSION_REQUIRED", "{foreign_replay}");

    let wrong_sha = Digest::hash(b"wrong-sha").to_string();
    let mutated = [
        resume_args(eligible, TASK_A1, "altered.bin", eligible.desc, &eligible.staged.sha),
        resume_args(eligible, TASK_A1, eligible.name, "altered desc", &eligible.staged.sha),
        resume_args(eligible, TASK_A1, eligible.name, eligible.desc, &wrong_sha),
        resume_args(eligible, TASK_ALT, eligible.name, eligible.desc, &eligible.staged.sha),
    ];
    for bad_args in mutated {
        let (_, reply) = env.http_mcp(worker_a, "attachment_add", bad_args, Some((&eligible.command_id, None))).await;
        assert_eq!(reply["isError"], true, "{reply}");
        assert_eq!(reply["structuredContent"]["error"]["code"], "IDEMPOTENCY_CONFLICT", "{reply}");
    }
}

async fn verify_proofless_resume_commits_once(
    env: &Pass35Env, worker_a: &Credentials, eligible: &InterruptedCase,
) -> String {
    let args = resume_args(eligible, TASK_A1, eligible.name, eligible.desc, &eligible.staged.sha);
    let (status, result) = env.http_mcp(worker_a, "attachment_add", args, Some((&eligible.command_id, None))).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_ne!(result["isError"], true, "proofless resume failed: {result}");
    let sc = &result["structuredContent"];
    assert_eq!(sc["command_outcome"], "succeeded", "{sc}");
    assert_eq!(sc["data"]["sha256"], eligible.staged.sha, "{sc}");
    let att_id = sc["data"]["id"].as_str().expect("attachment id").to_owned();

    let (uploads_for_cmd, atts_for_name, synced_gen, synced_grant_gen): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.uploads WHERE id=$1),
            (SELECT count(*) FROM checklist.attachments WHERE project_id=$2 AND task_id=$3 AND name=$4),
            (SELECT issuer_generation::bigint FROM checklist.uploads WHERE id=$1),
            (SELECT grant_generation::bigint FROM checklist.uploads WHERE id=$1)",
    )
    .bind(eligible.staged.upload_id).bind(PROJECT).bind(TASK_A1).bind(eligible.name)
    .fetch_one(&env.fixture.pool).await.expect("resume counts");
    assert_eq!((uploads_for_cmd, atts_for_name, synced_gen, synced_grant_gen), (1, 1, 2, 2));
    att_id
}

async fn verify_post_commit_replay_and_status(
    env: &Pass35Env, worker_a: &Credentials, mcp_a: &mut Mcp, eligible: &InterruptedCase, att_id: &str,
) {
    let cs = env.call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": eligible.command_id})).await;
    assert_eq!(cs["command_outcome"], "succeeded", "{cs}");
    assert_eq!(cs["data"]["id"], att_id, "{cs}");
    assert_eq!(cs["data"]["sha256"], eligible.staged.sha, "{cs}");
    assert_eq!(cs["attachment_recovery"]["resume_stage"], "committed", "{cs}");
    assert_eq!(cs["attachment_recovery"]["resumable"], false, "{cs}");
    assert_eq!(cs["attachment_recovery"]["task_key"], TASK_A1_KEY, "{cs}");

    let args = resume_args(eligible, TASK_A1, eligible.name, eligible.desc, &eligible.staged.sha);
    let (status, replay) = env.http_mcp(worker_a, "attachment_add", args, Some((&eligible.command_id, None))).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_ne!(replay["isError"], true, "{replay}");
    assert_eq!(replay["structuredContent"]["command_outcome"], "succeeded", "{replay}");
    assert_eq!(replay["structuredContent"]["data"]["id"], att_id, "{replay}");

    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attachments WHERE project_id=$1 AND task_id=$2 AND name=$3",
    )
    .bind(PROJECT).bind(TASK_A1).bind(eligible.name)
    .fetch_one(&env.fixture.pool).await.expect("no duplicate attachment");
    assert_eq!(count, 1, "replay after commit must not duplicate attachment");
}

async fn verify_display_key_resume(
    env: &Pass35Env, worker_a: &Credentials, mcp_a: &mut Mcp, by_key: &InterruptedCase,
) {
    let cs = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": by_key.command_id})).await;
    assert_eq!(cs["attachment_recovery"]["resume_stage"], "unstarted", "{cs}");
    assert_eq!(cs["attachment_recovery"]["resumable"], true, "{cs}");
    assert_eq!(cs["attachment_recovery"]["task_id"], TASK_A1, "{cs}");
    assert_eq!(cs["attachment_recovery"]["task_key"], TASK_A1_KEY, "{cs}");

    let args = resume_args(by_key, TASK_A1_KEY, by_key.name, by_key.desc, &by_key.staged.sha);
    let (status, result) = env.http_mcp(worker_a, "attachment_add", args, Some((&by_key.command_id, None))).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_ne!(result["isError"], true, "display-key resume failed: {result}");
    assert_eq!(result["structuredContent"]["command_outcome"], "succeeded", "{result}");
    assert_eq!(result["structuredContent"]["data"]["task_id"], TASK_A1, "{result}");
}

async fn verify_running_unreadmitted_refuses_proofless(env: &Pass35Env, worker_a: &Credentials) {
    let running = admit_queued(env, worker_a, TASK_A1, ("running-op.bin", "run desc", b"cl573-running-bytes")).await;
    sqlx::query(
        "UPDATE checklist.operations SET state='running', revision=2, started_at=clock_timestamp() WHERE id=$1",
    )
    .bind(running.operation_id).execute(&env.fixture.pool).await.expect("mark initial running");

    let args = resume_args(&running, TASK_A1, running.name, running.desc, &running.staged.sha);
    let (_, reply) = env.http_mcp(worker_a, "attachment_add", args, Some((&running.command_id, None))).await;
    assert_eq!(reply["isError"], true, "un-readmitted running op must refuse proofless commit: {reply}");
    assert_eq!(reply["structuredContent"]["error"]["code"], "COMMAND_ADMISSION_REQUIRED", "{reply}");

    let state: String = sqlx::query_scalar("SELECT state FROM checklist.uploads WHERE id=$1")
        .bind(running.staged.upload_id).fetch_one(&env.fixture.pool).await.expect("upload state");
    assert_eq!(state, "reserved", "refused proofless commit must leave upload reserved");
}

async fn verify_revoked_regranted_fails_recovery(
    env: &Pass35Env, worker_a: &Credentials, mcp_a: &mut Mcp,
) {
    let revoked = admit_interrupted(env, worker_a, TASK_A1, ("revoked-grant.bin", "rev desc", b"cl573-revoked-bytes")).await;
    let before = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": revoked.command_id})).await;
    assert_eq!(before["attachment_recovery"]["resumable"], true, "{before}");

    // Simulate grant revoke + re-grant bumping project_grants.generation without same-authority re-enrollment.
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1, revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT).bind(&worker_a.issuer_id).execute(&env.fixture.pool).await.expect("revoke project grant");
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1, revoked_at=NULL
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT).bind(&worker_a.issuer_id).execute(&env.fixture.pool).await.expect("regrant project grant");

    let after = env.call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": revoked.command_id})).await;
    assert_eq!(after["attachment_recovery"]["resume_stage"], "failed", "{after}");
    assert_eq!(after["attachment_recovery"]["resumable"], false, "{after}");
}

fn resume_args(case: &InterruptedCase, task_id: &str, name: &str, desc: &str, sha: &str) -> Value {
    json!({
        "project_id": PROJECT, "task_id": task_id, "staged_upload": case.staged.upload_id,
        "name": name, "mode": "managed", "expected_sha256": sha, "description": desc,
    })
}
