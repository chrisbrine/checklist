use super::*;
use checklist_store_runtime::review;

const TASK: &str = "stale-claim";

pub(crate) async fn restarted_holder_recovers_and_submits() {
    let mut c = Case::new().await;
    c.ticket(PROJECT, TASK, false, false).await;
    sqlx::query("UPDATE checklist.tickets SET kind='question' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    let first = c
        .command(
            0, PROJECT, "work_claim",
            json!({"task_id":TASK,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":2}]}),
            Some(&c.proof(0, "/shared/stale-claim", "/shared/stale-claim")),
        )
        .await
        .unwrap();
    restart(&mut c).await;
    seed_plan(&c).await;
    assert_recovery_required(submit(&c, &first).await, &first);
    let claim_again = json!({"task_id":TASK,"expected_revision":first["task"]["revision"]});
    assert_recovery_required(
        c.command(0, PROJECT, "work_claim", claim_again, None).await,
        &first,
    );

    let args = json!({"task_id":TASK,"expected_revision":first["task"]["revision"],
        "reason":"Recover work after restarting this conversation"});
    let fresh = c
        .command(0, PROJECT, "work_takeover", args, None)
        .await
        .unwrap();
    assert_ne!(id(&first), id(&fresh));
    assert!(first["claim_token"] != fresh["claim_token"]);
    assert_eq!(fresh["session_id"], first["session_id"]);
    assert_eq!(fresh["file_scopes"], first["file_scopes"]);
    assert_eq!(fresh["lane_scopes"], first["lane_scopes"]);
    assert_eq!(c.history(&first).await["state"], "taken_over");
    assert_eq!(fresh["takeover_from_attempt_id"], id(&first));
    assert_eq!(denied(submit(&c, &first).await), "STALE_CLAIM");
    assert_eq!(membership(&c).await, "member");
    submit(&c, &fresh).await.unwrap();
    assert_eq!(c.history(&fresh).await["state"], "submitted");
}

async fn restart(c: &mut Case) {
    let agent = &mut c.agents[0];
    let refreshed = c.fixture.agent(&c.key, &c.machine, &agent.binding).await;
    assert_eq!(refreshed.issuer_id, agent.session.issuer_id);
    assert_ne!(refreshed.issuer_generation, agent.session.issuer_generation);
    agent.session = refreshed;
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
}

async fn submit(c: &Case, claim: &Value) -> Result<Value, ReadError> {
    let mut db = c.fixture.pool.begin().await.unwrap();
    let agent = &c.agents[0].session;
    let subject = Subject::Agent {
        session: &agent.issuer_id,
        principal: &agent.issuer_id,
        generation: agent.issuer_generation.parse().unwrap(),
    };
    let mut args = holder(claim);
    args["task_id"] = json!(TASK);
    args["acceptance_revision"] = json!(1);
    args["evidence_manifest"] = json!({"kind":"decision","decision":{"text":"Recovered work"}});
    let prepared = review::prepare(&mut db, PROJECT, "work_submit", &args).await?;
    let applied = review::apply(&mut db, &prepared, "work_submit", &args, subject).await?;
    db.commit().await.unwrap();
    Ok(applied.outcome)
}
