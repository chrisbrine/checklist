use super::service_backup::{publish_scheduled_backup, stage_capture};
use super::*;
use crate::production::BackupSchedule;

struct ServiceBackupPolicy;

impl Authorize for ServiceBackupPolicy {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        match caller {
            Caller::Setup {
                principal: "service:backup-schedule",
                ..
            } => Ok(()),
            _ => Err(Error::Unauthorized),
        }
    }
}

async fn exhaust_through_claims(fixture: &Fixture, operation: Uuid) {
    let target = operation.to_string();
    for _ in 0..4 {
        let claimed = fixture
            .store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .expect("claim before exhaustion");
        assert_eq!(claimed.id(), operation);
        sqlx::query(
            "UPDATE checklist.worker_jobs
             SET lease_until = clock_timestamp() - interval '1 second'
             WHERE kind = 'operation' AND target_id = $1",
        )
        .bind(&target)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
    assert!(
        fixture
            .store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .is_none()
    );
}

async fn op_and_job_state(pool: &PgPool, operation: Uuid) -> (String, String) {
    sqlx::query_as(
        "SELECT o.state, j.state FROM checklist.operations o
         JOIN checklist.worker_jobs j ON j.kind = 'operation' AND j.target_id = o.id::text
         WHERE o.id = $1",
    )
    .bind(operation)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn start_exhausted_service_backup(fixture: &Fixture) -> Uuid {
    fixture.store.prepare_event_window().await.unwrap();
    let daily = BackupSchedule::every_hours(24).unwrap();
    let first = fixture.store.service_backup(daily).await.unwrap().unwrap();
    exhaust_through_claims(fixture, first.operation).await;
    first.operation
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn exhausted_backup_create_fails_after_barrier_abort_and_unblocks_schedule() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let daily = BackupSchedule::every_hours(24).unwrap();
    let first = start_exhausted_service_backup(&fixture).await;
    let _ = stage_capture(&fixture.pool, first).await;
    assert_eq!(
        store.next_exhausted_backup_create().await.unwrap(),
        Some(first)
    );
    assert!(matches!(
        store.finish_exhausted_backup_create(first).await,
        Err(Error::EffectRequiresReconciliation)
    ));
    let id = first.to_string();
    sqlx::query("UPDATE checklist.backup_capture_barriers SET state='aborted' WHERE backup_id=$1")
        .bind(&id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.backup_generations SET state='incomplete',revision=revision+1 WHERE id=$1",
    )
    .bind(&id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert!(store.finish_exhausted_backup_create(first).await.unwrap());
    assert_eq!(store.next_exhausted_backup_create().await.unwrap(), None);
    let (op_state, job_state) = op_and_job_state(&fixture.pool, first).await;
    let code: Option<String> = sqlx::query_scalar(
        "SELECT details->>'failure_code' FROM checklist.backup_generations WHERE id = $1",
    )
    .bind(&id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        (op_state.as_str(), job_state.as_str(), code.as_deref()),
        ("failed", "failed", Some("WORKER_ATTEMPTS_EXHAUSTED"))
    );
    sqlx::query(
        "UPDATE checklist.operations SET created_at = created_at - interval '61 minutes' WHERE id = $1",
    )
    .bind(first)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let next = store.service_backup(daily).await.unwrap().unwrap();
    assert_eq!(
        next.after_failure,
        Some((first, "WORKER_ATTEMPTS_EXHAUSTED".into()))
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn exhausted_backup_create_retires_receipt_after_store_removal() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let first = start_exhausted_service_backup(&fixture).await;
    sqlx::query("UPDATE checklist.store_removal_fence SET epoch = epoch + 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(store.finish_exhausted_backup_create(first).await.unwrap());
    let row: (String, String, Option<String>, Option<String>, String) = sqlx::query_as(
        "SELECT c.state, o.state, o.interruption_code, o.error_command_id, j.state
         FROM checklist.operations o
         JOIN checklist.commands c ON c.principal = o.principal AND c.command_id = o.command_id
         JOIN checklist.worker_jobs j ON j.kind = 'operation' AND j.target_id = o.id::text
         WHERE o.id = $1",
    )
    .bind(first)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        (
            row.0.as_str(),
            row.1.as_str(),
            row.2.as_deref(),
            row.3,
            row.4.as_str()
        ),
        (
            "expired",
            "failed",
            Some("OPERATION_INTERRUPTED"),
            None,
            "failed"
        )
    );
    let service_caller = Caller::Setup {
        principal: "service:backup-schedule",
        authority_epoch: 1,
    };
    assert!(matches!(
        store
            .admission
            .operation_get(
                service_caller,
                Scope::Installation,
                first,
                &ServiceBackupPolicy,
            )
            .await,
        Err(Error::ResultExpired)
    ));
}

async fn rewind_committed_backup_to_exhausted(fixture: &Fixture) -> Uuid {
    let operation = publish_scheduled_backup(fixture).await;
    sqlx::query(
        "UPDATE checklist.operations SET state = 'running', terminal_at = NULL WHERE id = $1",
    )
    .bind(operation)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.worker_jobs
         SET state = 'suspended', last_error_code = 'WORKER_ATTEMPTS_EXHAUSTED',
             lease_owner = NULL, lease_until = NULL, attempt_count = 4
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(operation.to_string())
    .execute(&fixture.pool)
    .await
    .unwrap();
    operation
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn exhausted_backup_create_repairs_semantically_committed_operation() {
    let fixture = Fixture::ordinary().await;
    let operation = rewind_committed_backup_to_exhausted(&fixture).await;
    assert_eq!(
        fixture.store.next_exhausted_backup_create().await.unwrap(),
        Some(operation)
    );
    assert!(
        fixture
            .store
            .finish_exhausted_backup_create(operation)
            .await
            .unwrap()
    );
    let (op_state, job_state) = op_and_job_state(&fixture.pool, operation).await;
    assert_eq!(
        (op_state.as_str(), job_state.as_str()),
        ("succeeded", "complete")
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn startup_reconciliation_completes_suspended_semantically_committed_backup_job() {
    let fixture = Fixture::ordinary().await;
    let operation = rewind_committed_backup_to_exhausted(&fixture).await;
    fixture
        .store
        .admission
        .restart_http_operations()
        .await
        .unwrap();
    let (op_state, job_state) = op_and_job_state(&fixture.pool, operation).await;
    assert_eq!(
        (op_state.as_str(), job_state.as_str()),
        ("succeeded", "complete")
    );
    assert_eq!(
        fixture.store.next_exhausted_backup_create().await.unwrap(),
        None
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn abandoned_failed_backup_capture_selection_respects_state_and_live_jobs() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    store.prepare_event_window().await.unwrap();
    let daily = BackupSchedule::every_hours(24).unwrap();
    let first = store
        .service_backup(daily)
        .await
        .unwrap()
        .unwrap()
        .operation;
    let claimed = store
        .claim_private_operation(Uuid::new_v4())
        .await
        .unwrap()
        .expect("claim scheduled backup");
    assert_eq!(claimed.id(), first);
    let _ = stage_capture(&fixture.pool, first).await;
    assert_eq!(store.next_abandoned_backup_capture().await.unwrap(), None);
    let id = first.to_string();
    sqlx::query(
        "UPDATE checklist.operations
         SET state = 'failed', revision = revision + 1, outcome_unknown = true,
             interruption_code = 'OPERATION_INTERRUPTED', terminal_at = clock_timestamp(),
             interruption_replay_until = clock_timestamp() + interval '30 days'
         WHERE id = $1",
    )
    .bind(first)
    .execute(&fixture.pool)
    .await
    .unwrap();
    // Still leased by the worker: never abort while a job is ready or leased.
    assert_eq!(store.next_abandoned_backup_capture().await.unwrap(), None);
    sqlx::query(
        "UPDATE checklist.worker_jobs
         SET state = 'complete', lease_owner = NULL, lease_until = NULL
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(&id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        store.next_abandoned_backup_capture().await.unwrap(),
        Some(first)
    );
    sqlx::query("UPDATE checklist.backup_capture_barriers SET state='aborted' WHERE backup_id=$1")
        .bind(&id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(store.next_abandoned_backup_capture().await.unwrap(), None);
}
