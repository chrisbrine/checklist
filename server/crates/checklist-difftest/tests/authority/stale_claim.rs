use super::*;
use checklist_store_admission::{CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_identity_service::assembly::compatibility::CompatibilityWrite;
use checklist_store_projects::Actor;
use checklist_store_runtime::identity::Mutation;
use checklist_store_runtime::review;

pub(super) const TASK: &str = "stale-claim";

pub(crate) async fn restarted_holder_recovers_and_submits() {
    let mut c = Case::new().await;
    question(&c, TASK).await;
    let first = c
        .command(
            0, PROJECT, "work_claim",
            json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":2}]}),
            Some(&c.proof(0, "/shared/stale-claim", "/shared/stale-claim")),
        )
        .await
        .unwrap();
    reenroll_with_changed_role(&mut c).await;
    seed_plan(&c).await;
    assert_stale_claim_needs_recovery(&c, &first).await;

    let fresh = takeover(&c, &first["task"]["revision"]).await;
    assert_replacement_claim(&c, &first, &fresh).await;
    assert_eq!(membership(&c).await, "member");
    submit(&c, &fresh).await.unwrap();
    assert_eq!(c.history(&fresh).await["state"], "submitted");
}

async fn assert_stale_claim_needs_recovery(c: &Case, first: &Value) {
    assert_recovery_required(submit(c, first).await, first);
    let claim_again = json!({"task_id":TASK,"expected_revision":first["task"]["revision"]});
    assert_recovery_required(
        c.command(0, PROJECT, "work_claim", claim_again, None).await,
        first,
    );
}

async fn assert_replacement_claim(c: &Case, first: &Value, fresh: &Value) {
    assert_ne!(id(first), id(fresh));
    assert!(first["claim_token"] != fresh["claim_token"]);
    assert_eq!(fresh["session_id"], first["session_id"]);
    assert_eq!(fresh["file_scopes"], first["file_scopes"]);
    assert_eq!(fresh["lane_scopes"], first["lane_scopes"]);
    assert_eq!(c.history(first).await["state"], "taken_over");
    assert_eq!(fresh["takeover_from_attempt_id"], id(first));
    assert_eq!(denied(submit(c, first).await), "STALE_CLAIM");
}

pub(crate) async fn pending_policy_survives_recovery() {
    let mut c = Case::new().await;
    let prior = fence_claim_with_pending_policy(&mut c).await;
    let fresh = replay_pending_takeover(&c).await;
    assert_eq!(fresh["pending_policy_revision"], 2);
    assert_eq!(c.history(&prior).await["state"], "taken_over");
    assert_policy_needs_checkpoint(&c, &fresh).await;
    assert_policy_needs_acknowledgment(&c, &fresh).await;
    submit(&c, &fresh).await.unwrap();
    assert_eq!(c.history(&fresh).await["state"], "submitted");
}

async fn replay_pending_takeover(c: &Case) -> Value {
    c.fixture.store.prepare_event_window().await.unwrap();
    let service = &c.fixture.service;
    let access = &c.agents[0].session.access_token;
    let admission = service.mint(access, Audience::Agent).await.unwrap();
    let command_id = admission.command_id.to_string();
    let args = takeover_args(&json!(3));
    let invoke = || {
        service.write_workflow(
            access,
            PROJECT,
            "work_takeover",
            &args,
            (
                Mutation {
                    command_id: &command_id,
                    admission: Some(admission.proof()),
                    signature: None,
                },
                None,
            ),
        )
    };

    let committed = id(&takeover_result(invoke().await.unwrap())).to_owned();
    let replay = invoke().await.unwrap();
    assert_eq!(replay.command_id, command_id);
    let recovered = takeover_result(replay);
    assert_eq!(id(&recovered), committed);
    assert!(recovered["claim_token"].is_string());
    recovered
}

fn takeover_result(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => {
            panic!("takeover refused: {code}")
        }
        _ => panic!("expected a terminal takeover reply"),
    }
}

async fn fence_claim_with_pending_policy(c: &mut Case) -> Value {
    question(c, TASK).await;
    let prior = c.claim(0, PROJECT, TASK, None).await.unwrap();
    checkpoint(c, &prior).await;
    require_acknowledgment(c, &prior).await;
    reenroll_with_changed_role(c).await;
    assert_recovery_required(submit(c, &prior).await, &prior);
    assert_eq!(denied(acknowledge(c, &prior).await), "STALE_CLAIM");
    prior
}

async fn assert_policy_needs_checkpoint(c: &Case, fresh: &Value) {
    assert_eq!(denied(acknowledge(c, fresh).await), "CHECKPOINT_REQUIRED");
    let Err(ReadError::Rule("POLICY_ACK_REQUIRED", details)) = submit(c, fresh).await else {
        panic!("the replacement claim must still require policy acknowledgment");
    };
    assert_eq!(details["next_tool"], "work_checkpoint");
    assert_eq!(details["acknowledgment_tool"], "policy_acknowledge");
    assert_eq!(details["policy_revision"], 2);
}

async fn assert_policy_needs_acknowledgment(c: &Case, fresh: &Value) {
    checkpoint(c, fresh).await;
    let Err(ReadError::Rule("POLICY_ACK_REQUIRED", details)) = submit(c, fresh).await else {
        panic!("a checkpoint alone cannot satisfy policy acknowledgment");
    };
    assert_eq!(details["next_tool"], "policy_acknowledge");
    let acknowledged = acknowledge(c, fresh).await.unwrap();
    assert_eq!(acknowledged["attempt"]["policy_revision"], 2);
    assert_eq!(acknowledged["task"]["pending_policy_revision"], Value::Null);
}

pub(super) async fn question(c: &Case, task: &str) {
    c.ticket(PROJECT, task, false, false).await;
    sqlx::query("UPDATE checklist.tickets SET kind='question' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(task)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
}

pub(super) async fn checkpoint(c: &Case, claim: &Value) {
    let mut args = holder(claim);
    args["progress"] = json!("Saved the current work");
    c.command(0, PROJECT, "work_checkpoint", args, None)
        .await
        .unwrap();
}

pub(super) async fn require_acknowledgment(c: &Case, claim: &Value) {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let policy = json!({"pending_policy_revision":2,"pending_policy_snapshot":{}});
    sqlx::query(
        "UPDATE checklist.tickets SET revision=revision+1,details=details||$3::jsonb
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(TASK)
    .bind(&policy)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.attempts SET revision=revision+1,details=details||$3::jsonb||
        jsonb_build_object('pending_policy_checkpoint_revision',revision+1,
        'pending_policy_checkpoint',details->'last_checkpoint') WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(claim))
    .bind(policy)
    .execute(&mut *db)
    .await
    .unwrap();
    db.commit().await.unwrap();
}

pub(super) async fn acknowledge(c: &Case, claim: &Value) -> Result<Value, ReadError> {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let agent = &c.agents[0].session;
    let mut args = holder(claim);
    args["reason"] = json!("Acknowledge the current policy");
    let input = CompatibilityWrite {
        project: PROJECT.into(),
        method: "policy_acknowledge",
        args,
        store: c.fixture.store.identity(),
        epoch: 1,
        role: "worker",
        actor: Actor {
            principal: agent.issuer_id.clone(),
            issuer: agent.issuer_id.clone(),
            generation: agent.issuer_generation.parse().unwrap(),
            key_version: 1,
            proof: None,
            command_id: uuid::Uuid::new_v4().to_string(),
        },
    };
    let result = input.apply(&mut db).await.unwrap();
    db.commit().await.unwrap();
    match result.outcome {
        CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(value))) => Ok(value),
        CommandOutcome::Complete(Terminal::Failure { code, .. }) => match code.as_str() {
            "STALE_CLAIM" => Err(ReadError::Rule("STALE_CLAIM", Value::Null)),
            "CHECKPOINT_REQUIRED" => Err(ReadError::Rule("CHECKPOINT_REQUIRED", Value::Null)),
            _ => panic!("unexpected policy error: {code}"),
        },
        _ => panic!("expected a terminal acknowledgment receipt"),
    }
}

async fn takeover(c: &Case, revision: &Value) -> Value {
    c.command(0, PROJECT, "work_takeover", takeover_args(revision), None)
        .await
        .unwrap()
}

fn takeover_args(revision: &Value) -> Value {
    json!({"task_id":TASK,"expected_revision":revision,
        "reason":"Recover work after restarting this conversation"})
}

pub(super) async fn reenroll(c: &mut Case, index: usize) {
    let agent = &mut c.agents[index];
    let refreshed = c.fixture.agent(&c.key, &c.machine, &agent.binding).await;
    assert_eq!(refreshed.issuer_id, agent.session.issuer_id);
    assert_ne!(refreshed.issuer_generation, agent.session.issuer_generation);
    agent.session = refreshed;
}

pub(super) async fn reenroll_with_changed_role(c: &mut Case) {
    assert!(c.agents[0].binding.roles.remove("reviewer"));
    reenroll(c, 0).await;
}

async fn seed_plan(c: &Case) {
    sqlx::query(
        "WITH plan AS (
           INSERT INTO checklist.triages(project_id,id,key,revision,name)
           VALUES($1,'triage','ID-T1',1,'Prior orchestration') RETURNING project_id,id
         )
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         SELECT project_id,'member',1,id,$2,clock_timestamp() FROM plan",
    )
    .bind(PROJECT)
    .bind(TASK)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

async fn membership(c: &Case) -> String {
    sqlx::query_scalar(
        "SELECT id::text FROM checklist.triage_memberships
          WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(TASK)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

fn assert_recovery_required(result: Result<Value, ReadError>, first: &Value) {
    let Err(ReadError::Rule("CLAIM_RECOVERY_REQUIRED", details)) = result else {
        panic!("expected structured claim recovery guidance");
    };
    assert_eq!(details["current_attempt_id"], id(first));
    assert_eq!(details["holder_is_caller"], true);
    assert_eq!(details["recovery_tool"], "work_takeover");
    assert_eq!(details["source_recapture_tool"], "work_source_capture");
}

async fn submit(c: &Case, claim: &Value) -> Result<Value, ReadError> {
    submit_as(c, 0, TASK, claim).await
}

pub(super) async fn submit_as(
    c: &Case,
    index: usize,
    task: &str,
    claim: &Value,
) -> Result<Value, ReadError> {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let agent = &c.agents[index].session;
    let subject = Subject::Agent {
        session: &agent.issuer_id,
        principal: &agent.issuer_id,
        generation: agent.issuer_generation.parse().unwrap(),
    };
    let mut args = holder(claim);
    args["task_id"] = json!(task);
    args["acceptance_revision"] = json!(1);
    args["evidence_manifest"] = json!({"kind":"decision","decision":{"text":"Recovered work"}});
    let prepared = review::prepare(&mut db, PROJECT, "work_submit", &args).await?;
    let applied = review::apply(&mut db, &prepared, "work_submit", &args, subject).await?;
    db.commit().await.unwrap();
    Ok(applied.outcome)
}
