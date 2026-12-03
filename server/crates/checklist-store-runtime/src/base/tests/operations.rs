use super::*;
use crate::admission::{Interruption, OperationState};
use crate::queues::{Lease, WorkerLane};

pub(super) async fn lease(fixture: &Fixture) -> Lease {
    fixture
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "operation",
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .expect("operation lease")
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn recoverable_operation_preserves_id_unknown_outcome_and_independent_expiry() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), METHOD);
    let op = operation(store.submit(&request, &Policy, queue).await.unwrap());
    let queued = store
        .submit(&command(&id, None, METHOD), &Policy, queue)
        .await
        .unwrap();
    assert_eq!(operation(queued), op);
    let slot = assert_recoverable_failure(&fixture, &op, &id, &request).await;
    let interrupted = assert_restart_uncertainty(&fixture, op.id).await;
    assert_operation_error_expiry(&fixture, op.id, &request, &id, &slot, interrupted).await;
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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn changed_removal_epoch_prevents_worker_publication() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), METHOD);
    let op = operation(store.submit(&request, &Policy, queue).await.unwrap());
    let worker = lease(&fixture).await;
    let run = store
        .start_operation(caller(1), PROJECT_SCOPE, op.id, &worker, &Policy)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.project_removal_fences SET epoch = epoch + 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
    error(
        store
            .finish_operation(
                (caller(1), PROJECT_SCOPE),
                &run,
                &worker,
                &Policy,
                async |_| {
                    panic!("stale publication cannot write or recreate a receipt body");
                },
            )
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    error(
        store.submit(&request, &Policy, queue).await,
        "COMMAND_RESULT_EXPIRED",
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn reclaimed_operation_requires_the_original_issuer_and_reports_uncertainty() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), METHOD);
    let op = operation(store.submit(&request, &Policy, queue).await.unwrap());
    let old_lease = lease(&fixture).await;
    reject_other_operation_issuer(&fixture, op.id, &old_lease).await;
    let run = store
        .start_operation(caller(1), PROJECT_SCOPE, op.id, &old_lease, &Policy)
        .await
        .unwrap();
    error(
        store
            .start_operation(caller(1), PROJECT_SCOPE, op.id, &old_lease, &Policy)
            .await,
        "EFFECT_REQUIRES_RECONCILIATION",
    );
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() WHERE kind = 'operation'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let new_lease = lease(&fixture).await;
    error(
        store
            .start_operation(caller(1), PROJECT_SCOPE, op.id, &new_lease, &Policy)
            .await,
        "EFFECT_REQUIRES_RECONCILIATION",
    );
    assert_reclaimed_uncertainty(&fixture, &request, op.id, &run, &old_lease).await;
}

async fn assert_recoverable_failure(
    fixture: &Fixture,
    op: &crate::admission::Operation,
    id: &str,
    request: &Command<'_>,
) -> String {
    let store = &fixture.store;
    let first_lease = lease(fixture).await;
    let run = store
        .start_operation(caller(1), PROJECT_SCOPE, op.id, &first_lease, &Policy)
        .await
        .unwrap();
    store
        .finish_operation(
            (caller(1), PROJECT_SCOPE),
            &run,
            &first_lease,
            &Policy,
            async |_| {
                Ok(TransactionWork::new(Terminal::Failure {
                    code: "BATCH_REVIEW_RETRY".into(),
                    body: Some(ReceiptBody::Inline(json!({"reason":"fixture retry"}))),
                }))
            },
        )
        .await
        .unwrap();
    let first_error = store
        .operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy)
        .await
        .unwrap();
    assert!(first_error.recoverable);
    assert!(matches!(first_error.state, OperationState::Failed(_)));
    let slot: String =
        sqlx::query_scalar("SELECT error_command_id::text FROM checklist.operations WHERE id = $1")
            .bind(op.id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    error(
        store
            .command_status(caller(1), PROJECT_SCOPE, &slot, &Policy)
            .await,
        "NOT_FOUND",
    );
    error(
        store
            .submit(&command(id, None, METHOD), &Policy, queue)
            .await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    assert_eq!(
        operation(store.submit(request, &Policy, queue).await.unwrap()).id,
        op.id
    );
    slot
}

async fn assert_restart_uncertainty(fixture: &Fixture, op_id: Uuid) -> crate::admission::Operation {
    let store = &fixture.store;
    let second_lease = lease(fixture).await;
    let second_run = store
        .start_operation(caller(1), PROJECT_SCOPE, op_id, &second_lease, &Policy)
        .await
        .unwrap();
    store.admission.restart_operations().await.unwrap();
    error(
        store
            .finish_operation(
                (caller(1), PROJECT_SCOPE),
                &second_run,
                &second_lease,
                &Policy,
                async |_| {
                    panic!("restarted lease cannot publish");
                },
            )
            .await,
        "LEASE_LOST",
    );
    let interrupted = store
        .operation_get(caller(1), PROJECT_SCOPE, op_id, &Policy)
        .await
        .unwrap();
    assert_eq!(
        interrupted.state,
        OperationState::Interrupted(Interruption::Interrupted)
    );
    assert!(interrupted.outcome_unknown);
    assert!(interrupted.recoverable);
    interrupted
}

async fn assert_operation_error_expiry(
    fixture: &Fixture,
    op_id: Uuid,
    request: &Command<'_>,
    id: &str,
    slot: &str,
    interrupted: crate::admission::Operation,
) {
    let store = &fixture.store;
    sqlx::query(
        "UPDATE checklist.commands SET replay_until = clock_timestamp() - interval '1 second'
         WHERE receipt_kind = 'operation_error'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(store.expire_receipts(10).await.unwrap(), 1);
    assert_eq!(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op_id, &Policy)
            .await
            .unwrap(),
        interrupted
    );
    let restarted = operation(store.submit(request, &Policy, queue).await.unwrap());
    assert_eq!(restarted.id, op_id);
    assert!(restarted.outcome_unknown);
    store.admission.restart_operations().await.unwrap(); // queued but previously uncertain
    assert!(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op_id, &Policy)
            .await
            .unwrap()
            .outcome_unknown
    );
    assert_interrupted_result_expiry(fixture, op_id, request, id, slot).await;
}

async fn complete_backup_operation(
    fixture: &Fixture,
    request: &Command<'_>,
) -> crate::admission::Operation {
    let store = &fixture.store;
    let op = operation(store.submit(request, &Policy, queue).await.unwrap());
    let worker = lease(fixture).await;
    let run = store
        .start_operation(caller(1), PROJECT_SCOPE, op.id, &worker, &Policy)
        .await
        .unwrap();
    store
        .finish_operation(
            (caller(1), PROJECT_SCOPE),
            &run,
            &worker,
            &Policy,
            async |_| {
                Ok(TransactionWork::new(Terminal::Success(
                    ReceiptBody::Inline(json!({"backup":"fixture"})),
                )))
            },
        )
        .await
        .unwrap();
    op
}

async fn reject_other_operation_issuer(fixture: &Fixture, op_id: Uuid, old_lease: &Lease) {
    let store = &fixture.store;
    sqlx::raw_sql(
        "INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
             VALUES ('other-issuer','test-principal','agent_session',1,clock_timestamp());
         INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
             VALUES ('test-project','other-issuer',1,'{}');",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    let other = Caller::Issuer {
        id: "other-issuer",
        principal: ACTOR,
        kind: IssuerKind::AgentSession,
        generation: 1,
        authority_epoch: 1,
    };
    error(
        store
            .start_operation(other, PROJECT_SCOPE, op_id, old_lease, &Policy)
            .await,
        "FORBIDDEN",
    );
}

async fn assert_reclaimed_uncertainty(
    fixture: &Fixture,
    request: &Command<'_>,
    op_id: Uuid,
    run: &crate::admission::OperationRun,
    old_lease: &Lease,
) {
    let store = &fixture.store;
    let interrupted = store
        .operation_get(caller(1), PROJECT_SCOPE, op_id, &Policy)
        .await
        .unwrap();
    assert_eq!(
        interrupted.state,
        OperationState::Interrupted(Interruption::Interrupted)
    );
    assert!(interrupted.outcome_unknown);
    error(
        store
            .finish_operation(
                (caller(1), PROJECT_SCOPE),
                run,
                old_lease,
                &Policy,
                async |_| {
                    panic!("reclaimed lease cannot publish");
                },
            )
            .await,
        "LEASE_LOST",
    );
    assert_eq!(
        operation(store.submit(request, &Policy, queue).await.unwrap()).id,
        op_id
    );
}

async fn assert_no_operation_jobs(store: &Store) {
    assert!(
        store
            .claim_jobs(
                &WorkerLane {
                    kind: "operation",
                    machine_id: None,
                    owner: Uuid::new_v4()
                },
                1
            )
            .await
            .unwrap()
            .is_empty()
    );
}

async fn assert_interrupted_result_expiry(
    fixture: &Fixture,
    op_id: Uuid,
    request: &Command<'_>,
    id: &str,
    slot: &str,
) {
    let store = &fixture.store;
    sqlx::query(
        "UPDATE checklist.operations SET interruption_replay_until = clock_timestamp() WHERE id = $1",
    ).bind(op_id).execute(&fixture.pool).await.unwrap();
    error(
        store
            .operation_get(caller(1), PROJECT_SCOPE, op_id, &Policy)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    error(
        store
            .command_status(caller(1), PROJECT_SCOPE, id, &Policy)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    error(
        store.submit(request, &Policy, queue).await,
        "COMMAND_RESULT_EXPIRED",
    );
    let slot_after: String =
        sqlx::query_scalar("SELECT error_command_id::text FROM checklist.operations WHERE id = $1")
            .bind(op_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(slot_after, slot);
}
