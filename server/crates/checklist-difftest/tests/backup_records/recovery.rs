use super::*;
use checklist_store_runtime::base::fixture::admission;

async fn failed_backup(f: &Fixture, service: &BackupRecords) -> (Uuid, String, OffsetDateTime) {
    let args = json!({"reason":"synthetic backup"});
    let signed = sign_command(f, "backup_create", None, &args).await;
    let receipt = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::Create,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let (id, lease, run) = start(f, receipt.outcome).await;
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |_| {
                Ok(TransactionWork::new(Terminal::Failure {
                    code: "BACKUP_IO".into(),
                    body: Some(ReceiptBody::Inline(
                        json!({"message":"Synthetic first backup failure"}),
                    )),
                }))
            },
        )
        .await
        .unwrap();
    let terminal_at =
        sqlx::query_scalar("SELECT terminal_at FROM checklist.operations WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let replay = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::Create,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let ReceiptOutcome::Operation(operation) = replay.outcome else {
        panic!("expected operation");
    };
    assert_eq!(operation.id, id);
    assert!(matches!(operation.state, OperationState::Failed(_)));
    assert!(!operation.recoverable);
    (id, replay.command_id, terminal_at)
}

pub(super) async fn recovery(f: &Fixture, service: &BackupRecords) -> (Value, Value) {
    let (won, command, _) = failed_backup(f, service).await;
    let (lost, _, first_at) = failed_backup(f, service).await;
    let (expired, expired_command, _) = failed_backup(f, service).await;
    let enclosing = f.store.identity().incarnation;
    let (other, foreign) = seed_foreign_interruption(f).await;
    seed_recovery_receipts(f, &command, &expired_command, enclosing).await;
    admission(&f.store).restart_operations().await.unwrap();
    admission(&f.store).restart_operations().await.unwrap();
    assert!(matches!(
        state(f, foreign).await,
        OperationState::Interrupted(_)
    ));

    let preserved = recovered_receipt(f, won).await;
    let first_error = original_failure(f, lost, first_at).await;
    let expired_body_preserved = expired_receipt(f, expired).await;
    reconcile_foreign_interruption(f, enclosing, other, foreign).await;
    (
        json!({"state":"succeeded","operation_id_preserved":preserved,"expired_body_preserved":expired_body_preserved}),
        first_error,
    )
}

async fn seed_foreign_interruption(f: &Fixture) -> (Uuid, Uuid) {
    let other = Uuid::new_v4();
    let foreign = Uuid::new_v4();
    let foreign_command = Uuid::new_v4().to_string();
    let foreign_digest = Digest::hash(b"foreign source");
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,method,digest,incarnation,state,
         semantic_committed,result,terminal_at,replay_until)
         VALUES($1,$2,'backup_create',$3,$4,'succeeded',true,'{}',clock_timestamp(),clock_timestamp()+interval '1 day')",
    ).bind(OWNER_PRINCIPAL).bind(&foreign_command).bind(foreign_digest.as_bytes()).bind(other)
        .execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,method,revision,incarnation,intent_digest,
          state,outcome_unknown,interruption_code,interruption_replay_until,removal_scope,created_at,terminal_at)
         VALUES($1,$2,$3,'backup_create',1,$4,$5,'failed',true,'OPERATION_INTERRUPTED',
          clock_timestamp()+interval '1 day','store',clock_timestamp(),clock_timestamp())",
    ).bind(foreign).bind(OWNER_PRINCIPAL).bind(&foreign_command).bind(other).bind(foreign_digest.as_bytes())
        .execute(&f.pool).await.unwrap();
    (other, foreign)
}

async fn seed_recovery_receipts(
    f: &Fixture,
    command: &str,
    expired_command: &str,
    enclosing: Uuid,
) {
    for id in [command, expired_command] {
        sqlx::query(
            "UPDATE checklist.commands SET state=$2,semantic_committed=true,result=$3,
                     replay_until=$4,incarnation=$5 WHERE command_id=$1 AND receipt_kind='command'",
        )
        .bind(id)
        .bind(if id == expired_command {
            "expired"
        } else {
            "succeeded"
        })
        .bind((id != expired_command).then_some(json!({"status":"complete"})))
        .bind(
            OffsetDateTime::now_utc() + Duration::days(if id == expired_command { -1 } else { 1 }),
        )
        .bind(enclosing)
        .execute(&f.pool)
        .await
        .unwrap();
    }
}

async fn recovered_receipt(f: &Fixture, won: Uuid) -> bool {
    let result = f
        .store
        .operation_get(owner(), Scope::Installation, won, &Runner)
        .await
        .unwrap();
    assert!(
        matches!(result.state, OperationState::Succeeded(ReceiptBody::Inline(ref data))
        if data == &json!({"status":"complete"}))
    );
    result.id == won
}

async fn expired_receipt(f: &Fixture, expired: Uuid) -> bool {
    let (expired_state, retired_body, overdue): (String, Option<Value>, bool) = sqlx::query_as(
        "SELECT o.state,c.result::jsonb,c.replay_until<clock_timestamp()
         FROM checklist.operations o JOIN checklist.commands c USING(principal,command_id) WHERE o.id=$1",
    ).bind(expired).fetch_one(&f.pool).await.unwrap();
    error_code(
        f.store
            .operation_get(owner(), Scope::Installation, expired, &Runner)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );
    expired_state == "succeeded" && retired_body.is_none() && overdue
}

async fn original_failure(f: &Fixture, lost: Uuid, first_at: OffsetDateTime) -> Value {
    let untouched = f
        .store
        .operation_get(owner(), Scope::Installation, lost, &Runner)
        .await
        .unwrap();
    let OperationState::Failed(Terminal::Failure { code, body }) = untouched.state else {
        panic!("missing original error");
    };
    assert_eq!(
        body,
        Some(ReceiptBody::Inline(
            json!({"message":"Synthetic first backup failure"})
        ))
    );
    let (state, terminal_at): (String, OffsetDateTime) =
        sqlx::query_as("SELECT state,terminal_at FROM checklist.operations WHERE id=$1")
            .bind(lost)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    json!({"state":state,"code":code,"recoverable":untouched.recoverable,"finished_at_preserved":terminal_at==first_at})
}

async fn reconcile_foreign_interruption(f: &Fixture, enclosing: Uuid, other: Uuid, foreign: Uuid) {
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, enclosing)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, other)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        records::reconcile_captured_backup_operations(&mut tx, other)
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();
    assert!(matches!(
        state(f, foreign).await,
        OperationState::Succeeded(_)
    ));
    let pending = f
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
        .unwrap();
    assert!(pending.is_empty());
}
