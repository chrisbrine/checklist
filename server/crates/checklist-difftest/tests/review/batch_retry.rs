use super::*;

struct BatchOperationPolicy<'a> {
    principal: &'a str,
}
impl Authorize for BatchOperationPolicy<'_> {
    async fn authorize(
        &self,
        _db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let allowed = match access {
            Access::Mint => scope == Scope::Installation,
            Access::Command { method }
            | Access::Receipt { method }
            | Access::RunOperation { method } => {
                method == "batch_review_record" && scope.project() == Some(PROJECT)
            }
            _ => false,
        };
        if allowed && caller.principal() == self.principal {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }
}

async fn publish_operation(
    case: &Case,
    db: &mut PgConnection,
    args: &Value,
) -> Result<TransactionWork<Terminal>, Error> {
    sqlx::raw_sql("SET LOCAL lock_timeout='40ms'; SET LOCAL statement_timeout='2s'")
        .execute(&mut *db)
        .await?;
    let prepared = match batches::prepare(db, PROJECT, "batch_review_record", args).await {
        Ok(prepared) => prepared,
        Err(ReadError::Rule(code, details)) => {
            return Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            }));
        }
        Err(ReadError::Auth(error)) => return Err(error.into()),
    };
    match batches::apply(db, &prepared, "batch_review_record", args, case.subject(1)).await {
        Ok(work) => {
            let mut result =
                TransactionWork::new(Terminal::Success(ReceiptBody::Inline(work.outcome)));
            result.events = work.events;
            result.wake_jobs = work.wake_jobs;
            result.protected_refcount = work.protected_refcount;
            Ok(result)
        }
        Err(ReadError::Rule(code, details)) => Ok(TransactionWork::new(Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        })),
        Err(ReadError::Auth(error)) => Err(error.into()),
    }
}

/// A real row-lock timeout rolls back publication, becomes the recognized
/// recoverable failure, and readmits identical intent under its original ID.
pub(crate) async fn bounded_retry_keeps_original_operation() {
    let case = Case::new().await;
    let first = case.task("Retry passing sibling").await;
    let second = case.task("Contended publication sibling").await;
    case.submit(&first, 0).await;
    case.submit(&second, 0).await;
    let (batch, dispatched) = dispatch_review_batch(&case, &first, &second).await;
    let claims = dispatched["claims"].as_array().unwrap();
    let mut inputs = Vec::new();
    for claim in claims {
        inputs.push(case.pass_input(claim, 1).await);
    }
    let args = json!({"batch_id":id(&batch),"expected_revision":1,"members":inputs});
    exercise_operation_retry(&case, [&first, &second], claims, &args).await;
}

async fn exercise_operation_retry(
    case: &Case,
    [first, second]: [&Value; 2],
    claims: &[Value],
    args: &Value,
) {
    let (caller, scope, policy) = operation_authority(case).await;
    let store = &case.fixture.store;
    let admission = store.mint_command(caller, &policy).await.unwrap();
    let command_id = admission.command_id.to_string();
    let command = Command {
        caller,
        scope,
        method: "batch_review_record",
        wire_id: &command_id,
        proof: Some(admission.proof()),
        digest: CommandDigest::from_normalized("batch_review_record", Some(PROJECT), args).unwrap(),
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    let operation = queue_operation(case, &command, &policy, args).await;
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let job = RetryJob {
        caller,
        scope,
        policy: &policy,
        lane: &lane,
    };
    check_blocked_attempt(case, first, claims, args, operation, &job).await;
    retry_operation(case, [first, second], args, operation, &job, &command).await;
}

pub(crate) async fn dispatch_review_batch(
    case: &Case,
    first: &Value,
    second: &Value,
) -> (Value, Value) {
    let triage = case.triage("Bounded batch review retry").await;
    case.membership(&triage, id(first), "add").await;
    case.membership(&triage, id(second), "add").await;
    let batch = prepare_review_batch(case, &triage, &[first, second]).await;
    let dispatched = claim_prepared_review(case, &batch, json!(1)).await;
    (batch, dispatched)
}

async fn operation_authority(
    case: &Case,
) -> (Caller<'_>, Scope<'static>, BatchOperationPolicy<'_>) {
    let subject = case.subject(1);
    let Subject::Agent {
        session,
        principal,
        generation,
    } = subject
    else {
        unreachable!()
    };
    let (epoch, grant): (i64, i64) = sqlx::query_as(
        "SELECT i.authority_epoch::bigint,g.generation::bigint FROM checklist.installation i
         JOIN checklist.project_grants g ON g.project_id=$1 AND g.issuer_id=$2 WHERE i.singleton",
    )
    .bind(PROJECT)
    .bind(session)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    let caller = Caller::Issuer {
        principal,
        id: session,
        kind: IssuerKind::AgentSession,
        generation,
        authority_epoch: epoch,
    };
    let scope = Scope::Project {
        id: PROJECT,
        grant_generation: grant,
    };
    let policy = BatchOperationPolicy { principal };
    (caller, scope, policy)
}

async fn queue_operation(
    case: &Case,
    command: &Command<'_>,
    policy: &BatchOperationPolicy<'_>,
    args: &Value,
) -> Uuid {
    let store = &case.fixture.store;
    let accepted = store
        .submit(command, policy, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(json!({"args":args})),
            }))
        })
        .await
        .unwrap();
    let ReceiptOutcome::Operation(operation) = accepted.outcome else {
        panic!("operation admission required")
    };
    operation.id
}

struct RetryJob<'a> {
    caller: Caller<'a>,
    scope: Scope<'static>,
    policy: &'a BatchOperationPolicy<'a>,
    lane: &'a WorkerLane<'a>,
}

async fn check_blocked_attempt(
    case: &Case,
    first: &Value,
    claims: &[Value],
    args: &Value,
    operation: Uuid,
    job: &RetryJob<'_>,
) {
    let RetryJob {
        caller,
        scope,
        policy,
        lane,
    } = *job;
    let store = &case.fixture.store;
    let lease = store.claim_jobs(lane, 1).await.unwrap().pop().unwrap();
    assert_eq!(lease.target_id, operation.to_string());
    let run = store
        .start_operation(caller, scope, operation, &lease, policy)
        .await
        .unwrap();
    let mut blocker = case.fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM checklist.attempts WHERE project_id=$1 AND id=$2 FOR UPDATE")
        .bind(PROJECT)
        .bind(id(&claims[1]))
        .execute(&mut *blocker)
        .await
        .unwrap();
    store
        .finish_operation((caller, scope), &run, &lease, policy, async |db| {
            publish_operation(case, db, args).await
        })
        .await
        .unwrap();
    let failed = store
        .operation_get(caller, scope, operation, policy)
        .await
        .unwrap();
    assert!(failed.recoverable);
    assert!(
        matches!(failed.state,OperationState::Failed(Terminal::Failure { ref code,.. }) if code == "BATCH_REVIEW_RETRY")
    );
    assert_retry_has_no_verdicts(case, first, claims).await;
    blocker.rollback().await.unwrap();
}

async fn retry_operation(
    case: &Case,
    [first, second]: [&Value; 2],
    args: &Value,
    operation: Uuid,
    job: &RetryJob<'_>,
    command: &Command<'_>,
) {
    let RetryJob {
        caller,
        scope,
        policy,
        lane,
    } = *job;
    let store = &case.fixture.store;
    let retried = store
        .submit(command, policy, async |_| {
            panic!("retry must readmit the original operation")
        })
        .await
        .unwrap();
    let ReceiptOutcome::Operation(requeued) = retried.outcome else {
        panic!("original operation must be kept")
    };
    assert_eq!(requeued.id, operation);
    let lease = store.claim_jobs(lane, 1).await.unwrap().pop().unwrap();
    let run = store
        .start_operation(caller, scope, requeued.id, &lease, policy)
        .await
        .unwrap();
    store
        .finish_operation((caller, scope), &run, &lease, policy, async |db| {
            publish_operation(case, db, args).await
        })
        .await
        .unwrap();
    let completed = store
        .operation_get(caller, scope, operation, policy)
        .await
        .unwrap();
    assert!(matches!(completed.state, OperationState::Succeeded(_)));
    assert_eq!(case.status(first).await, "done");
    assert_eq!(case.status(second).await, "done");
}

async fn assert_retry_has_no_verdicts(case: &Case, first: &Value, claims: &[Value]) {
    assert_eq!(case.status(first).await, "review");
    for claim in claims {
        assert_eq!(attempt_state(case, claim).await, "active");
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.reviews WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
