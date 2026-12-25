use super::*;

const REPORT: &str = "review_evidence_add";

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn http_restart_interrupts_only_unstarted_reports_and_preserves_exact_replay() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), REPORT);
    let untouched = operation(store.submit(&request, &Policy, queue).await.unwrap());
    let leased = enqueue_control(&fixture, REPORT).await;
    let _lease = store
        .claim_exact_operation_job(leased, REPORT)
        .await
        .unwrap()
        .unwrap();
    let unrelated = enqueue_control(&fixture, "backup_create").await;

    store.restart_http_operations().await.unwrap();
    let interrupted = store
        .operation_get(caller(1), PROJECT_SCOPE, untouched.id, &Policy)
        .await
        .unwrap();
    assert_eq!(
        interrupted.state,
        OperationState::Interrupted(Interruption::Interrupted)
    );
    assert!(interrupted.recoverable);
    assert!(!interrupted.outcome_unknown);
    assert_eq!(job_state(&fixture, untouched.id).await, "suspended");
    assert_eq!(job_state(&fixture, leased).await, "leased");
    assert_eq!(job_state(&fixture, unrelated).await, "ready");
    for id in [leased, unrelated] {
        let still_queued = store
            .operation_get(caller(1), PROJECT_SCOPE, id, &Policy)
            .await
            .unwrap();
        assert_eq!(still_queued.state, OperationState::Queued);
    }
    store.restart_http_operations().await.unwrap();
    assert_eq!(
        store
            .operation_get(caller(1), PROJECT_SCOPE, untouched.id, &Policy)
            .await
            .unwrap(),
        interrupted
    );
    let replay = operation(store.submit(&request, &Policy, queue).await.unwrap());
    assert_eq!(replay.id, untouched.id);
    assert_eq!(replay.state, OperationState::Queued);
    assert_eq!(job_state(&fixture, replay.id).await, "ready");
}

async fn enqueue_control(fixture: &Fixture, method: &str) -> Uuid {
    let admit = fixture
        .store
        .mint_command(caller(1), &Policy)
        .await
        .unwrap();
    let id = admit.command_id.to_string();
    let receipt = fixture
        .store
        .submit(&command(&id, Some(&admit), method), &Policy, queue)
        .await
        .unwrap();
    operation(receipt).id
}

pub(super) async fn job_state(fixture: &Fixture, operation: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT state FROM checklist.worker_jobs WHERE kind='operation' AND target_id=$1",
    )
    .bind(operation.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn startup_uses_exact_semantic_backup_receipt_and_keeps_expired_tombstone() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), "backup_create");
    let op = complete_backup_operation(&fixture, &request).await;
    sqlx::query(
        "UPDATE checklist.operations SET state = 'failed', interruption_code = 'OPERATION_INTERRUPTED',
             interruption_replay_until = clock_timestamp() + interval '30 days', outcome_unknown = true
         WHERE id = $1",
    ).bind(op.id).execute(&fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.commands SET method = 'different_method' WHERE command_id = $1")
        .bind(&id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    store.admission.restart_operations().await.unwrap();
    let failed = store
        .operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy)
        .await
        .unwrap();
    assert_eq!(
        failed.state,
        OperationState::Interrupted(Interruption::Interrupted)
    );
    assert!(!failed.recoverable);
    sqlx::query("UPDATE checklist.commands SET method = 'backup_create', replay_until = clock_timestamp() WHERE command_id = $1")
        .bind(&id).execute(&fixture.pool).await.unwrap();
    assert_eq!(store.expire_receipts(10).await.unwrap(), 1);
    store.admission.restart_operations().await.unwrap();
    let proof: (String, bool) = sqlx::query_as(
        "SELECT o.state,c.semantic_committed FROM checklist.operations o
         JOIN checklist.commands c USING (principal,command_id) WHERE o.id = $1",
    )
    .bind(op.id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(proof, ("succeeded".into(), true));
    error(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    error(
        store.submit(&request, &Policy, queue).await,
        "COMMAND_RESULT_EXPIRED",
    );
    assert_no_operation_jobs(store).await;
}
