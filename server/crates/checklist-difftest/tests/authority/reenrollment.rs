use super::stale_claim::{
    acknowledge, checkpoint, question, reenroll, reenroll_with_changed_role,
    require_acknowledgment, submit_as,
};
use super::*;

#[checklist_test_pg::pg_test]
async fn old_claim_submits_after_plain_reenrollment() {
    let mut c = Case::shared_installation().await;
    let task = "continuing-claim";
    question(&c, task).await;
    let claim = c
        .command(
            0,
            PROJECT,
            "work_claim",
            json!({"task_id":task,"expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":2}]}),
            Some(&c.proof(0, "/shared/continuing", "/shared/continuing")),
        )
        .await
        .unwrap();
    let old_access = c.agents[0].session.access_token.clone();
    reenroll(&mut c, 0).await;
    let carried = c.history(&claim).await;
    assert_eq!(carried["file_scopes"], claim["file_scopes"]);
    assert_eq!(carried["lane_scopes"], claim["lane_scopes"]);
    assert!(
        c.fixture
            .service
            .authenticate(&old_access, Audience::Agent)
            .await
            .is_err()
    );
    assert_eq!(denied(submit_as(&c, 1, task, &claim).await), "STALE_CLAIM");
    submit_as(&c, 0, task, &claim).await.unwrap();
    assert_eq!(c.history(&claim).await["state"], "submitted");
}

#[checklist_test_pg::pg_test]
async fn pending_policy_still_gates_the_carried_claim() {
    let mut c = Case::new().await;
    let task = super::stale_claim::TASK;
    question(&c, task).await;
    let claim = c.claim(0, PROJECT, task, None).await.unwrap();
    checkpoint(&c, &claim).await;
    require_acknowledgment(&c, &claim).await;
    reenroll(&mut c, 0).await;
    assert_eq!(
        denied(submit_as(&c, 0, task, &claim).await),
        "POLICY_ACK_REQUIRED"
    );
    checkpoint(&c, &claim).await;
    acknowledge(&c, &claim).await.unwrap();
    submit_as(&c, 0, task, &claim).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn plain_reenrollment_cannot_carry_a_fenced_generation() {
    let mut c = Case::new().await;
    let task = "changed-role";
    question(&c, task).await;
    let claim = c.claim(0, PROJECT, task, None).await.unwrap();
    reenroll_with_changed_role(&mut c).await;
    reenroll(&mut c, 0).await;
    assert_eq!(
        denied(submit_as(&c, 0, task, &claim).await),
        "CLAIM_RECOVERY_REQUIRED"
    );
}
